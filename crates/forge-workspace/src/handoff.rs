//! The handoff brief: forge's own ground truth, and the handing-over
//! session's judgment.
//!
//! The ground truth is derived at swap time from the transcript, git, the
//! board, the worker registry and the cron store, so every path, command and
//! number in it is read rather than remembered. The judgment is the old
//! session's reply to forge's own prompt, captured before the swap while its
//! context still holds the work.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use forge_agent::client::SessionLaunchSettings;
use forge_primitives::{
    ContentBlock, HandoffBrief, HandoffCycle, HandoffGitState, HandoffReason, HandoffRecord,
    HandoffSection, Message, SessionLifecycleState, Task, TaskStatus, WorkerLiveness, WorkerStatus,
};

use crate::SessionSlot;
use crate::protocol::{Command, NoticeSeverity, SessionUpdate};

/// How many files and dirty paths the brief names. Past this it starts
/// re-summarising the session, which is the failure it exists to avoid.
const FILE_CAP: usize = 10;
const DIRTY_CAP: usize = 20;
/// How many open board rows the live-state section names before it states
/// the cut, the way the files row does.
const LIVE_STATE_CAP: usize = 20;
/// The judgment half's ceiling: room for the 400-word note the prompt asks
/// for, with its pointer lines, and no more.
const JUDGMENT_CAP: usize = 5_000;

/// What the seat is, so the brief can say which charter it belongs to
/// without repeating a charter the launch already carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Role {
    Lead,
    Worker { charter_opening: Option<String> },
}

/// The seat a brief is written for.
pub(crate) struct HandoffSeat<'a> {
    pub slot: &'a SessionSlot,
    pub from: &'a str,
    pub cwd: &'a Path,
    pub transcript_path: &'a Path,
    pub role: Role,
}

/// The ground truth's sections plus the cycle they end.
pub(crate) struct GroundTruth {
    pub sections: Vec<HandoffSection>,
    pub cycle: HandoffCycle,
    /// Every path the handover read, which the successor's re-reads are
    /// measured against. Store-only: no view draws it.
    pub reads: Vec<String>,
}

/// How many of the successor's turns are measured.
pub(crate) const SUCCESSOR_TURNS: u32 = 10;

/// How long a handoff waits for its judgment prompt to start.
///
/// A prompt that never starts never produces the turn whose Result would
/// finish the handoff, and a CLI that advertises no lifecycle frames never
/// says it started at all - so the bound is the only backstop left once the
/// cancellation and settlement frames have said nothing.
pub(crate) const JUDGMENT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(600);

/// The predecessor's read set the successor is measured against is bounded:
/// a record is not a transcript, and the count only needs the files the two
/// sessions plausibly meet in.
const READ_SET_CAP: usize = 200;

/// Build the brief's first half. The transcript read blocks, so it runs off
/// the actor; the git probe waits on child processes and stays async.
pub(crate) async fn ground_truth(
    config_dir: &Path,
    seat: &HandoffSeat<'_>,
    board: &[Task],
    board_unreadable: bool,
    live: Vec<HandoffSection>,
) -> GroundTruth {
    let read = {
        let config_dir = config_dir.to_path_buf();
        let session_id = seat.from.to_owned();
        let cwd = seat.cwd.to_path_buf();
        // The read is the whole transcript; the brief needs the files and calls
        // in it, which only a pass over the file can answer. **The session's own
        // rows only**: a sub-agent's reads and edits are the sub-agent's work,
        // not the predecessor's, and the brief hands the successor the
        // predecessor's. Sidecar frames also carry no chat row.
        tokio::task::spawn_blocking(move || {
            forge_agent::session_history_main_thread(
                &config_dir,
                &session_id,
                &cwd.to_string_lossy(),
            )
        })
        .await
    };
    // **An absent transcript is a read that failed, not an empty session.**
    // The loader answers a missing file with an empty history, so the path
    // itself is the only thing that can tell the two apart.
    let read_failed = read.is_err() || !seat.transcript_path.exists();
    let messages = read.map(|history| history.messages).unwrap_or_default();
    let git = forge_agent::env::git_state::probe(seat.cwd).await;
    // **The handoff writes memory itself, so that directory is not the
    // session's work.** Counting it in the files row would displace the
    // project files the successor needs, and counting its reads would make
    // the successor's re-read measurement measure the handoff's own cost.
    let memory_roots = memory_roots(config_dir, seat.cwd);
    let mut truth = assemble(seat, &messages, &git, board, board_unreadable, &memory_roots, live);
    if read_failed {
        // **An empty PART 1 is not a session with nothing in it.** Without
        // this line the successor reads a blank ground truth as a blank
        // session, when what happened is that its predecessor's transcript
        // could not be read at all.
        truth.sections.insert(
            0,
            HandoffSection {
                label: "note".to_owned(),
                lines: vec![
                    "the previous session's transcript could not be read; the files this brief \
                     would list cannot be read for that reason"
                        .to_owned(),
                ],
            },
        );
    }
    truth
}

/// The deterministic half, pure over its inputs: what the tests drive.
pub(crate) fn assemble(
    seat: &HandoffSeat<'_>,
    messages: &[Message],
    git: &HandoffGitState,
    board: &[Task],
    board_unreadable: bool,
    memory_roots: &[PathBuf],
    live: Vec<HandoffSection>,
) -> GroundTruth {
    let turns = user_prompt_count(messages);
    let mut sections = seat_sections(seat, git);
    sections.push(role_section(&seat.role));
    sections.push(files_section(messages, git, memory_roots));
    sections.push(board_section(seat.slot, board, board_unreadable));
    sections.extend(live);
    sections.push(record_section(seat));
    GroundTruth { sections, cycle: cycle(messages, turns), reads: read_set(messages, memory_roots) }
}

/// The directories the handoff's own memory writes land in: the project's
/// memory dir, and the environment's own where the cross-project notes live.
///
/// **Both, not only the project's.** Either one in the files row would
/// displace the project files the successor needs, and either read would
/// measure the handoff's own cost as the predecessor's.
fn memory_roots(config_dir: &Path, cwd: &Path) -> Vec<PathBuf> {
    let project = forge_agent::userdata::memory::project_memory_path(config_dir, cwd);
    [project.parent().map(Path::to_path_buf), Some(config_dir.join("memory"))]
        .into_iter()
        .flatten()
        .collect()
}

/// Whether `path` is inside one of the memory directories.
///
/// **The handoff turn writes memory itself.** Counting those paths would
/// displace the project files the successor needs, and counting their reads
/// would measure the successor against the handoff's own cost.
fn is_memory_path(path: &str, memory_roots: &[PathBuf]) -> bool {
    // **The same file can be spelled more than one way.** A `~/...` path and a
    // symlinked root both name the directory the memory lives in, so every
    // spelling on either side is compared.
    let forms = |path: &Path| {
        let spelled = path.to_string_lossy().into_owned();
        let expanded = match spelled.strip_prefix("~/") {
            Some(rest) => dirs::home_dir().map_or_else(
                || spelled.clone(),
                |home| home.join(rest).to_string_lossy().into_owned(),
            ),
            None => spelled.clone(),
        };
        let canonical = std::fs::canonicalize(path)
            .or_else(|_| std::fs::canonicalize(&expanded))
            .map(|path| path.to_string_lossy().into_owned())
            .ok();
        let mut forms = vec![spelled, expanded];
        if let Some(canonical) = canonical {
            forms.push(canonical);
        }
        forms
    };
    let given = forms(Path::new(path));
    memory_roots.iter().any(|root| {
        let roots = forms(root);
        roots.iter().any(|root| {
            given.iter().any(|path| {
                path == root
                    || path.strip_prefix(root.as_str()).is_some_and(|rest| rest.starts_with('/'))
            })
        })
    })
}

/// Every path the session read, in transcript order, deduped and capped.
fn read_set(messages: &[Message], memory_roots: &[PathBuf]) -> Vec<String> {
    let mut reads: Vec<String> = Vec::new();
    for (_, name, input) in tool_uses(messages) {
        if !matches!(name, "Read" | "NotebookRead") {
            continue;
        }
        let Some(path) = input.get("file_path").or_else(|| input.get("notebook_path")) else {
            continue;
        };
        let Some(path) = path.as_str() else { continue };
        if is_memory_path(path, memory_roots) {
            continue;
        }
        if !reads.iter().any(|seen| seen == path) {
            reads.push(path.to_owned());
        }
        if reads.len() >= READ_SET_CAP {
            break;
        }
    }
    reads
}

/// How the successor's first turns went, from its own transcript.
///
/// The first user row is the brief forge gave it, not a turn of its own, so
/// it is skipped - and it must be, because the judgment half can carry a
/// "do not" rule that would otherwise read as a correction. A reply the
/// user typed later is measured for correction cues; the count is a proxy,
/// and the anchor is that it only ever counts words a person wrote.
pub(crate) fn successor_counts(
    messages: &[Message],
    predecessor_reads: &[String],
) -> forge_primitives::HandoffSuccessor {
    let mut turns = 0;
    let mut reads: Vec<String> = Vec::new();
    let mut questions = 0;
    let mut corrections = 0;
    for message in messages {
        match message {
            Message::User { message: envelope, synthetic, .. } if !*synthetic => {
                let Some(text) = text_of(&envelope.content) else { continue };
                // **The machine's own rows are not turns.** The brief, a task
                // notice, an interrupt marker and the no-output nudge all
                // arrive as ordinary user rows, and counting one would
                // measure the successor against the harness's words.
                if is_machine_prompt(message) {
                    continue;
                }
                // The window closes when an eleventh prompt arrives: that
                // turn is the successor's own work, not the brief's doing,
                // and the tenth turn's own frames are already counted.
                if turns >= SUCCESSOR_TURNS {
                    break;
                }
                turns += 1;
                if turns > 1 && states_a_correction(&text) {
                    corrections += 1;
                }
            }
            Message::Assistant { message: envelope, .. } => {
                for block in &envelope.content {
                    let ContentBlock::ToolUse { name, input, .. } = block else { continue };
                    match name.as_str() {
                        "AskUserQuestion" => questions += 1,
                        "Read" | "NotebookRead" => {
                            let path = input
                                .get("file_path")
                                .or_else(|| input.get("notebook_path"))
                                .and_then(serde_json::Value::as_str);
                            if let Some(path) = path
                                && predecessor_reads.iter().any(|read| read == path)
                                && !reads.iter().any(|seen| seen == path)
                            {
                                reads.push(path.to_owned());
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    forge_primitives::HandoffSuccessor {
        turns,
        reread_files: u32::try_from(reads.len()).unwrap_or(u32::MAX),
        questions,
        corrections,
    }
}

/// The counts, or `None` when the transcript read answered nothing.
///
/// **A failed read is not a successor that re-read nothing.** The read is a
/// whole transcript; a successor with turns to count cannot have an empty
/// one, so an empty answer is a failure and writing zeros for it would read
/// as the best possible brief.
fn successor_measurement(
    messages: &[Message],
    predecessor_reads: &[String],
) -> Option<forge_primitives::HandoffSuccessor> {
    if messages.is_empty() {
        return None;
    }
    let counts = successor_counts(messages, predecessor_reads);
    // A transcript holding only the brief and the assistant's rows has no
    // turn to measure: zeros would read as a successor that re-read nothing,
    // which is the best possible brief.
    (counts.turns > 0).then_some(counts)
}

/// Whether a user prompt reads as a correction of what came before.
fn states_a_correction(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "actually",
        "i said",
        "as i said",
        "not what i asked",
        "that is wrong",
        "that's wrong",
        "you missed",
        "you forgot",
    ]
    .iter()
    .any(|cue| lower.contains(cue))
}

/// The seat's facts, one section per label: the brief draws a table, and a
/// fact carried inside another section's value has no row of its own.
fn seat_sections(seat: &HandoffSeat<'_>, git: &HandoffGitState) -> Vec<HandoffSection> {
    let mut sections =
        vec![fact("seat", seat.slot.display()), fact("cwd", seat.cwd.display().to_string())];
    sections.push(match (git.branch.as_deref(), git.head.as_deref()) {
        (Some(branch), Some(head)) => fact("branch", format!("{branch} @ {head}")),
        (Some(branch), None) => fact("branch", branch.to_owned()),
        (None, _) => fact("branch", "not a git repository".to_owned()),
    });
    sections
}

fn fact(label: &str, line: String) -> HandoffSection {
    HandoffSection { label: label.to_owned(), lines: vec![line] }
}

fn role_section(role: &Role) -> HandoffSection {
    let lines = match role {
        Role::Lead => vec!["project lead".to_owned()],
        Role::Worker { charter_opening } => match charter_opening {
            Some(opening) => vec![format!("worker, charter opens: {opening}")],
            None => vec!["worker".to_owned()],
        },
    };
    HandoffSection { label: "role".to_owned(), lines }
}

fn files_section(
    messages: &[Message],
    git: &HandoffGitState,
    memory_roots: &[PathBuf],
) -> HandoffSection {
    let mut changed: Vec<String> = Vec::new();
    let mut read_paths: Vec<String> = Vec::new();
    for (_, name, input) in tool_uses(messages) {
        let Some(path) = input.get("file_path").or_else(|| input.get("notebook_path")) else {
            continue;
        };
        let Some(path) = path.as_str() else { continue };
        if is_memory_path(path, memory_roots) {
            continue;
        }
        let bucket = match name {
            "Edit" | "Write" | "NotebookEdit" | "MultiEdit" => &mut changed,
            "Read" | "NotebookRead" => &mut read_paths,
            _ => continue,
        };
        if !bucket.iter().any(|seen| seen == path) {
            bucket.push(path.to_owned());
        }
    }
    let mut lines = Vec::new();
    if !changed.is_empty() {
        lines.push(list_line("changed", &changed, FILE_CAP));
    }
    if !read_paths.is_empty() {
        lines.push(list_line("read", &read_paths, FILE_CAP));
    }
    if git.dirty.is_empty() {
        lines.push("uncommitted: none".to_owned());
    } else {
        let shown = tail(&git.dirty, DIRTY_CAP);
        // The count is the tree's, not the list's: the probe caps what it
        // keeps, and a brief that said 20 for 60 paths loses the one thing
        // the line is for.
        let total = if git.dirty_total > 0 {
            usize::try_from(git.dirty_total).unwrap_or(usize::MAX)
        } else {
            git.dirty.len()
        };
        let omitted = total.saturating_sub(shown.len());
        if omitted > 0 {
            lines.push(format!(
                "uncommitted: {total} paths, newest {} shown ({omitted} omitted)",
                shown.len()
            ));
        } else {
            lines.push(format!("uncommitted: {total} paths"));
        }
        lines.extend(shown);
    }
    if !git.diff.is_empty() {
        lines.push("diff:".to_owned());
        lines.extend(git.diff.iter().cloned());
    }
    HandoffSection { label: "files".to_owned(), lines }
}

fn board_section(slot: &SessionSlot, board: &[Task], board_unreadable: bool) -> HandoffSection {
    if board_unreadable {
        return HandoffSection {
            label: "board".to_owned(),
            lines: vec![
                "not read - this run could not load the durable board; the rows on disk are \
                 not visible this run"
                    .to_owned(),
            ],
        };
    }
    let mut lines = Vec::new();
    let mut refs: Vec<String> = Vec::new();
    for task in board.iter().filter(|task| task.owner.as_ref() == Some(slot)) {
        lines.push(format!("{} ({})", task.subject, status_name(task.status)));
        for link in &task.links {
            let entry = format!("{}: {}", link_kind(link.kind), link.target);
            if !refs.contains(&entry) {
                refs.push(entry);
            }
        }
    }
    if lines.is_empty() {
        lines.push("no rows owned".to_owned());
    }
    if !refs.is_empty() {
        lines.push("links:".to_owned());
        lines.extend(tail(&refs, FILE_CAP));
    }
    HandoffSection { label: "board".to_owned(), lines }
}

/// What is still running when the seat hands over: live sub-agents,
/// background tasks, monitors and the process tree.
///
/// **The successor has to know what to resume.** The note is an index and may
/// mention it, but the live set is a fact forge reads itself, so it rides in
/// the brief whether or not the note names it.
pub(crate) fn live_work_sections(
    domain: Option<&crate::domain_session::DomainSession>,
) -> Vec<HandoffSection> {
    // **An absent domain is unknown, not empty.** Every row says the same
    // thing rather than claiming nothing was running.
    let Some(domain) = domain else {
        return ["agents", "background", "monitors", "processes"]
            .into_iter()
            .map(|label| fact(label, "not read".to_owned()))
            .collect();
    };
    let agents: Vec<String> = domain
        .card_tracker
        .cards()
        .into_iter()
        .filter(|card| card.running)
        .map(|card| {
            let kind = card.agent_type.unwrap_or_else(|| "agent".to_owned());
            let backgrounded = if card.backgrounded { ", backgrounded" } else { "" };
            format!("{kind}: {} ({} calls{backgrounded})", card.name, card.calls)
        })
        .collect();
    let tasks: Vec<String> = domain
        .background_tasks
        .iter()
        .map(|task| format!("{}: {} [{}]", task.task_type, task.description, task.task_id))
        .collect();
    let watching: Vec<String> = domain
        .monitors
        .iter()
        .filter(|monitor| !monitor.status.is_terminal())
        .map(|monitor| {
            format!("{} [{}]: {}", monitor.description, monitor.tool_use_id, monitor.command)
        })
        .collect();
    let ps: Vec<String> = match &domain.process_snapshot {
        Some(snapshot) => snapshot
            .processes
            .iter()
            .take(FILE_CAP)
            .map(|process| format!("{} {}: {}", process.pid, process.name, process.command))
            .collect(),
        None => vec!["not scanned".to_owned()],
    };
    let section = |label: &str, lines: Vec<String>| HandoffSection {
        label: label.to_owned(),
        lines: if lines.is_empty() { vec!["none running".to_owned()] } else { lines },
    };
    vec![
        section("agents", agents),
        section("background", tasks),
        section("monitors", watching),
        section("processes", ps),
    ]
}

/// The project-wide live state the successor inherits beside this seat's own
/// work: the other live workers and the project's crons.
#[derive(Debug, Clone, Default)]
pub(crate) struct LiveState {
    /// One line per live worker, already naming its slot and the door that
    /// resumes it.
    pub workers: Vec<String>,
    /// One line per project cron, already naming its owner and next fire.
    pub crons: Vec<String>,
    /// The boot could not load the durable crons: the in-memory set is empty
    /// while schedules may be on disk, and `cron__list` refuses in this
    /// state. The section says so instead of "none scheduled".
    pub crons_unreadable: bool,
    /// The boot could not load the durable board: the in-memory set is empty
    /// while rows may be on disk. The section says so instead of "none open".
    pub board_unreadable: bool,
}

/// What the successor picks up beyond the handing-over session's own work:
/// the other live workers, the project's crons and the open board rows, each
/// with the door that resumes it.
///
/// **A best-effort read, and the tools' names where it fails.** The registry
/// and the cron store are read where the workspace can reach them; a read
/// that could not be made says so and names the tool that answers, so a
/// continuation always says where to look rather than claiming the project is
/// idle. The board rows are read from the board the caller already holds, so
/// they are rendered even when the registry could not be reached.
pub(crate) fn live_state_sections(
    live: Option<&LiveState>,
    board: &[Task],
    seat: &SessionSlot,
) -> Vec<HandoffSection> {
    let mut sections = Vec::new();
    if let Some(live) = live {
        sections.push(HandoffSection {
            label: "live workers".to_owned(),
            lines: capped(live.workers.clone(), "none live", "live workers"),
        });
        let crons = if live.crons_unreadable {
            vec![
                "not read - this run could not load the durable crons; `cron__list` \
                 refuses in this state"
                    .to_owned(),
            ]
        } else {
            let mut lines = capped(live.crons.clone(), "none scheduled", "live crons");
            if !live.crons.is_empty() {
                lines.insert(0, "each fires on its own".to_owned());
            }
            lines
        };
        sections.push(HandoffSection { label: "live crons".to_owned(), lines: crons });
    } else {
        sections.push(fact(
            "live workers",
            "not read - run `agents__list` for the live workers and their slots".to_owned(),
        ));
        sections.push(fact(
            "live crons",
            "not read - run `cron__list` for the schedules and their next fires".to_owned(),
        ));
    }

    let open: Vec<&Task> = board.iter().filter(|task| !task.status.is_terminal()).collect();
    let rows = if live.is_some_and(|live| live.board_unreadable) {
        vec![
            "not read - this run could not load the durable board; the rows on disk are \
             not visible this run"
                .to_owned(),
        ]
    } else if open.is_empty() {
        vec!["none open".to_owned()]
    } else {
        let mut lines =
            vec!["yours to continue; an unowned pending row takes `tasks__claim`".to_owned()];
        for task in open.iter().take(LIVE_STATE_CAP) {
            let owner =
                task.owner.as_ref().map_or_else(|| "unowned".to_owned(), SessionSlot::display);
            let door = board_door(task, seat);
            lines.push(format!(
                "{} - {} [{}], owner {owner} - {door}",
                task.id.as_str(),
                task.subject,
                status_name(task.status)
            ));
        }
        if open.len() > LIVE_STATE_CAP {
            lines.push(cut_line(open.len() - LIVE_STATE_CAP, "open rows"));
        }
        lines
    };
    sections.push(HandoffSection { label: "open board rows".to_owned(), lines: rows });
    sections
}

/// The door a board row's own state takes. `tasks__claim` takes a row only
/// when it is pending, unowned, unwaiting and unreserved, so a reserved
/// pick, a wait and a row already moving each get the door that actually
/// opens: claiming the first two is refused, and an unowned row past pending
/// is moved with `tasks__update`.
fn board_door(task: &Task, seat: &SessionSlot) -> &'static str {
    if task.reserved.is_some() {
        return "reserved for you";
    }
    if task.owner.as_ref() == Some(seat) {
        return if task.status == TaskStatus::Waiting {
            waiting_door(task)
        } else {
            "yours to continue"
        };
    }
    if task.owner.is_none() {
        return if task.is_ready() {
            "claim with `tasks__claim`"
        } else {
            "nobody holds it - take it with `tasks__update`"
        };
    }
    "held by its owner"
}

/// What a waiting row of the successor's own waits on, so its line names the
/// block rather than reading as work to continue.
fn waiting_door(task: &Task) -> &'static str {
    use forge_primitives::tasks::{AskKind, WaitingKind};
    match task.waiting_on.as_ref().and_then(|waiting| waiting.kind) {
        Some(WaitingKind::User) => match task.request.as_ref().map(|request| request.kind) {
            Some(AskKind::Clarification) => "yours - waiting on the user's answer",
            Some(AskKind::Exception) => "yours - waiting on the user's disposition",
            Some(AskKind::Teaching) => "yours - waiting on the user's lesson",
            Some(AskKind::Decision) | None => "yours - waiting on the user's decision",
        },
        Some(WaitingKind::Dependency) => "yours - waiting on its dependency",
        Some(WaitingKind::Resource) => "yours - waiting on a resource",
        None => "yours - waiting; the kind is unstated",
    }
}

/// One live worker as the brief names it: the slot addresses it, and the
/// state decides the door. A failed worker is the lead's to spawn again; a
/// restarting one is already being healed; a live one takes a message.
fn worker_live_line(status: &WorkerStatus) -> String {
    let slot = status.slot.display();
    let activity = status.activity.map_or("unknown", activity_name);
    let failed = matches!(status.status, WorkerLiveness::Failed)
        || matches!(status.activity, Some(SessionLifecycleState::Failed));
    let restarting = matches!(status.status, WorkerLiveness::Restarting)
        || matches!(status.activity, Some(SessionLifecycleState::Restarting));
    if failed {
        let why = status.diagnostic.as_deref().unwrap_or("no diagnostic captured");
        format!(
            "{slot} [{activity}: {why}] - the lead spawns it again with `agents__spawn` and \
             `resume_session: true`, reusing the charter `agents__list` reports"
        )
    } else if restarting {
        format!("{slot} [{activity}] - its heal is scheduled; wait for the next attempt")
    } else {
        format!("{slot} [{activity}] - message it with `agents__send_message`")
    }
}

/// A lifecycle state as a word, never the Rust identifier `Debug` would print.
fn activity_name(state: SessionLifecycleState) -> &'static str {
    match state {
        SessionLifecycleState::Sleeping => "sleeping",
        SessionLifecycleState::Spawning => "spawning",
        SessionLifecycleState::Idle => "idle",
        SessionLifecycleState::Running => "running",
        SessionLifecycleState::Attention => "needs attention",
        SessionLifecycleState::AuthRequired => "auth required",
        SessionLifecycleState::Failed => "failed",
        SessionLifecycleState::Restarting => "restarting",
        SessionLifecycleState::LoggedOut => "logged out",
    }
}

/// A list of lines, or the empty-state line when there are none, capped the
/// way the open rows are so a big project's brief stays readable.
fn capped(mut lines: Vec<String>, empty: &str, kind: &str) -> Vec<String> {
    if lines.is_empty() {
        return vec![empty.to_owned()];
    }
    if lines.len() > LIVE_STATE_CAP {
        let extra = lines.len() - LIVE_STATE_CAP;
        lines.truncate(LIVE_STATE_CAP);
        lines.push(cut_line(extra, kind));
    }
    lines
}

/// "and 1 more row" / "and 3 more rows": the cut states the count and the
/// noun agrees with it, so a one-line cut never reads "and 1 more rows". The
/// kinds are regular plurals, so a count of one drops their final `s`.
fn cut_line(extra: usize, kind: &str) -> String {
    let noun = if extra == 1 { kind.strip_suffix('s').unwrap_or(kind) } else { kind };
    format!("and {extra} more {noun}")
}

fn record_section(seat: &HandoffSeat<'_>) -> HandoffSection {
    HandoffSection {
        label: "record".to_owned(),
        lines: vec![
            seat.transcript_path.display().to_string(),
            format!("session {}", seat.from),
            "anything this brief does not carry is in that transcript, not guessed".to_owned(),
        ],
    }
}

/// A `SystemTime` as UTC RFC3339, the shape `cron__list` reports a fire in.
fn fmt_rfc3339(t: SystemTime) -> String {
    time::OffsetDateTime::from(t)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "unknown".to_owned())
}

fn status_name(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Pending => "pending",
        TaskStatus::InProgress => "in progress",
        TaskStatus::Waiting => "waiting",
        TaskStatus::Completed => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Canceled => "canceled",
    }
}

fn link_kind(kind: forge_primitives::tasks::LinkKind) -> &'static str {
    use forge_primitives::tasks::LinkKind;
    match kind {
        LinkKind::Spec => "spec",
        LinkKind::Plan => "plan",
        LinkKind::Issue => "issue",
        LinkKind::Pr => "pr",
        LinkKind::Branch => "branch",
        LinkKind::Path => "path",
        LinkKind::Other => "link",
    }
}

/// The cycle a handoff ends: one request per assistant row that carries a
/// usage block, one turn per real user prompt, and the prompt tokens the
/// model read.
fn cycle(messages: &[Message], turns: usize) -> HandoffCycle {
    let mut requests = 0;
    let mut prompt_tokens = 0;
    for message in messages {
        let Message::Assistant { message: envelope, .. } = message else { continue };
        let Some(usage) = &envelope.usage else { continue };
        requests += 1;
        prompt_tokens +=
            usage.input_tokens + usage.cache_creation_input_tokens + usage.cache_read_input_tokens;
    }
    HandoffCycle { requests, turns: u32::try_from(turns).unwrap_or(u32::MAX), prompt_tokens }
}

/// How many real user prompts the transcript holds. A synthetic row is the
/// harness speaking, a row with no text is a tool result, and a machine
/// prompt is forge's own words.
fn user_prompt_count(messages: &[Message]) -> usize {
    messages
        .iter()
        .filter(|message| {
            let Message::User { message: envelope, synthetic, .. } = message else {
                return false;
            };
            !*synthetic && !is_machine_prompt(message) && text_of(&envelope.content).is_some()
        })
        .count()
}

/// Whether a user row is forge's own prompt rather than a person's or a
/// peer's.
///
/// **A forged prompt is an ordinary user row in the transcript**, and the
/// forged id is the only mark the CLI keeps. Without this the judgment
/// prompt and the brief a session arrived by would count as its own turns.
fn is_machine_prompt(message: &Message) -> bool {
    let Message::User { uuid, message: envelope, .. } = message else { return false };
    if uuid.as_deref().is_some_and(|id| id.starts_with("forge_nudge_")) {
        return true;
    }
    let Some(text) = text_of(&envelope.content) else { return false };
    let text = text.trim_start();
    text.starts_with("HANDOFF - ")
        || text.starts_with(MACHINE_PREFIX)
        || crate::conversation_turns::is_task_notice(text)
        || crate::conversation_turns::is_interrupt_marker(text)
        // The CLI's own nudge after an empty response; the client draws it as
        // its own line from the same opening (`noOutputNudge`).
        || text.starts_with("[Your previous response had no visible output.")
}

/// Every tool call's id, name and input, in transcript order.
fn tool_uses(messages: &[Message]) -> impl Iterator<Item = (&str, &str, &serde_json::Value)> {
    messages.iter().flat_map(|message| {
        let Message::Assistant { message: envelope, parent_tool_use_id, .. } = message else {
            return Vec::new().into_iter();
        };
        // A sub-agent's calls are the instance's, not the session's: they
        // never name the predecessor's files or reads in the brief.
        if forge_primitives::messages::names_a_dispatch(parent_tool_use_id.as_deref()) {
            return Vec::new().into_iter();
        }
        envelope
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, name, input, .. } => {
                    Some((id.as_str(), name.as_str(), input))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .into_iter()
    })
}

/// The plain text of an assistant turn's blocks, when it holds any.
pub(crate) fn assistant_text(blocks: &[ContentBlock]) -> Option<String> {
    text_of(blocks)
}

/// The plain text of a block list, when it holds any.
fn text_of(blocks: &[ContentBlock]) -> Option<String> {
    let parts: Vec<&str> = blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let text = parts.join("\n");
    (!text.trim().is_empty()).then_some(text)
}

/// A list line: everything when it fits, and when it does not, the first
/// entry plus the newest `cap - 1` with the omission stated.
///
/// **The first is kept on purpose.** The file a successor first changed, or
/// the command that started the work, is usually the one it will need again;
/// a newest-only cut loses exactly that one.
fn list_line(label: &str, items: &[String], cap: usize) -> String {
    let (shown, omitted) = first_and_newest(items, cap);
    if omitted == 0 {
        return format!("{label}: {}", items.join(", "));
    }
    format!(
        "{label}: {} shown of {} ({omitted} omitted), first and newest: {}",
        shown.len(),
        items.len(),
        shown.iter().map(|item| item.as_str()).collect::<Vec<_>>().join(", "),
    )
}

/// The first entry plus the newest `cap - 1`, and how many that leaves out.
fn first_and_newest<T>(items: &[T], cap: usize) -> (Vec<&T>, usize) {
    if items.len() <= cap {
        return (items.iter().collect(), 0);
    }
    let newest = cap.saturating_sub(1);
    let mut shown: Vec<&T> = Vec::with_capacity(cap);
    shown.push(&items[0]);
    shown.extend(items[items.len() - newest..].iter());
    let omitted = items.len() - shown.len();
    (shown, omitted)
}

/// The last `cap` entries.
fn tail<T: Clone>(items: &[T], cap: usize) -> Vec<T> {
    items[items.len().saturating_sub(cap)..].to_vec()
}

/// Parse the handing-over session's reply into the judgment half.
///
/// **The note's shape is the model's, so the parser follows it.** A heading
/// line opens a section and every other line is body; a reply with no heading
/// at all is one section. The row draws what the successor was given, not an
/// idealised version of it.
pub(crate) fn parse_judgment(raw: &str) -> Vec<HandoffSection> {
    let mut sections: Vec<HandoffSection> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some((heading, rest)) = judgment_heading(trimmed) {
            sections.push(HandoffSection { label: heading, lines: vec![rest] });
            continue;
        }
        match sections.last_mut() {
            Some(section) => section.lines.push(trimmed.to_owned()),
            None if !trimmed.is_empty() => {
                sections.push(HandoffSection {
                    label: "note".to_owned(),
                    lines: vec![trimmed.to_owned()],
                });
            }
            None => {}
        }
    }
    for section in &mut sections {
        section.lines.retain(|line| !line.is_empty());
    }
    cap_judgment(sections)
}

/// Whether a reply is a note. **Nothing is prescribed about its shape, so any
/// reply with content is one**; an empty reply or a headings-only shell is
/// not, and the caller answers that with [`missing_note`].
pub(crate) fn parses_as_note(raw: &str) -> bool {
    !parse_judgment(raw).is_empty()
}

/// The judgment half when no exit note arrived. **Never the turn's prose
/// dressed as the note**: the successor is told the note is missing and where
/// the session's own account lives.
pub(crate) fn missing_note() -> Vec<HandoffSection> {
    vec![HandoffSection {
        label: "note".to_owned(),
        lines: vec![
            "the handoff note did not arrive; this session's transcript is named in the record \
             above, and anything it left is there"
                .to_owned(),
        ],
    }]
}

/// The heading a line opens, and its body when the line carries one.
///
/// A model writes a heading as `Where things stand: ...`, `## Next`,
/// `**Next:** ...`, `**Next** run the gate.`, `## Next.` or `1. **Next**`. The
/// label still has to open the line: a marked line, or a short title-shaped
/// label before a colon, is a heading. A sentence that carries a colon in the
/// middle stays body text, and a marked label still has to read as one -
/// `**I fixed it. The gate:** is green` stays body.
fn judgment_heading(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    let unbulleted = trimmed.trim_start_matches(['#', '*', '-', ' ']);
    // The furniture comes off before the ordered marker is looked for, so
    // `## 1. Next` opens one heading.
    let ordered = ordered_marker(unbulleted);
    let marked = trimmed.starts_with('#')
        || trimmed.starts_with("**")
        || trimmed.trim_start_matches(['-', ' ']).starts_with("**")
        || ordered.is_some_and(|rest| rest.starts_with("**"));
    let text = match ordered {
        Some(rest) => rest.trim_start_matches(['#', '*', '-', ' ']),
        None => unbulleted,
    };
    if text.is_empty() {
        return None;
    }
    let emphasis = text.split_once("**").filter(|(_, rest)| !rest.trim().is_empty());
    let colon = text.split_once(':');
    let (label, rest) = match (marked, emphasis) {
        // **Whichever delimiter opens first ends the label.** A colon before
        // the closing emphasis wins, so `Where things stand: the **cut** is
        // in` keeps its whole label.
        (true, Some((label, rest))) => match colon {
            Some((colon_label, colon_rest)) if colon_label.len() < label.len() => {
                (colon_label, Some(colon_rest))
            }
            _ => (label, Some(rest)),
        },
        _ => match colon {
            Some((label, rest)) => (label, Some(rest)),
            None if marked => (text, None),
            None => return None,
        },
    };
    // `**Now:**` closes the emphasis around the label. Only that literal pair
    // comes off, so a body's own `*emphasis*` survives.
    let label =
        label.trim_end_matches("**").trim().trim_end_matches(':').trim_end_matches('.').trim();
    if !heading_label(label, marked) {
        return None;
    }
    let body = rest.map_or_else(String::new, |rest| {
        // The label's closing emphasis comes off only when the body begins
        // with it, then the delimiter's own colon (`**Next**: run`). A body
        // that opens with its own bold or colon keeps it (`Next: **run**`,
        // `Next: ::1`).
        let rest = strip_emphasis(rest);
        rest.strip_prefix(':').unwrap_or(rest).trim().to_owned()
    });
    Some((label.to_owned(), body))
}

/// Whether `label` reads as a heading rather than the front of a sentence.
/// A marked line may be a longer title; a bare one has to be short and
/// title-shaped.
fn heading_label(label: &str, marked: bool) -> bool {
    let chars = label.chars().count();
    if chars == 0 || chars > if marked { 60 } else { 40 } {
        return false;
    }
    if label.contains(['.', '!', '?', ',']) {
        return false;
    }
    marked
        || label.chars().next().is_some_and(char::is_uppercase)
            && label.chars().all(|c| c.is_alphanumeric() || c == ' ' || c == '\'' || c == '-')
}

/// The text after a leading `1.` / `1)` marker, or `None` when there is none.
///
/// A list marker is followed by a space, which is what keeps `2024 report`
/// and `1.5 million` prose.
fn ordered_marker(text: &str) -> Option<&str> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let rest = text[digits..].strip_prefix('.').or_else(|| text[digits..].strip_prefix(')'))?;
    rest.starts_with(' ').then(|| rest.trim_start())
}

/// The label's own closing `**`, and only that literal pair.
fn strip_emphasis(text: &str) -> &str {
    text.strip_prefix("**").unwrap_or(text)
}

/// Keep the whole half under its ceiling. A cut is stated - the brief never
/// silently loses the tail of what the old session wrote.
fn cap_judgment(mut sections: Vec<HandoffSection>) -> Vec<HandoffSection> {
    let mut budget = JUDGMENT_CAP;
    let mut kept: Vec<HandoffSection> = Vec::new();
    let mut cut = false;
    for section in sections.drain(..) {
        let mut lines = Vec::new();
        for line in section.lines {
            let cost = line.chars().count() + 1;
            if cost > budget {
                cut = true;
                break;
            }
            budget -= cost;
            lines.push(line);
        }
        if !lines.is_empty() {
            kept.push(HandoffSection { label: section.label, lines });
        }
        if cut {
            break;
        }
    }
    if cut {
        // The cut is stated even when nothing fit: a half that silently
        // vanished would read as a reply that said nothing.
        match kept.last_mut() {
            Some(section) => section
                .lines
                .push("[the rest of this reply is in the transcript named above]".to_owned()),
            None => kept.push(HandoffSection {
                label: "note".to_owned(),
                lines: vec![
                    "[the reply was longer than the brief allows; it is in the transcript \
                     named above]"
                        .to_owned(),
                ],
            }),
        }
    }
    kept
}

/// The brief as the successor receives it.
///
/// **Which half is authoritative is stated first.** PART 1 is read off the
/// transcript, git and the board, so it is the half the successor trusts for
/// facts; PART 2 is its predecessor's own account, written in whatever shape
/// that session chose.
pub(crate) fn brief_text(pair: &str, brief: &forge_primitives::HandoffBrief) -> String {
    let mut out = format!("HANDOFF - {pair}\n");
    // **A source row is forge's sentence inside the session's half**, so both
    // the precedence line and the part header name the exception rather than
    // letting it read as the predecessor's words.
    let sourced = brief.judgment.iter().any(|section| section.label == "source");
    out.push_str(if sourced {
        "\nPART 1 is forge's own ground truth and is authoritative for facts; PART 2 is the \
         handing-over session's own words, apart from the source row forge added.\n"
    } else {
        "\nPART 1 is forge's own ground truth and is authoritative for facts; PART 2 is the \
         handing-over session's own words.\n"
    });
    out.push_str("\nPART 1: GROUND TRUTH (written by forge, not by a model)\n");
    render_sections(&mut out, &brief.ground_truth);
    if sourced {
        out.push_str(
            "\nPART 2: JUDGMENT (the source row is forge's; the rest is the session's own \
             words)\n",
        );
    } else {
        out.push_str("\nPART 2: JUDGMENT (written by the session that is handing over)\n");
    }
    render_sections(&mut out, &brief.judgment);
    out
}

fn render_sections(out: &mut String, sections: &[HandoffSection]) {
    use std::fmt::Write as _;
    for section in sections {
        for (at, line) in section.lines.iter().enumerate() {
            let _ = if at == 0 {
                writeln!(out, "{}: {line}", section.label)
            } else {
                writeln!(out, "    {line}")
            };
        }
        if section.lines.is_empty() {
            let _ = writeln!(out, "{}:", section.label);
        }
    }
}

/// The prompt's opening. `is_machine_prompt` recognizes forge's own judgment
/// prompt by this prefix, so whatever procedure the turn runs, it opens here.
/// The prefix `is_machine_prompt` matches, shared so the prompt and the
/// matcher cannot drift apart.
const MACHINE_PREFIX: &str = "A handoff is starting for this session:";

/// The opening, built from the matcher's prefix so the two cannot drift.
fn judgment_opening() -> String {
    format!(
        "{MACHINE_PREFIX} forge will replace it with a new session that continues the work. \
         This turn has two jobs, in this order, and it ends on the text that becomes the \
         judgment half of the brief the new session is given."
    )
}

/// What the turn is told to do: run the skill, then exit through the tool.
const JUDGMENT_BODY: &str = "\
Invoke the handoff skill and follow it. It completes this session's learnings \
into memory, records what is still running and hands it over so the new session \
can continue it, then calls `agents__handoff` with the note. If this environment \
has no such skill, do those three steps from this prompt: memory first, then \
hand over what is running, then call `agents__handoff` with the note.";

/// Forge's output contract for the note the exit call carries.
///
/// **The minimum, not a template.** Forge asks for the continuation the next
/// session needs and no shape to write it in, so the note can read however its
/// author finds clearest.
const JUDGMENT_CONTRACT: &str = "\
Write the continuation the next session needs, in whatever shape reads best - \
there is no set of headings to fill in. It must carry: where things stand, and \
what is done and verified; what is in flight, with the row, PR, branch or \
session id that names it; what you tried that failed, and what stopped it; and \
the exact next action, with the file, command or row it starts at. It must also \
carry the live state this session started: every subagent by task and \
transcript, every running background command or monitor by command and output \
path, and every worktree this session created by path and branch, each with the \
door that continues or restarts it. PART 1 carries the project's own state - \
the other live workers, the live crons and the open board rows, capped - so \
point at it rather than repeating it. \
Point at what you recorded instead of retelling it: the memory files by name, \
the rolling handoff document, the board rows by id, the PR numbers, the \
transcript. Never write a key, token, password or personal data into the note. \
This note is Step 2's handoff document; pass the same text to `agents__handoff` \
as `brief`. Keep it under 400 words.";

/// The judgment prompt the turn runs: forge's own words, the skill it names,
/// and the output contract for the note the exit call carries.
pub(crate) fn judgment_prompt() -> String {
    format!("{}\n\n{JUDGMENT_BODY}\n\n{JUDGMENT_CONTRACT}", judgment_opening())
}

/// The handoff skill forge ships and installs into the config dir.
const SKILL: &str = include_str!("handoff/SKILL.md");

/// The wizard skill's procedure, and the bash library its stages ride.
const WIZARD_SKILL: &str = include_str!("wizard/SKILL.md");
const WIZARD_TEMPLATE: &str = include_str!("wizard/template.sh");

/// One skill forge ships: its name, every file that lands in
/// `<config_dir>/skills/<name>/`, and the files a previous version
/// installed that the current asset no longer carries.
pub struct ShippedSkill {
    pub name: &'static str,
    pub files: &'static [(&'static str, &'static str)],
    /// **Only these names, and a temp file the installer itself left
    /// behind, are ever swept.** The skills directory is the person's own as
    /// well as forge's: anything else they put beside ours is theirs and is
    /// left alone.
    pub retired: &'static [&'static str],
}

const HANDOFF_FILES: &[(&str, &str)] = &[("SKILL.md", SKILL)];
const WIZARD_FILES: &[(&str, &str)] =
    &[("SKILL.md", WIZARD_SKILL), ("template.sh", WIZARD_TEMPLATE)];

/// Every skill forge installs at boot.
///
/// **Handoff stays first and keeps its installed path.** Its directory and
/// bytes are what an existing config dir already holds and what the handoff
/// prompt invokes; the wizard is a second directory beside it.
const SHIPPED_SKILLS: &[ShippedSkill] = &[
    ShippedSkill { name: "handoff", files: HANDOFF_FILES, retired: &[] },
    ShippedSkill { name: "wizard", files: WIZARD_FILES, retired: &[] },
];

/// The skills forge installs at boot.
pub fn shipped_skills() -> &'static [ShippedSkill] {
    SHIPPED_SKILLS
}

/// How an install left a skill on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillInstall {
    Created,
    Replaced,
    /// The content was already current; only a `*.tmp` leftover or a
    /// retired file was removed. **No file was written**, so a boot that
    /// sees this must not say the skill was written.
    Swept,
    Unchanged,
}

/// The directory one shipped skill installs into:
/// `<config_dir>/skills/<name>/`.
pub fn skill_dir(config_dir: &Path, name: &str) -> PathBuf {
    config_dir.join("skills").join(name)
}

/// The file a skill's procedure lands in:
/// `<config_dir>/skills/<name>/SKILL.md`.
pub fn skill_path(config_dir: &Path, name: &str) -> PathBuf {
    skill_dir(config_dir, name).join("SKILL.md")
}

/// Install one shipped skill into [`skill_dir`].
///
/// **forge.toml is not written by this path; these skill directories are
/// forge's own inside the config dir.** Every file is compared byte for byte
/// and only the ones that differ are rewritten, all staged as temp files
/// first and renamed together, so a failed write never lands a half-updated
/// skill. A failed second rename can still leave the files split, and the
/// next boot finishes it. A temp file this installer left behind, or a name
/// the skill retired, is removed; nothing else in the directory is, because
/// the person's own files live there too.
pub fn install_skill(config_dir: &Path, skill: &ShippedSkill) -> std::io::Result<SkillInstall> {
    let dir = skill_dir(config_dir, skill.name);
    // **A symlinked skill directory is refused, not followed.** Writing
    // through it would put forge's files wherever the link points, and the
    // sweep would read outside the config dir.
    if let Ok(metadata) = std::fs::symlink_metadata(&dir)
        && metadata.file_type().is_symlink()
    {
        tracing::warn!(
            target: "forge_workspace::skills",
            event_name = "skill_dir_is_a_symlink",
            skill = skill.name,
            path = %dir.display(),
            "the skill directory is a symlink; nothing is installed through it",
        );
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{}: the skill directory is a symlink", dir.display()),
        ));
    }
    let mut held_a_copy = false;
    let mut differing: Vec<(&'static str, &'static str)> = Vec::new();
    for (name, contents) in skill.files {
        match std::fs::read(dir.join(name)) {
            Ok(existing) => {
                held_a_copy = true;
                if existing != contents.as_bytes() {
                    differing.push((name, contents));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                differing.push((name, contents));
            }
            Err(error) => return Err(named(&error, &dir.join(name))),
        }
    }

    let sweep = sweep_candidates(&dir, skill);
    let outcome = if !held_a_copy {
        SkillInstall::Created
    } else if differing.is_empty() && sweep.is_empty() {
        return Ok(SkillInstall::Unchanged);
    } else if differing.is_empty() {
        // **A sweep is not a write.** The content was already current, so
        // the boot's line must not claim the skill was written.
        SkillInstall::Swept
    } else {
        SkillInstall::Replaced
    };

    std::fs::create_dir_all(&dir)?;
    // **All content is staged before any of it is renamed into place.** A
    // two-file skill whose second write failed would otherwise leave the
    // first file new and the second old.
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(differing.len());
    for (name, contents) in &differing {
        let path = dir.join(name);
        let temp = dir.join(format!("{name}.tmp"));
        if let Err(error) = std::fs::write(&temp, contents.as_bytes()) {
            let _ = std::fs::remove_file(&temp);
            remove_all(&staged);
            return Err(named(&error, &path));
        }
        staged.push((temp, path));
    }
    for (temp, path) in &staged {
        // **Nothing half-written is left behind.** The temps sit in the
        // config dir a sync daemon watches, so a failure removes every one.
        if let Err(error) = std::fs::rename(temp, path) {
            remove_all(&staged);
            return Err(named(&error, path));
        }
    }

    // **A removal that fails is not an install that failed.** The new bytes
    // are already on disk; the leftover is retried on the next boot, and a
    // WARN says so without sending the boot down its failure line.
    let mut removed = 0_usize;
    for path in &sweep {
        match std::fs::remove_file(path) {
            Ok(()) => {
                removed += 1;
                tracing::debug!(
                    target: "forge_workspace::skills",
                    event_name = "skill_file_removed",
                    skill = skill.name,
                    path = %path.display(),
                    "a skill file was removed",
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                target: "forge_workspace::skills",
                event_name = "skill_file_remove_failed",
                skill = skill.name,
                path = %path.display(),
                %error,
                "a skill file could not be removed; the install itself is unaffected",
            ),
        }
    }
    if removed > 0 {
        tracing::info!(
            target: "forge_workspace::skills",
            event_name = "skill_files_swept",
            skill = skill.name,
            removed,
            "skill files were removed",
        );
    }
    Ok(outcome)
}

/// The files inside one skill's directory that are forge's to remove: the
/// `{file}.tmp` one of its own files leaves when a write failed, or a name
/// the skill retires.
///
/// **Only its own temp names.** The directory sits in a sync-replicated
/// tree, so any other `.tmp` beside it belongs to something else. A name the
/// asset still ships is never swept, even when it is also listed as retired:
/// a future asset ending in `.tmp` would otherwise delete itself on its next
/// boot.
fn sweep_candidates(dir: &Path, skill: &ShippedSkill) -> Vec<PathBuf> {
    let mut sweep = Vec::new();
    let mut push = |path: PathBuf| {
        if std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_file()) {
            sweep.push(path);
        }
    };
    for (name, _) in skill.files {
        push(dir.join(format!("{name}.tmp")));
    }
    for retired in skill.retired {
        if !skill.files.iter().any(|(name, _)| name == retired) {
            push(dir.join(retired));
        }
    }
    sweep
}

fn remove_all(staged: &[(PathBuf, PathBuf)]) {
    for (temp, _) in staged {
        let _ = std::fs::remove_file(temp);
    }
}

fn named(error: &std::io::Error, path: &Path) -> std::io::Error {
    std::io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

/// A prompt held because the seat was swapping its occupant.
#[derive(Debug, Clone)]
pub(crate) struct HeldPrompt {
    pub text: String,
    pub attachments: Vec<forge_primitives::ImageAttachment>,
    pub source: crate::protocol::PromptSource,
    /// The id the prompt was dispatched under. The successor dispatches under
    /// the same id, because the transcript row and the live row share it, and
    /// a cron's schedule pairing is stored under it - a fresh one at drain
    /// leaves the row with no block (#1815).
    pub uuid: String,
    /// The seat that sent it, when a peer message has one: a handoff that
    /// never reaches a successor answers that sender, the way the parked
    /// bucket does, rather than only telling the seat.
    pub sender: Option<SessionSlot>,
}

/// The handoff a session arrived by, while its first turns are measured.
#[derive(Debug, Clone)]
pub(crate) struct SuccessorWatch {
    /// The occupant the handoff named.
    pub to: String,
    /// Prompts counted so far, matching what `successor_counts` counts.
    pub turns: u32,
    /// What its predecessor had read.
    pub predecessor_reads: Vec<String>,
    /// The tenth prompt has run; the measurement is taken at its turn end,
    /// when the transcript holds all ten.
    pub measure_at_boundary: bool,
}

/// What a swap left for the occupant that continues: the text it is given,
/// and the record the seat draws. Held until that occupant connects.
#[derive(Debug, Clone)]
pub(crate) struct PendingBrief {
    /// The occupant this was written for. A connect under any other id is
    /// not the session the brief belongs to.
    pub to: String,
    pub text: String,
}

/// The fill reading a handoff fired on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FillReading {
    /// The share, rounded, as the row draws it.
    pub percent: u8,
    pub total_tokens: u64,
    pub max_tokens: u64,
}

impl FillReading {
    /// Whether the seat has crossed `at_percent`.
    ///
    /// **Compared on the pair, not the rounded share.** Rounding first would
    /// fire a 84.6% reading at a 85% threshold; the record carries both
    /// numbers so a later reader can see the exact ratio the trigger saw.
    pub fn fires(&self, at_percent: u8) -> bool {
        if self.max_tokens == 0 {
            // A reading that named only its share: all this can compare.
            return self.percent >= at_percent;
        }
        self.total_tokens.saturating_mul(100)
            >= u64::from(at_percent).saturating_mul(self.max_tokens)
    }
}

/// One handoff, decided and ready to run.
pub(crate) struct SwapRequest {
    pub slot: SessionSlot,
    pub from: String,
    pub to: String,
    pub reason: HandoffReason,
    pub fill: Option<FillReading>,
    pub at_percent: u8,
    pub role: Role,
    pub judgment: Vec<HandoffSection>,
    pub cwd: String,
    pub launch_settings: SessionLaunchSettings,
    /// The token the gate was opened under; the build abandons if it is no
    /// longer the current one.
    pub token: Option<u64>,
}

impl crate::Workspace {
    /// Hold the brief a handoff has written until its successor connects.
    pub(crate) fn set_pending_brief(&self, slot: &SessionSlot, brief: PendingBrief) {
        self.pending_handoffs.lock().insert(slot.clone(), brief);
    }

    /// Take the brief a swap left for `slot`, if one is waiting.
    pub(crate) fn take_pending_brief(&self, slot: &SessionSlot) -> Option<PendingBrief> {
        self.pending_handoffs.lock().remove(slot)
    }

    /// Forget a brief whose swap never reached its successor.
    pub(crate) fn clear_pending_brief(&self, slot: &SessionSlot) {
        self.pending_handoffs.lock().remove(slot);
    }

    /// Mark the seat as swapping its occupant: from the moment the brief is
    /// built until the successor connects, a prompt aimed at it is held
    /// rather than run by the session on its way out.
    pub(crate) fn begin_swap(&self, slot: &SessionSlot) -> u64 {
        let token = self.swap_epochs.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        self.swapping.lock().insert(slot.clone(), token);
        token
    }

    /// Whether a swap is in flight on this seat.
    pub(crate) fn swap_in_progress(&self, slot: &SessionSlot) -> bool {
        self.swapping.lock().contains_key(slot)
    }

    /// Whether a handoff owns this seat's composer right now: its judgment
    /// turn is running, or the swap it opened is still building or spawning.
    ///
    /// **The domain's own flag is cleared at the swap**, before the successor
    /// connects - so a page attaching in that window would otherwise read a
    /// live composer over a seat that has no session at all.
    pub fn handoff_in_flight(&self, slot: &SessionSlot) -> bool {
        self.swap_in_progress(slot)
            || self.domain_session_for(slot).is_some_and(|domain| domain.lock().handoff.awaiting)
    }

    /// End the machine turn a handoff raised, wherever its build stops.
    ///
    /// **Every path out of the build that leaves no successor needs this.**
    /// The frame at the handoff's begin is the live page's only source, and a
    /// successor's record read is what normally clears it - so a build that
    /// stops without one would leave the seat's composer down for good.
    fn end_machine_turn(&self, slot: &SessionSlot) {
        let _ =
            self.update_tx.send(SessionUpdate::MachineTurn { key: slot.clone(), machine: None });
    }

    /// Whether `token` still owns the seat's swap.
    ///
    /// **A build that lost the seat must not spawn.** A replacement during
    /// `ground_truth` closes the gate, and a later handoff may open a new
    /// one; only the token says whether the NewSession this build is about
    /// to dispatch is still its own.
    pub(crate) fn swap_is_current(&self, slot: &SessionSlot, token: u64) -> bool {
        self.swapping.lock().get(slot) == Some(&token)
    }

    /// Dispatch a peer message's prompt, holding it for the successor when a
    /// swap is in flight and keeping its sender so a handoff that fails can
    /// answer it.
    pub(crate) fn dispatch_peer_prompt_under(
        self: &Arc<Self>,
        caller: &SessionSlot,
        key: &SessionSlot,
        text: String,
        uuid: String,
    ) -> Result<(), crate::DispatchError> {
        let held = HeldPrompt {
            text: text.clone(),
            attachments: Vec::new(),
            source: crate::protocol::PromptSource::Peer,
            uuid: uuid.clone(),
            sender: Some(caller.clone()),
        };
        if self.hold_prompt(key, held) {
            return Ok(());
        }
        let fallback = Message::display_only_user(text.clone(), uuid.clone());
        let result = self.route(Command::PromptUnder {
            key: key.clone(),
            text,
            attachments: Vec::new(),
            uuid,
            source: crate::protocol::PromptSource::Peer,
            dispatch_id: None,
        });
        if result.is_err() {
            self.send_never_routed_row(key, fallback, crate::protocol::PromptSource::Peer);
        }
        result
    }

    /// Hold a prompt for the successor. `true` when a swap took it.
    pub(crate) fn hold_prompt(&self, slot: &SessionSlot, prompt: HeldPrompt) -> bool {
        if !self.swap_in_progress(slot) {
            return false;
        }
        self.held_prompts.lock().entry(slot.clone()).or_default().push(prompt);
        true
    }

    /// End the swap and take everything held for it, in arrival order.
    pub(crate) fn end_swap(&self, slot: &SessionSlot) -> Vec<HeldPrompt> {
        self.swapping.lock().remove(slot);
        self.held_prompts.lock().remove(slot).unwrap_or_default()
    }

    /// Write one handoff to the store, which is what `at_percent` is tuned
    /// from later. A store that cannot write is logged, never a reason to
    /// hold up the swap: the session is already handing over.
    pub(crate) fn record_handoff(&self, record: &HandoffRecord, predecessor_reads: &[String]) {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else { return };
        if let Err(error) = crate::store::handoffs::put(db, record, predecessor_reads) {
            tracing::warn!(
                target: "forge_workspace::handoff",
                event_name = "handoff_record_failed",
                slot = %record.slot.display(),
                %error,
                "the handoff record could not be written; the swap itself is unaffected",
            );
        }
    }

    /// The brief waiting for `slot`'s successor, when one is.
    pub(crate) fn pending_brief_for(&self, slot: &SessionSlot) -> Option<PendingBrief> {
        self.pending_handoffs.lock().get(slot).cloned()
    }

    /// The handoff `occupant` arrived by, if it arrived by one.
    pub(crate) fn handoff_for_successor(
        &self,
        slot: &SessionSlot,
        occupant: &str,
    ) -> Option<(HandoffRecord, Vec<String>)> {
        let guard = self.db.lock();
        let db = guard.as_ref()?;
        match crate::store::handoffs::for_successor(db, slot, occupant) {
            Ok(found) => found,
            Err(error) => {
                tracing::warn!(
                    target: "forge_workspace::handoff",
                    event_name = "handoff_record_unreadable",
                    slot = %slot.display(),
                    %error,
                    "the handoff record could not be read; this seat's first turns go unmeasured",
                );
                None
            }
        }
    }

    /// Measure the successor's first turns off its own transcript and write
    /// them onto the record. Runs detached: the read is a whole transcript
    /// and the seat has work to do.
    pub(crate) fn measure_successor(
        self: &Arc<Self>,
        slot: SessionSlot,
        occupant: String,
        cwd: String,
        predecessor_reads: Vec<String>,
    ) {
        let workspace = Arc::clone(self);
        tokio::spawn(async move {
            let config_dir = workspace.config_dir().to_path_buf();
            let read_id = occupant.clone();
            // The successor's OWN reads are what the measurement counts; a
            // sub-agent's reads are not the successor re-reading the brief.
            let read = tokio::task::spawn_blocking(move || {
                forge_agent::session_history_main_thread(&config_dir, &read_id, &cwd)
            })
            .await;
            let messages = read.map(|history| history.messages).unwrap_or_default();
            let Some(counts) = successor_measurement(&messages, &predecessor_reads) else {
                tracing::debug!(
                    target: "forge_workspace::handoff",
                    event_name = "handoff_successor_measurement_skipped",
                    slot = %slot.display(),
                    "the successor's transcript read answered nothing; no counts are written",
                );
                return;
            };
            let guard = workspace.db.lock();
            let Some(db) = guard.as_ref() else { return };
            if let Err(error) = crate::store::handoffs::set_successor(db, &slot, &occupant, counts)
            {
                tracing::warn!(
                    target: "forge_workspace::handoff",
                    event_name = "handoff_successor_measurement_failed",
                    slot = %slot.display(),
                    %error,
                    "the successor's first turns could not be written to the record",
                );
            }
        });
    }

    /// The project's live workers and crons, for the brief's live-state
    /// section. `None` when the project does not resolve, which is the same
    /// reach the worker registry has.
    ///
    /// **The seat itself is not a worker to resume.** A handoff swaps the
    /// session id and leaves the slot, so the row at this slot belongs to the
    /// successor; naming it would tell the successor to message itself.
    pub(crate) fn project_live_state(&self, slot: &SessionSlot) -> Option<LiveState> {
        let project =
            self.list_projects().into_iter().find(|project| project.name == slot.project())?;
        let workers = self
            .list_live_workers(&project.key)
            .iter()
            .filter(|entry| &entry.slot != slot)
            .map(|entry| worker_live_line(&self.worker_status_snapshot(entry)))
            .collect();
        let crons = self
            .crons_for_project(slot.project())
            .iter()
            .map(|cron| {
                let owner = cron.team_role.as_deref().unwrap_or("lead");
                format!(
                    "{} (owner {owner}), next {}",
                    cron.id.as_str(),
                    fmt_rfc3339(cron.next_fire)
                )
            })
            .collect();
        Some(LiveState {
            workers,
            crons,
            crons_unreadable: self.durable_crons_unavailable(),
            board_unreadable: self.durable_tasks_unavailable(),
        })
    }

    /// Run a handoff: build the ground truth, announce the swap, and start the
    /// new session on the same order `/new` uses.
    ///
    /// The build reads the transcript and probes git, so it runs off the
    /// actor that decided it. The swap signal goes out before the spawn, so
    /// the seat knows the join before the successor's transcript starts.
    pub(crate) fn start_handoff(self: &Arc<Self>, request: SwapRequest) {
        let workspace = Arc::clone(self);
        tokio::spawn(async move {
            workspace.run_handoff(request).await;
        });
    }

    async fn run_handoff(self: Arc<Self>, request: SwapRequest) {
        // **The gate was opened at the decision, and the token says whether
        // it is still this build's.** A replacement during the read below
        // closes it, and a later handoff may open a new one; this build must
        // not then spawn a second successor.
        let Some(token) = request.token else {
            tracing::debug!(
                target: "forge_workspace::handoff",
                event_name = "handoff_build_without_token",
                slot = %request.slot.display(),
                "a handoff build had no swap token; it is not run",
            );
            self.end_machine_turn(&request.slot);
            return;
        };
        if !self.swap_is_current(&request.slot, token) {
            tracing::debug!(
                target: "forge_workspace::handoff",
                event_name = "handoff_build_lost_the_seat",
                slot = %request.slot.display(),
                "the swap gate closed before the build began; the handoff is not run",
            );
            self.end_machine_turn(&request.slot);
            return;
        }
        let cwd = PathBuf::from(&request.cwd);
        let transcript_path = transcript_path(self.config_dir(), &cwd, &request.from);
        let board: Vec<Task> = self
            .board_rows(request.slot.project(), SystemTime::now(), crate::board::DEFAULT_STALE_SECS)
            .into_iter()
            .map(|row| row.task)
            .collect();
        let seat = HandoffSeat {
            slot: &request.slot,
            from: &request.from,
            cwd: &cwd,
            transcript_path: &transcript_path,
            role: request.role.clone(),
        };
        let registry = self.project_live_state(&request.slot);
        let board_unreadable = registry.as_ref().is_some_and(|live| live.board_unreadable);
        let live = {
            let mut sections = live_state_sections(registry.as_ref(), &board, &request.slot);
            let domain = self.domain_session_for(&request.slot);
            match domain {
                Some(domain) => sections.extend(live_work_sections(Some(&domain.lock()))),
                None => sections.extend(live_work_sections(None)),
            }
            sections
        };
        let truth = ground_truth(self.config_dir(), &seat, &board, board_unreadable, live).await;
        let GroundTruth { sections, cycle, reads } = truth;
        let record = HandoffRecord {
            slot: request.slot.clone(),
            from: request.from.clone(),
            to: request.to.clone(),
            reason: request.reason,
            fill_percent: request.fill.map(|fill| fill.percent),
            total_tokens: request.fill.map(|fill| fill.total_tokens),
            max_tokens: request.fill.map(|fill| fill.max_tokens),
            at_percent: request.at_percent,
            brief: HandoffBrief { ground_truth: sections, judgment: request.judgment },
            transcript_path: transcript_path.display().to_string(),
            at: crate::install::rfc3339_now(),
            cycle,
            successor: None,
        };
        let text = brief_text(&record.pair(), &record.brief);
        // **The seat is checked again with the build in hand.** The read and
        // the git probe take seconds, and a replacement in that stretch
        // means this successor is no longer the seat's: no row, no brief and
        // no spawn.
        if !self.swap_is_current(&request.slot, token) {
            tracing::debug!(
                target: "forge_workspace::handoff",
                event_name = "handoff_build_lost_the_seat",
                slot = %request.slot.display(),
                "the swap gate closed while the brief was built; the handoff is not run",
            );
            self.end_machine_turn(&request.slot);
            return;
        }
        self.record_handoff(&record, &reads);
        // The brief is held before the swap signal and the spawn, so a
        // successor that connects immediately cannot outrun it.
        self.set_pending_brief(&request.slot, PendingBrief { to: request.to.clone(), text });
        let _ = self
            .update_tx
            .send(SessionUpdate::Handoff { key: request.slot.clone(), handoff: record });
        // **A swap is a replacement**: the previous occupant's tabs close
        // before its successor starts, or the new occupant's first call would
        // inherit them. A parked hand-off's tab is the fleet's to keep.
        self.replace_browser_seat(&request.slot);
        if let Err(error) = self.dispatch(Command::NewSession {
            key: request.slot.clone(),
            cwd: request.cwd,
            launch_settings: request.launch_settings,
            session_id: Some(request.to),
        }) {
            self.clear_pending_brief(&request.slot);
            let held = self.end_swap(&request.slot);
            if !held.is_empty() {
                tracing::warn!(
                    target: "forge_workspace::handoff",
                    event_name = "handoff_prompts_dropped",
                    slot = %request.slot.display(),
                    held = held.len(),
                    "the handoff could not start its successor; prompts held for it were dropped",
                );
            }
            for prompt in &held {
                // The press never ran, so its composer mark settles here with
                // its reason on the item itself.
                let (state, source) = crate::session_task::forge_not_sent(
                    "the handoff failed before this prompt could run",
                    "the successor never started",
                );
                if let Some(domain) = self.domain_session_for(&request.slot) {
                    domain.lock().record_queue_ending(
                        prompt.text.clone(),
                        "the handoff failed before this prompt could run".to_owned(),
                        prompt.source,
                    );
                }
                let _ = self.update_tx.send(SessionUpdate::PromptLifecycle {
                    key: request.slot.clone(),
                    uuid: prompt.uuid.clone(),
                    state,
                    source,
                });
                if let Some(sender) = &prompt.sender {
                    self.notice_undelivered_message(
                        sender,
                        &request.slot,
                        crate::mcp::peers::types::PeerFailureReason::TargetConnectionFailed,
                    );
                }
            }
            let _ = self.update_tx.send(SessionUpdate::Notice {
                key: request.slot.clone(),
                id: crate::protocol::new_notice_id(),
                severity: NoticeSeverity::Error,
                text: format!("the handoff could not start a new session: {error}"),
            });
            self.end_machine_turn(&request.slot);
        }
    }
}

/// A fresh session id, deliberately NOT recorded against a slot's row.
///
/// **A handoff records its successor on Connected, not before the spawn.**
/// Minting-and-recording ahead of a spawn that then fails would leave the
/// next boot resuming an id that never ran, which an empty session then fills
/// and a handoff record claims to have joined.
pub(crate) fn mint_session_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Where a session's transcript lives: the project directory the run's cwd
/// hashes to, then the id.
pub(crate) fn transcript_path(config_dir: &Path, cwd: &Path, session_id: &str) -> PathBuf {
    let cwd = cwd.to_string_lossy();
    let key = forge_agent::userdata::catalog::scan::project_key_for_directory(
        (!cwd.is_empty()).then_some(cwd.as_ref()),
    );
    forge_sdk::projects_dir_for(config_dir).join(key).join(format!("{session_id}.jsonl"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_primitives::messages::{AssistantEnvelope, Extras, Usage, UserEnvelope};
    use forge_primitives::tasks::{LinkKind, TaskLink};

    fn user(text: &str) -> Message {
        Message::User {
            message: UserEnvelope {
                role: "user".to_owned(),
                content: vec![ContentBlock::Text { text: text.to_owned(), extras: Extras::new() }],
                extras: Extras::new(),
            },
            session_id: "s".to_owned(),
            parent_tool_use_id: None,
            uuid: None,
            tool_use_result: None,
            timestamp: None,
            synthetic: false,
            extras: Extras::new(),
        }
    }

    fn assistant(content: Vec<ContentBlock>, usage: Option<Usage>) -> Message {
        Message::Assistant {
            message: AssistantEnvelope {
                id: "m".to_owned(),
                role: "assistant".to_owned(),
                model: "a-model".to_owned(),
                content,
                stop_reason: None,
                stop_sequence: None,
                usage,
                extras: Extras::new(),
            },
            session_id: "s".to_owned(),
            parent_tool_use_id: None,
            error: None,
            uuid: None,
            timestamp: None,
            extras: Extras::new(),
        }
    }

    fn text(value: &str) -> ContentBlock {
        ContentBlock::Text { text: value.to_owned(), extras: Extras::new() }
    }

    fn call(id: &str, name: &str, input: serde_json::Value) -> Message {
        assistant(
            vec![ContentBlock::ToolUse {
                id: id.to_owned(),
                name: name.to_owned(),
                input,
                extras: Extras::new(),
            }],
            None,
        )
    }

    fn result(id: &str, output: &str, is_error: bool) -> Message {
        Message::User {
            message: UserEnvelope {
                role: "user".to_owned(),
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: id.to_owned(),
                    content: serde_json::Value::String(output.to_owned()),
                    is_error,
                    extras: Extras::new(),
                }],
                extras: Extras::new(),
            },
            session_id: "s".to_owned(),
            parent_tool_use_id: None,
            uuid: None,
            tool_use_result: None,
            timestamp: None,
            synthetic: false,
            extras: Extras::new(),
        }
    }

    fn usage(input: u64, cache_read: u64) -> Usage {
        Usage {
            input_tokens: input,
            output_tokens: 10,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: cache_read,
            extras: Extras::new(),
        }
    }

    fn task(subject: &str, owner: Option<SessionSlot>, link: Option<&str>) -> Task {
        Task {
            id: forge_primitives::TaskId::from(subject),
            project_name: "forge".to_owned(),
            subject: subject.to_owned(),
            active_form: None,
            detail: None,
            status: TaskStatus::InProgress,
            kind: forge_primitives::tasks::TaskKind::Finite,
            owner,
            parent: None,
            waiting_on: None,
            request: None,
            estimate: None,
            cadence: None,
            rank: None,
            verify: None,
            attested: None,
            reserved: None,
            links: link
                .map(|target| TaskLink {
                    kind: LinkKind::Pr,
                    label: None,
                    target: target.to_owned(),
                    state: None,
                    last_check: None,
                    added_at: SystemTime::UNIX_EPOCH,
                })
                .into_iter()
                .collect(),
            evidence: None,
            version: 0,
            archived_at: None,
            created_at: SystemTime::UNIX_EPOCH,
            updated_at: SystemTime::UNIX_EPOCH,
        }
    }

    fn seat() -> HandoffSeat<'static> {
        HandoffSeat {
            slot: Box::leak(Box::new(SessionSlot::worker("Busytools", "forge", "handoff-cut"))),
            from: "9cfe315c-aaaa-bbbb-cccc-dddddddddddd",
            cwd: Path::new("/tmp/forge"),
            transcript_path: Path::new("/tmp/projects/forge/9cfe315c.jsonl"),
            role: Role::Worker { charter_opening: Some("You build the cut.".to_owned()) },
        }
    }

    /// The seat and the record are what tell the successor which session
    /// this brief belongs to, and where the rest of the truth is.
    ///
    /// **The seat's facts are one labelled row each.** The brief draws a
    /// table, so a fact carried inside another row's value has no column of
    /// its own and reads as part of the label above it.
    #[test]
    fn the_seat_and_the_record_name_the_identity_and_the_transcript() {
        let ground =
            assemble(&seat(), &[], &HandoffGitState::default(), &[], false, &[], Vec::new());
        let labels: Vec<&str> = ground.sections.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(
            &labels[..3],
            ["seat", "cwd", "branch"],
            "the seat block is one fact per row: {labels:?}",
        );
        let values: Vec<Vec<&str>> = ground.sections[..3]
            .iter()
            .map(|section| section.lines.iter().map(String::as_str).collect())
            .collect();
        assert_eq!(
            values,
            vec![
                vec!["Busytools/forge/handoff-cut"],
                vec!["/tmp/forge"],
                vec!["not a git repository"],
            ],
            "each row carries its own value",
        );
        let git = HandoffGitState {
            branch: Some("worktree-handoff-cut".to_owned()),
            head: Some("94cab2f20".to_owned()),
            ..HandoffGitState::default()
        };
        let on_a_branch = assemble(&seat(), &[], &git, &[], false, &[], Vec::new());
        assert_eq!(
            on_a_branch.sections[2].label, "branch",
            "the branch keeps its own row: {:?}",
            on_a_branch.sections[2],
        );
        assert_eq!(
            on_a_branch.sections[2].lines,
            vec!["worktree-handoff-cut @ 94cab2f20".to_owned()],
            "and names the commit it is at",
        );
        let record = ground.sections.last().expect("the record");
        assert_eq!(record.label, "record");
        assert!(
            record.lines.contains(&"/tmp/projects/forge/9cfe315c.jsonl".to_owned()),
            "the transcript path: {:?}",
            record.lines,
        );
        assert!(
            record.lines.contains(&"session 9cfe315c-aaaa-bbbb-cccc-dddddddddddd".to_owned()),
            "and the session id: {:?}",
            record.lines,
        );
        let role = ground.sections.iter().find(|section| section.label == "role").expect("role");
        assert_eq!(
            role.lines,
            vec!["worker, charter opens: You build the cut.".to_owned()],
            "the role line says which charter this brief belongs to",
        );
    }

    /// **Forge's own prompts are not the person's.** A forged row reads back
    /// as a user turn, so without the filter the judgment prompt and the brief
    /// this session arrived by would count as its own turns.
    #[test]
    fn forge_prompts_and_prior_briefs_are_not_turns() {
        let forged = |text: &str| {
            let mut frame = user(text);
            if let Message::User { uuid, .. } = &mut frame {
                *uuid = Some("forge_nudge_7_deadbeef".to_owned());
            }
            frame
        };
        let messages = vec![
            user("ship the handoff"),
            forged("A handoff is starting for this session: its context is nearly full"),
            user("and open the PR"),
            user("HANDOFF - old -> new\n\nPART 1: GROUND TRUTH"),
        ];
        assert_eq!(user_prompt_count(&messages), 2, "only the two real prompts are turns");
    }

    /// The CLI's own user rows are not prompts, and they are not turns a
    /// successor is measured by either.
    #[test]
    fn machine_rows_are_neither_prompts_nor_successor_turns() {
        let messages = vec![
            user("ship the handoff"),
            user("<task-notification>\n<task-id>b1</task-id>\n</task-notification>"),
            user("[Request interrupted by user for tool use]"),
            user("[Your previous response had no visible output. Please continue.]"),
        ];
        assert_eq!(user_prompt_count(&messages), 1, "only the person's own row is a turn");
        let counts = successor_counts(&messages, &[]);
        assert_eq!(counts.turns, 1, "and only that row is a successor turn: {counts:?}");
    }

    /// A peer message runs a turn of its own, so the cycle counts it.
    #[test]
    fn a_peer_message_is_a_turn() {
        let messages = vec![
            user(
                "[Message id=m-1 from agent 'forge/steward' (org 'Busytools')]\n\nis the cron filed?",
            ),
            user("ship the handoff"),
        ];
        assert_eq!(user_prompt_count(&messages), 2, "the peer's row and the person's");
    }

    /// The uncommitted count is the tree's, not the capped list's.
    #[test]
    fn the_uncommitted_count_is_the_trees_not_the_caps() {
        let git = HandoffGitState {
            branch: Some("main".to_owned()),
            head: Some("abc".to_owned()),
            dirty: (0..20).map(|n| format!(" M file{n}.rs")).collect(),
            dirty_total: 60,
            diff: Vec::new(),
        };
        let section = files_section(&[], &git, &[]);
        assert!(
            section
                .lines
                .iter()
                .any(|line| line.contains("uncommitted: 60 paths, newest 20 shown (40 omitted)")),
            "the line states the total and what it omits: {:?}",
            section.lines,
        );
    }

    /// **A sub-agent's calls are the instance's, not the session's.**
    /// A parented Read or Edit never names the predecessor's files or read
    /// set, whether the handoff read folded a sidecar or a caller handed the
    /// fold a parented frame (#1763).
    #[test]
    fn a_subagents_calls_stay_out_of_the_brief() {
        let mut child = call("t-child", "Read", serde_json::json!({ "file_path": "p/child.txt" }));
        if let Message::Assistant { parent_tool_use_id, .. } = &mut child {
            *parent_tool_use_id = Some("toolu_dispatch".to_owned());
        }
        let main = call("t-main", "Edit", serde_json::json!({ "file_path": "p/main.txt" }));
        let messages = vec![child, main];

        let section = files_section(&messages, &HandoffGitState::default(), &[]);
        let body = section.lines.join("\n");

        assert!(body.contains("p/main.txt"), "the session's own edit is named: {body}");
        assert!(!body.contains("p/child.txt"), "a sub-agent's read is not the brief's: {body}");
        assert!(
            !read_set(&messages, &[]).iter().any(|path| path == "p/child.txt"),
            "and it is not in the successor's read set",
        );
    }

    /// The brief names what changed, what was read and what is still
    /// uncommitted: the successor cannot infer any of it from the note.
    #[test]
    fn the_files_section_names_edits_reads_and_the_uncommitted_paths() {
        let messages = vec![
            call("t1", "Read", serde_json::json!({ "file_path": "src/lib.rs" })),
            call("t2", "Edit", serde_json::json!({ "file_path": "src/handoff.rs" })),
            call("t3", "Write", serde_json::json!({ "file_path": "docs/handoff.md" })),
        ];
        let git = HandoffGitState {
            branch: Some("worktree-handoff-cut".to_owned()),
            head: Some("94cab2f20".to_owned()),
            dirty: vec![" M src/handoff.rs".to_owned()],
            dirty_total: 1,
            diff: vec![" src/handoff.rs | 10 +++++-----".to_owned()],
        };
        let section = files_section(&messages, &git, &[]);
        assert!(
            section.lines.contains(&"changed: src/handoff.rs, docs/handoff.md".to_owned()),
            "both edits are named: {:?}",
            section.lines,
        );
        assert!(
            section.lines.contains(&"read: src/lib.rs".to_owned()),
            "the read is named: {:?}",
            section.lines,
        );
        assert!(
            section.lines.contains(&" M src/handoff.rs".to_owned()),
            "the uncommitted path rides whatever git said: {:?}",
            section.lines,
        );
        assert!(
            section.lines.iter().any(|line| line.starts_with("uncommitted: 1 paths")),
            "and the count is stated: {:?}",
            section.lines,
        );
        assert!(
            section.lines.contains(&"diff:".to_owned()),
            "the probe's diff keeps its own block: {:?}",
            section.lines,
        );
        assert!(
            section.lines.iter().any(|line| line.contains("src/handoff.rs | 10")),
            "and carries the hunks under it: {:?}",
            section.lines,
        );
    }

    /// **PART 1 is exactly the mechanical sections, in order.** A section
    /// added back (an account, a model, an ask) or dropped (the board) changes
    /// this list.
    #[test]
    fn the_ground_truth_is_exactly_the_mechanical_sections() {
        let messages = vec![
            user("go"),
            call("t1", "Edit", serde_json::json!({ "file_path": "src/a.rs" })),
            call("t2", "Read", serde_json::json!({ "file_path": "src/b.rs" })),
        ];
        let git = HandoffGitState {
            branch: Some("main".to_owned()),
            head: Some("abc".to_owned()),
            dirty: Vec::new(),
            dirty_total: 0,
            diff: vec![" src/a.rs | 2 ++".to_owned()],
        };
        let ground = assemble(&seat(), &messages, &git, &[], false, &[], live_work_sections(None));
        let labels: Vec<&str> = ground.sections.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "seat",
                "cwd",
                "branch",
                "role",
                "files",
                "board",
                "agents",
                "background",
                "monitors",
                "processes",
                "record",
            ],
            "the brief is exactly the mechanical facts",
        );
    }

    /// A long list keeps the first entry and the newest, and says what it
    /// left out: the first file a successor changed is the one it will
    /// re-read, so a newest-only cut loses the wrong one.
    #[test]
    fn a_long_file_list_keeps_the_first_and_the_newest() {
        let messages: Vec<Message> = (0..12)
            .map(|n| {
                call(
                    &format!("t{n}"),
                    "Edit",
                    serde_json::json!({ "file_path": format!("src/f{n}.rs") }),
                )
            })
            .collect();
        let section = files_section(&messages, &HandoffGitState::default(), &[]);
        let line = section.lines.first().expect("the changed line");
        assert!(line.contains("10 shown of 12 (2 omitted)"), "the omission is stated: {line}");
        assert!(line.contains("src/f0.rs"), "the first is kept: {line}");
        assert!(line.contains("src/f11.rs"), "and the newest: {line}");
        assert!(!line.contains("src/f1.rs"), "the second-oldest is what the cap takes: {line}");
    }

    /// Only the slot's own rows are its work, and their links are what say
    /// which PR and issue the successor is continuing.
    #[test]
    fn the_board_section_lists_only_the_slots_own_rows_and_their_links() {
        let mine = SessionSlot::worker("Busytools", "forge", "handoff-cut");
        let rows = vec![
            task("the automatic handoff", Some(mine.clone()), Some("https://github.com/x/pull/9")),
            task(
                "someone else's work",
                Some(SessionSlot::worker("Busytools", "forge", "other")),
                None,
            ),
        ];
        let section = board_section(&mine, &rows, false);
        assert_eq!(
            section.lines.first().map(String::as_str),
            Some("the automatic handoff (in progress)"),
            "the owned row is drawn with its state",
        );
        assert!(
            section.lines.contains(&"pr: https://github.com/x/pull/9".to_owned()),
            "and its link: {:?}",
            section.lines,
        );
        assert!(
            !section.lines.iter().any(|line| line.contains("someone else")),
            "another seat's row is not the successor's work: {:?}",
            section.lines,
        );
    }

    /// **PART 1 carries what is still running.** The successor has to know
    /// what to resume; the note is an index and may mention it, but the live
    /// set is a fact forge reads itself.
    #[test]
    fn the_live_work_sections_list_agents_background_monitors_and_processes() {
        let mut domain = crate::domain_session::DomainSession::new(
            SessionSlot::worker("Busytools", "forge", "handoff-cut"),
            None,
        );
        domain.card_tracker.apply(&assistant(
            vec![ContentBlock::ToolUse {
                id: "t1".to_owned(),
                name: "Task".to_owned(),
                input: serde_json::json!({
                    "description": "scan the pile",
                    "subagent_type": "Explore",
                    "prompt": "scan",
                }),
                extras: Extras::new(),
            }],
            None,
        ));
        domain.background_tasks = vec![forge_primitives::background::BackgroundTask {
            task_id: "b1".to_owned(),
            is_backgrounded: true,
            task_type: "local_bash".to_owned(),
            description: "cargo watch".to_owned(),
            command: Some("cargo watch".to_owned()),
            tool_use_id: None,
        }];
        domain.monitors = vec![forge_primitives::runtime::MonitorRecord {
            tool_use_id: "m1".to_owned(),
            task_id: Some("mt1".to_owned()),
            description: "watch the build".to_owned(),
            command: "tail -f build.log".to_owned(),
            persistent: false,
            timeout_ms: 0,
            status: forge_primitives::runtime::MonitorStatus::Running,
            output_file: None,
            ended_at: None,
        }];
        domain.process_snapshot = Some(forge_agent::env::processes::ProcessSnapshot {
            processes: vec![forge_agent::env::processes::ProcessEntry {
                pid: 42,
                parent_pid: 1,
                name: "cargo".to_owned(),
                command: "cargo nextest run".to_owned(),
                memory_bytes: 1024,
            }],
            scanned_at: SystemTime::UNIX_EPOCH,
        });

        let sections = live_work_sections(Some(&domain));
        let labels: Vec<&str> = sections.iter().map(|section| section.label.as_str()).collect();
        assert_eq!(labels, ["agents", "background", "monitors", "processes"]);
        assert!(
            sections[0].lines[0].contains("Explore: scan the pile"),
            "the live sub-agent: {:?}",
            sections[0].lines,
        );
        assert!(
            sections[1].lines[0].contains("local_bash: cargo watch [b1]"),
            "the background task: {:?}",
            sections[1].lines,
        );
        assert!(
            sections[2].lines[0].contains("watch the build [m1]"),
            "the monitor: {:?}",
            sections[2].lines,
        );
        assert!(
            sections[3].lines[0].contains("42 cargo: cargo nextest run"),
            "the process: {:?}",
            sections[3].lines,
        );

        let fresh = crate::domain_session::DomainSession::new(
            SessionSlot::worker("Busytools", "forge", "handoff-cut"),
            None,
        );
        let idle = live_work_sections(Some(&fresh));
        assert_eq!(idle[0].lines, vec!["none running".to_owned()]);
        assert_eq!(idle[3].lines, vec!["not scanned".to_owned()], "an absent scan is stated");

        // **Settled work is not live.** A finished sub-agent and a stopped
        // monitor must not list as still running.
        let mut settled = crate::domain_session::DomainSession::new(
            SessionSlot::worker("Busytools", "forge", "handoff-cut"),
            None,
        );
        settled.card_tracker.apply(&assistant(
            vec![ContentBlock::ToolUse {
                id: "t1".to_owned(),
                name: "Task".to_owned(),
                input: serde_json::json!({ "description": "scan the pile", "prompt": "scan" }),
                extras: Extras::new(),
            }],
            None,
        ));
        settled.card_tracker.apply(&result("t1", "done", false));
        settled.monitors = vec![forge_primitives::runtime::MonitorRecord {
            tool_use_id: "m2".to_owned(),
            task_id: Some("mt2".to_owned()),
            description: "watch the build".to_owned(),
            command: "tail -f build.log".to_owned(),
            persistent: false,
            timeout_ms: 0,
            status: forge_primitives::runtime::MonitorStatus::Stopped,
            output_file: None,
            ended_at: None,
        }];
        let done = live_work_sections(Some(&settled));
        assert_eq!(
            done[0].lines,
            vec!["none running".to_owned()],
            "a finished sub-agent is not live",
        );
        let stopped = "a stopped monitor is not live";
        assert_eq!(done[2].lines, vec!["none running".to_owned()], "{stopped}");

        let absent = live_work_sections(None);
        assert_eq!(absent.len(), 4);
        for section in &absent {
            assert_eq!(
                section.lines,
                vec!["not read".to_owned()],
                "an absent domain is stated as unread, not as nothing running",
            );
        }
    }

    /// **The live state is the project's, not only the seat's own.** The
    /// successor inherits the other workers, the crons and every open row,
    /// each with the door that resumes it.
    #[test]
    fn the_live_state_sections_name_workers_crons_and_open_rows_with_their_door() {
        let mine = SessionSlot::worker("Busytools", "forge", "handoff-cut");
        let mut finished =
            task("the landed row", Some(SessionSlot::lead("Busytools", "forge")), None);
        finished.status = TaskStatus::Completed;
        let mut waiting = task("the blocked row", Some(mine.clone()), None);
        waiting.status = TaskStatus::Waiting;
        waiting.waiting_on = Some(forge_primitives::tasks::Waiting {
            kind: Some(forge_primitives::tasks::WaitingKind::User),
            detail: None,
            on: None,
            verification: false,
            parked: false,
            replan: false,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
        });
        let mut reserved = task("the reserved row", None, None);
        reserved.status = TaskStatus::Pending;
        reserved.reserved = Some(forge_primitives::tasks::ReservedBy::User);
        let unowned_moving = task("the unowned cut", None, None);
        let rows = vec![
            task("the handoff cut", Some(mine.clone()), None),
            task("the auth fix", Some(SessionSlot::worker("Busytools", "forge", "builder")), None),
            waiting,
            reserved,
            unowned_moving,
            finished,
        ];
        let live = LiveState {
            workers: vec![
                "Busytools/forge/builder [idle] - message it with `agents__send_message`"
                    .to_owned(),
            ],
            crons: vec!["0f3c (owner lead), next 2026-11-24T09:00:00Z".to_owned()],
            ..LiveState::default()
        };
        let sections = live_state_sections(Some(&live), &rows, &mine);
        let text = sections
            .iter()
            .map(|section| format!("{}: {}", section.label, section.lines.join("\n")))
            .collect::<Vec<_>>()
            .join("\n");
        for clause in [
            "live workers: Busytools/forge/builder [idle] - message it with `agents__send_message`",
            "live crons: each fires on its own",
            "0f3c (owner lead), next 2026-11-24T09:00:00Z",
            "open board rows: yours to continue; an unowned pending row takes `tasks__claim`",
            "the handoff cut [in progress], owner Busytools/forge/handoff-cut - yours to continue",
            "the auth fix [in progress], owner Busytools/forge/builder - held by its owner",
            "the blocked row [waiting], owner Busytools/forge/handoff-cut - yours - waiting on \
             the user's decision",
            "the reserved row [pending], owner unowned - reserved for you",
            "the unowned cut [in progress], owner unowned - nobody holds it - take it with \
             `tasks__update`",
        ] {
            assert!(text.contains(clause), "the live state drops '{clause}': {text}");
        }
        assert!(
            !text.contains("the landed row"),
            "a completed row is not open work to pick up: {text}",
        );

        let empty = live_state_sections(Some(&LiveState::default()), &[], &mine);
        let empty_text =
            empty.iter().map(|section| section.lines.join("\n")).collect::<Vec<_>>().join("\n");
        for idle in ["none live", "none scheduled", "none open"] {
            assert!(empty_text.contains(idle), "an empty project states '{idle}': {empty_text}");
        }
    }

    /// **A big project's brief stays readable.** The worker, cron and open
    /// row lines are capped, and the cut is stated in the singular when it
    /// cuts one.
    #[test]
    fn the_live_state_sections_cap_the_workers_crons_and_open_rows() {
        let seat = SessionSlot::worker("Busytools", "forge", "handoff-cut");
        let live = LiveState {
            workers: (0..21).map(|at| format!("worker {at}")).collect(),
            crons: (0..21).map(|at| format!("cron {at}")).collect(),
            ..LiveState::default()
        };
        let rows: Vec<Task> = (0..21).map(|at| task(&format!("row {at}"), None, None)).collect();
        let sections = live_state_sections(Some(&live), &rows, &seat);
        let workers = &sections[0];
        assert_eq!(workers.lines.len(), LIVE_STATE_CAP + 1, "20 lines and the cut");
        assert_eq!(workers.lines.last().unwrap(), "and 1 more live worker");
        let crons = &sections[1];
        assert_eq!(crons.lines.len(), LIVE_STATE_CAP + 2, "the truth, 20 lines and the cut");
        assert_eq!(crons.lines.first().unwrap(), "each fires on its own");
        assert_eq!(crons.lines.last().unwrap(), "and 1 more live cron");
        let board = &sections[2];
        assert_eq!(board.lines.len(), LIVE_STATE_CAP + 2, "the truth, 20 lines and the cut");
        assert_eq!(board.lines.last().unwrap(), "and 1 more open row");

        // The plural branch states the count against the plural noun.
        let live = LiveState {
            workers: (0..22).map(|at| format!("worker {at}")).collect(),
            ..LiveState::default()
        };
        let sections = live_state_sections(Some(&live), &[], &seat);
        assert_eq!(sections[0].lines.last().unwrap(), "and 2 more live workers");
    }

    /// **A worker's line carries its state and the door that state takes.**
    /// A live worker takes a message; a failed one carries its diagnostic and
    /// the spawn that resumes it; a restarting one names its heal. The line
    /// never puts the Rust variant's `Debug` name in the brief.
    #[test]
    fn a_worker_line_carries_its_status_and_the_door_that_state_takes() {
        let worker = |status: WorkerLiveness, diagnostic: Option<&str>, activity| WorkerStatus {
            label: "builder".to_owned(),
            charter: "builds".to_owned(),
            status,
            session_id: "s".to_owned(),
            slot: SessionSlot::worker("Busytools", "forge", "builder"),
            spawned_at: SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::lead("Busytools", "forge"),
            diagnostic: diagnostic.map(str::to_owned),
            heal_attempt: None,
            heal_next_at: None,
            activity,
        };

        let live = worker_live_line(&worker(
            WorkerLiveness::Running,
            None,
            Some(SessionLifecycleState::Idle),
        ));
        assert!(live.contains("Busytools/forge/builder [idle]"), "{live}");
        assert!(live.contains("`agents__send_message`"), "{live}");
        assert!(!live.contains("Running"), "the Rust variant name is not brief text: {live}");

        let spawning = worker_live_line(&worker(
            WorkerLiveness::Spawning,
            None,
            Some(SessionLifecycleState::Spawning),
        ));
        assert!(spawning.contains("Busytools/forge/builder [spawning]"), "{spawning}");
        assert!(spawning.contains("`agents__send_message`"), "{spawning}");

        let failed =
            worker_live_line(&worker(WorkerLiveness::Failed, Some("No conversation found"), None));
        assert!(failed.contains("No conversation found"), "{failed}");
        assert!(failed.contains("the lead spawns it again"), "{failed}");
        assert!(failed.contains("`agents__spawn`"), "{failed}");
        assert!(
            failed.contains("`resume_session: true`"),
            "a same-label spawn without it starts fresh and loses the transcript: {failed}",
        );
        assert!(failed.contains("reusing the charter"), "{failed}");

        // A live spawn whose activity has died takes the spawn door, not the
        // message door: the registry's status is the spawn outcome and does
        // not move after the worker connects.
        let died_after_connect = worker_live_line(&worker(
            WorkerLiveness::Running,
            Some("No conversation found"),
            Some(SessionLifecycleState::Failed),
        ));
        assert!(died_after_connect.contains("the lead spawns it again"), "{died_after_connect}");
        assert!(!died_after_connect.contains("`agents__send_message`"), "{died_after_connect}");

        let restarting = worker_live_line(&worker(WorkerLiveness::Restarting, None, None));
        assert!(restarting.contains("heal"), "{restarting}");
        assert!(!restarting.contains("`agents__send_message`"), "{restarting}");

        let healed = worker_live_line(&worker(
            WorkerLiveness::Running,
            None,
            Some(SessionLifecycleState::Restarting),
        ));
        assert!(healed.contains("heal"), "{healed}");
        assert!(!healed.contains("`agents__send_message`"), "{healed}");
    }

    /// **A failed load is not an empty project.** A cron or board read that
    /// did not happen says so instead of "none scheduled" or "none open".
    #[test]
    fn a_failed_load_is_stated_as_not_read() {
        let seat = SessionSlot::worker("Busytools", "forge", "handoff-cut");
        let live =
            LiveState { crons_unreadable: true, board_unreadable: true, ..LiveState::default() };
        let sections = live_state_sections(Some(&live), &[], &seat);
        let text =
            sections.iter().map(|section| section.lines.join("\n")).collect::<Vec<_>>().join("\n");
        assert!(text.contains("not read"), "the failed load is stated: {text}");
        assert!(
            !text.contains("none scheduled") && !text.contains("none open"),
            "a failed load is not 'nothing there': {text}",
        );
    }

    /// **The production read carries the failed-load flag.** A boot whose
    /// board read failed leaves the in-memory set empty while rows are on
    /// disk; the section must say "not read" rather than "none open".
    #[test]
    fn a_failed_board_load_reaches_the_live_state_as_not_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _rx) =
            crate::Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
        workspace.seed_test_project("forge", "/tmp/handoff-failed-load");
        workspace.tasks_load_failed.store(true, std::sync::atomic::Ordering::Relaxed);
        let slot = SessionSlot::worker("TestOrg", "forge", "handoff-cut");
        let live = workspace.project_live_state(&slot).expect("the seeded project resolves");
        assert!(live.board_unreadable, "the failed board load is carried into the live state");
        let sections = live_state_sections(Some(&live), &[], &slot);
        let rows = sections
            .iter()
            .find(|section| section.label == "open board rows")
            .expect("the board rows are a section");
        assert!(
            rows.lines.iter().any(|line| line.contains("not read")),
            "the failed board read is stated: {:?}",
            rows.lines,
        );
        assert!(
            !rows.lines.iter().any(|line| line.contains("none open")),
            "a failed read is not 'nothing open': {:?}",
            rows.lines,
        );

        // The seat's own board section reads the same flag: it must not claim
        // "no rows owned" when the board it would read was never loaded.
        let truth = assemble(&seat(), &[], &HandoffGitState::default(), &[], true, &[], Vec::new());
        let own = truth
            .sections
            .iter()
            .find(|section| section.label == "board")
            .expect("the seat's board is a section");
        assert!(
            own.lines.iter().any(|line| line.contains("not read")),
            "the seat's own board states the failed read: {:?}",
            own.lines,
        );
        assert!(
            !own.lines.iter().any(|line| line.contains("no rows owned")),
            "a failed read is not 'no rows owned': {:?}",
            own.lines,
        );
    }

    /// **An unread registry is not an idle project.** When the workspace
    /// cannot reach the workers or the crons, the section names the tools
    /// that answer rather than claiming nothing is running. The board it was
    /// handed is still rendered, because the caller read it.
    #[test]
    fn a_live_state_that_could_not_be_read_names_the_tools_instead_of_claiming_idle() {
        let seat = SessionSlot::worker("Busytools", "forge", "handoff-cut");
        let sections = live_state_sections(None, &[], &seat);
        let text = sections
            .iter()
            .map(|section| format!("{}: {}", section.label, section.lines.join("\n")))
            .collect::<Vec<_>>()
            .join("\n");
        for tool in ["`agents__list`", "`cron__list`"] {
            assert!(text.contains(tool), "the section names {tool}: {text}");
        }
        assert!(text.contains("not read"), "the section says the read did not happen: {text}");
        assert!(
            !text.contains("none live") && !text.contains("none scheduled"),
            "an unread registry is not 'nothing running': {text}",
        );
        assert!(
            text.contains("open board rows: none open"),
            "the board the caller read is still rendered: {text}",
        );
    }

    /// The cycle counts one request per assistant row that has a usage
    /// block, one turn per real user prompt, and every prompt token the
    /// model read - cache reads included.
    #[test]
    fn the_cycle_counts_requests_turns_and_the_prompt_tokens_the_model_read() {
        let messages = vec![
            user("go"),
            assistant(vec![text("working")], Some(usage(100, 1_000))),
            result("g1", "ok", false),
            user("and now this"),
            assistant(vec![text("done")], Some(usage(200, 2_000))),
        ];
        let cycle = cycle(&messages, user_prompt_count(&messages));
        assert_eq!(cycle.requests, 2, "one request per usage-bearing assistant row");
        assert_eq!(cycle.turns, 2, "one turn per real user prompt");
        assert_eq!(cycle.prompt_tokens, 3_300, "input and cache reads both count");
    }

    /// A reply with no heading at all is still the successor's brief: the
    /// note's shape is its author's, and the row draws it as one `note` row.
    #[test]
    fn a_note_with_no_headings_is_one_note_section() {
        let raw = "the work is half done.\nthe next step is the client row.";
        assert!(parses_as_note(raw), "prose with no heading is the note");
        let sections = parse_judgment(raw);
        assert_eq!(sections.len(), 1, "one section, not zero");
        assert_eq!(sections[0].label, "note");
        assert_eq!(sections[0].lines.len(), 2, "and its lines survive");
    }

    /// **The model's own headings split the note.** Nothing is prescribed
    /// about its shape, so whatever headings its author chose open sections,
    /// in the order written.
    #[test]
    fn the_models_own_headings_split_the_note() {
        let raw = "## Where things stand\nthe cut is half in.\n\
                   ## What failed\nthe first spawn.\n## Next\nfix the parser.";
        let sections = parse_judgment(raw);
        let labels: Vec<&str> = sections.iter().map(|section| section.label.as_str()).collect();
        assert_eq!(
            labels,
            ["Where things stand", "What failed", "Next"],
            "the note's own headings, in order",
        );
        assert_eq!(
            sections[1].lines,
            vec!["the first spawn.".to_owned()],
            "and each heading keeps the body under it",
        );
    }

    /// **Every spelling of a heading line the model might write parses.**
    /// A note written under `## Next` used to arrive as the missing-note line,
    /// so the bare, hashed and emphasised forms all have to land - alone on
    /// the line, and with its colon and body.
    #[test]
    fn every_heading_spelling_parses() {
        for (label, body) in [
            ("Where things stand", "the cut is half in."),
            ("What failed", "the first spawn, on a cold cache."),
            ("Next", "fix the parser."),
        ] {
            for line in [
                format!("{label}: {body}"),
                format!("## {label}: {body}"),
                format!("**{label}:** {body}"),
                format!("- **{label}:** {body}"),
            ] {
                let sections = parse_judgment(&line);
                assert_eq!(sections.len(), 1, "one section for {line}");
                assert_eq!(sections[0].label, label, "the heading for {line}");
                assert_eq!(sections[0].lines, vec![body.to_owned()], "its body for {line}");
            }
            // A marked label closing on its emphasis takes the rest of the
            // same line as its body, colon or not.
            for line in [
                format!("**{label}** {body}"),
                format!("- **{label}** {body}"),
                format!("1. **{label}** {body}"),
            ] {
                let sections = parse_judgment(&line);
                assert_eq!(sections.len(), 1, "one section for {line}");
                assert_eq!(sections[0].label, label, "the heading for {line}");
                assert_eq!(sections[0].lines, vec![body.to_owned()], "its body for {line}");
            }
            // A heading alone on its line takes the body from the lines
            // below.
            for line in [
                format!("## {label}"),
                format!("**{label}**"),
                format!("## {label}."),
                format!("1. **{label}**"),
                format!("## 1. {label}"),
            ] {
                let sections = parse_judgment(&format!("{line}\n{body}"));
                assert_eq!(sections.len(), 1, "one section for {line}");
                assert_eq!(sections[0].label, label, "the heading for {line}");
                assert_eq!(
                    sections[0].lines,
                    vec![body.to_owned()],
                    "the body from the line below for {line}",
                );
            }
        }
    }

    /// **Whichever delimiter opens first ends the label.** A colon before the
    /// closing emphasis keeps the label whole, and a colon that follows the
    /// emphasis is the body's, not the label's.
    #[test]
    fn the_first_delimiter_ends_the_label() {
        let sections = parse_judgment("## Where things stand: the **cut** is in");
        assert_eq!(sections.len(), 1, "one section: {sections:?}");
        assert_eq!(sections[0].label, "Where things stand");
        assert_eq!(sections[0].lines, vec!["the **cut** is in".to_owned()]);

        let sections = parse_judgment("**Next**: run the gate");
        assert_eq!(sections.len(), 1, "one section: {sections:?}");
        assert_eq!(sections[0].label, "Next");
        assert_eq!(sections[0].lines, vec!["run the gate".to_owned()]);

        // A body that opens with its own bold keeps it: only the label's
        // closing pair comes off, and only when the body begins with it.
        let sections = parse_judgment("Next: **run** the gate.");
        assert_eq!(sections.len(), 1, "one section: {sections:?}");
        assert_eq!(sections[0].label, "Next");
        assert_eq!(sections[0].lines, vec!["**run** the gate.".to_owned()]);

        // Only the delimiter's own colon comes off, so a body that opens
        // with one (`::1`) is not trimmed into a number.
        let sections = parse_judgment("Next: ::1 is the address");
        assert_eq!(sections.len(), 1, "one section: {sections:?}");
        assert_eq!(sections[0].label, "Next");
        assert_eq!(sections[0].lines, vec!["::1 is the address".to_owned()]);
    }

    /// **The label's own emphasis comes off; the body's stays.** Stripping a
    /// leading asterisk run rather than the matched pair left a note reading
    /// `nothing*` where its author wrote `*nothing*`.
    #[test]
    fn a_heading_strips_its_own_emphasis_and_leaves_the_body_s() {
        let sections = parse_judgment("**Now:** *nothing* has changed.");
        assert_eq!(sections.len(), 1, "one section");
        assert_eq!(sections[0].label, "Now");
        assert_eq!(sections[0].lines, vec!["*nothing* has changed.".to_owned()]);
    }

    /// **A note written in markdown is the judgment half.** The regression
    /// this fixes: a correctly written markdown note read as no note at all,
    /// and the successor was told the note had not arrived.
    #[test]
    fn a_markdown_note_arrives_as_the_judgment_half() {
        let note = "\
## Where things stand
The cut is half in and the parser is next.
## What failed
worktree handoff-index-first at abc1234, no PR yet.
## Next
fix the parser, then the client row.";
        assert!(parses_as_note(note), "the note is recognised");
        let sections = parse_judgment(note);
        assert_eq!(
            sections.iter().map(|section| section.label.as_str()).collect::<Vec<_>>(),
            ["Where things stand", "What failed", "Next"],
            "the model's headings, in order",
        );
        assert_eq!(
            sections[0].lines,
            vec!["The cut is half in and the parser is next.".to_owned()],
            "the body under the heading",
        );
    }

    /// **Any reply with content is a note.** forge asks for no particular
    /// shape, so a heading-less paragraph is the brief as much as a headed
    /// one; only an empty reply is missing.
    #[test]
    fn any_reply_with_content_is_a_note() {
        let prose = "I tried the first spawn and it failed. The row is still there.";
        assert!(parses_as_note(prose), "prose with no heading is the note");
        let sections = parse_judgment(prose);
        assert_eq!(sections.len(), 1, "one section: {sections:?}");
        assert_eq!(sections[0].label, "note");
        assert_eq!(sections[0].lines, vec![prose.to_owned()], "the whole paragraph survives");
        assert!(!parses_as_note("   \n  "), "an empty reply is not the note");
    }

    /// **A short title-shaped label before a colon opens a section; a
    /// sentence carrying a colon mid-line stays body.** The parser follows the
    /// line's shape, not a list of known labels.
    #[test]
    fn a_title_shaped_label_opens_a_section_and_a_sentence_does_not() {
        let sections = parse_judgment("The export format is still open: row 1d14d131");
        assert_eq!(sections.len(), 1, "one section: {sections:?}");
        assert_eq!(sections[0].label, "The export format is still open");
        assert_eq!(sections[0].lines, vec!["row 1d14d131".to_owned()]);

        let prose = parse_judgment("the parser fails: it drops the body.");
        assert_eq!(prose.len(), 1, "one section: {prose:?}");
        assert_eq!(prose[0].label, "note", "a lower-case sentence stays prose");
        assert_eq!(prose[0].lines, vec!["the parser fails: it drops the body.".to_owned()]);
    }

    /// **The cap states its cut.** A note past the ceiling loses its tail,
    /// and the row says so rather than presenting what is left as the whole
    /// of what the old session wrote.
    #[test]
    fn a_note_past_the_cap_states_the_cut() {
        let note = format!("Now: {}\nNext: {}", "x".repeat(JUDGMENT_CAP - 200), "y".repeat(400));
        let sections = parse_judgment(&note);
        assert_eq!(sections.len(), 1, "one section survives the cut: {sections:?}");
        assert_eq!(sections[0].label, "Now", "and it is the note's own front: {sections:?}");
        assert!(
            sections[0].lines.first().is_some_and(|line| line.starts_with("xxx")),
            "the cap keeps the front of the note, not its tail: {sections:?}",
        );
        assert!(
            sections[0]
                .lines
                .last()
                .is_some_and(|line| line.contains("in the transcript named above")),
            "the cut is stated as the kept section's last line: {sections:?}",
        );

        // A note with nothing that fits states the cut under the same `note`
        // label every heading-less reply takes.
        let huge = parse_judgment(&"x".repeat(JUDGMENT_CAP + 10));
        assert_eq!(huge.len(), 1, "the cut is stated: {huge:?}");
        assert_eq!(huge[0].label, "note", "the fallback is the note's own label");
        assert!(
            huge[0].lines[0].contains("longer than the brief allows"),
            "and says what happened: {huge:?}",
        );
    }

    /// The successor reads the facts before the judgment, under the two
    /// part headings.
    #[test]
    fn the_brief_puts_the_ground_truth_before_the_judgment() {
        let brief = HandoffBrief {
            ground_truth: vec![HandoffSection {
                label: "seat".to_owned(),
                lines: vec!["Busytools/forge/lead".to_owned()],
            }],
            judgment: vec![HandoffSection {
                label: "Next".to_owned(),
                lines: vec!["the client row".to_owned()],
            }],
        };
        let text = brief_text("9cfe315c -> 4b21e0a7", &brief);
        let authority = text
            .find("PART 1 is forge's own ground truth and is authoritative for facts")
            .expect("the precedence is stated");
        let ground = text.find("PART 1: GROUND TRUTH").expect("part 1");
        let judgment = text.find("PART 2: JUDGMENT").expect("part 2");
        assert!(
            authority < ground,
            "the successor is told which half to trust before it reads either: {text}",
        );
        assert!(ground < judgment, "ground truth first: {text}");
        assert!(text.contains("seat: Busytools/forge/lead"), "the facts are rendered");
        assert!(text.contains("Next: the client row"), "and so is the judgment");
        assert!(
            text.contains("PART 2: JUDGMENT (written by the session that is handing over)"),
            "a note the session wrote names it as the author: {text}",
        );

        // **A source row is forge's sentence in the session's half**, so the
        // header names the exception rather than letting it read as the
        // predecessor's words.
        let sourced = HandoffBrief {
            ground_truth: Vec::new(),
            judgment: vec![
                HandoffSection {
                    label: "source".to_owned(),
                    lines: vec![
                        "the exit call carried no note; this is the session's closing \
                                 text"
                            .to_owned(),
                    ],
                },
                HandoffSection {
                    label: "note".to_owned(),
                    lines: vec!["the cut is half in".to_owned()],
                },
            ],
        };
        let text = brief_text("9cfe315c -> 4b21e0a7", &sourced);
        assert!(
            text.contains("the source row is forge's; the rest is the session's own words"),
            "the header names the exception: {text}",
        );
        assert!(
            text.contains("apart from the source row forge added"),
            "and so does the precedence line: {text}",
        );
    }

    /// **The brief forges the successor's procedure row.** The successor's
    /// transcript opens with it and the client draws it as the handoff
    /// procedure; the CLI never echoes a stdin prompt, so this frame is the
    /// page's only carrier of it.
    #[test]
    fn the_brief_forges_the_successors_procedure_row() {
        use crate::protocol::PromptSource;

        let (workspace, mut rx) = crate::Workspace::testing_stub();
        workspace.enable_test_dispatch_intercept();
        let slot = SessionSlot::lead("Busytools", "forge");

        workspace
            .dispatch_handoff_brief(&slot, "HANDOFF - a -> b".to_owned(), "brief-1".to_owned())
            .expect("the brief is routed");

        let routed = workspace.drain_test_dispatch_buffer();
        assert!(
            routed.iter().any(|command| matches!(
                command,
                Command::PromptUnder { text, source: PromptSource::Forge, .. }
                    if text.starts_with("HANDOFF - ")
            )),
            "the successor runs it as forge's first turn: {routed:?}",
        );
        let mut drawn = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            if let SessionUpdate::ChatAppended { msg, source, .. } = &*frame.update {
                drawn.push((msg.clone(), *source));
            }
        }
        let [(msg, source)] = drawn.as_slice() else {
            panic!("the brief draws one row: {drawn:?}");
        };
        assert_eq!(*source, Some(PromptSource::Forge), "the machinery's own words");
        let forge_primitives::Message::User { message, uuid, .. } = msg else {
            panic!("the row is the user turn it draws: {msg:?}");
        };
        assert_eq!(uuid.as_deref(), Some("brief-1"), "under the id the brief was sent with");
        assert!(
            matches!(
                &message.content[0],
                forge_primitives::ContentBlock::Text { text, .. } if text.starts_with("HANDOFF - ")
            ),
            "carrying the brief the successor arrived by: {message:?}",
        );
    }

    /// **A handoff owns the seat from its begin until its successor lands.**
    /// The domain's own flag is cleared at the swap, so the gate is what
    /// carries the build and spawn window - a page attaching there must not
    /// read a live composer over a seat with no session.
    #[test]
    fn a_handoff_is_in_flight_from_its_begin_until_the_swap_closes() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        let slot = SessionSlot::lead("TestOrg", "forge");
        workspace.register_domain_session(slot.clone(), None);

        assert!(!workspace.handoff_in_flight(&slot), "an idle seat takes input");

        workspace.domain_session_for(&slot).expect("the domain").lock().handoff.awaiting = true;
        assert!(workspace.handoff_in_flight(&slot), "the judgment turn owns it");
        workspace.domain_session_for(&slot).expect("the domain").lock().handoff.awaiting = false;

        workspace.begin_swap(&slot);
        assert!(workspace.handoff_in_flight(&slot), "the swap's build and spawn own it");
        workspace.end_swap(&slot);
        assert!(!workspace.handoff_in_flight(&slot), "the successor hands the seat back");
    }

    /// Every machinery delivery goes through one gate, so a cron, a peer
    /// message, a Gotify push and a Slack message all wait for the successor
    /// rather than starting a turn on the session that is leaving.
    #[test]
    fn a_machinery_prompt_waits_for_the_successor() {
        use crate::protocol::PromptSource;

        let (workspace, _rx) = crate::Workspace::testing_stub();
        let slot = SessionSlot::lead("Busytools", "forge");
        workspace.begin_swap(&slot);

        workspace
            .dispatch_workspace_prompt_under(
                &slot,
                "the cron fired".to_owned(),
                PromptSource::Cron,
                "cron-1".to_owned(),
            )
            .expect("a held prompt is an accepted prompt");

        let held = workspace.end_swap(&slot);
        assert_eq!(held.len(), 1, "the delivery is held, not run: {held:?}");
        assert_eq!(held[0].text, "the cron fired");
        assert_eq!(held[0].source, PromptSource::Cron, "and it keeps who sent it");
        assert!(!workspace.swap_in_progress(&slot), "the gate closes with the take");
    }

    fn swap_request(slot: &SessionSlot, token: Option<u64>) -> SwapRequest {
        SwapRequest {
            slot: slot.clone(),
            from: "old-session-id".to_owned(),
            to: "new-session-id".to_owned(),
            token,
            reason: forge_primitives::HandoffReason::Manual,
            fill: None,
            at_percent: 85,
            role: Role::Lead,
            judgment: Vec::new(),
            cwd: "/tmp/handoff-build".to_owned(),
            launch_settings: crate::SessionLaunchSettings::default(),
        }
    }

    /// **A successor replaces the seat's tabs before it starts**: the old
    /// occupant's tabs belong to it, and the new occupant's first call must
    /// not inherit them.
    #[tokio::test]
    async fn a_successor_replaces_the_seats_tabs_before_it_starts() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        workspace.enable_test_dispatch_intercept();
        let (calls, mut heard) = tokio::sync::mpsc::unbounded_channel();
        workspace
            .install_browser_host(std::sync::Arc::new(crate::browser::testing::StubHost { calls }));
        let slot = SessionSlot::lead("Busytools", "forge");
        let token = workspace.begin_swap(&slot);

        Arc::clone(&workspace).run_handoff(swap_request(&slot, Some(token))).await;

        let (what, args) = tokio::time::timeout(std::time::Duration::from_secs(2), heard.recv())
            .await
            .expect("the fleet hears the replacement")
            .expect("a replacement");
        assert_eq!(what, "replace_seat", "the seat is replaced: {args}");
        assert_eq!(args, serde_json::json!(slot));
        assert!(
            workspace
                .drain_test_dispatch_buffer()
                .iter()
                .any(|command| matches!(command, Command::NewSession { .. })),
            "and the successor is dispatched after it",
        );
    }

    /// A new swap on the seat invalidates the token that opened the last one,
    /// and a closed gate owns nothing.
    #[test]
    fn a_new_swap_invalidates_the_previous_token() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        let slot = SessionSlot::lead("Busytools", "forge");
        let first = workspace.begin_swap(&slot);
        assert!(workspace.swap_is_current(&slot, first), "the opener owns the gate");

        let second = workspace.begin_swap(&slot);
        assert!(!workspace.swap_is_current(&slot, first), "the replacement owns the seat now");
        assert!(workspace.swap_is_current(&slot, second));

        workspace.end_swap(&slot);
        assert!(!workspace.swap_is_current(&slot, second), "a closed gate owns nothing");
    }

    /// **A build that loses the seat mid-read writes nothing.** The token is
    /// checked again once the transcript and git read are in hand, because a
    /// replacement in that stretch would otherwise draw a row and spawn a
    /// successor for a seat it no longer runs.
    #[tokio::test]
    async fn a_build_that_loses_the_seat_writes_nothing() {
        use std::task::{Context, Poll, Waker};

        let (workspace, mut rx) = crate::Workspace::testing_stub();
        workspace.enable_test_dispatch_intercept();
        let (calls, mut heard) = tokio::sync::mpsc::unbounded_channel();
        workspace
            .install_browser_host(std::sync::Arc::new(crate::browser::testing::StubHost { calls }));
        let slot = SessionSlot::lead("Busytools", "forge");
        let token = workspace.begin_swap(&slot);
        let mut build =
            Box::pin(Arc::clone(&workspace).run_handoff(swap_request(&slot, Some(token))));

        // Drive the build to its first await: the transcript read.
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(
            matches!(build.as_mut().poll(&mut cx), Poll::Pending),
            "precondition: the build suspended on its read",
        );
        // A second swap takes the seat while the first is still reading.
        workspace.begin_swap(&slot);
        build.await;

        assert!(
            !workspace
                .drain_test_dispatch_buffer()
                .iter()
                .any(|command| matches!(command, Command::NewSession { .. })),
            "no successor is spawned for a seat the build no longer owns",
        );
        assert!(
            workspace.pending_brief_for(&slot).is_none(),
            "and no brief is left waiting for a successor that was never started",
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), heard.recv())
                .await
                .is_err(),
            "a lost seat's tabs are not replaced",
        );
        let mut turns = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(&*frame.update, SessionUpdate::Handoff { .. }),
                "no handoff row is drawn for it: {:?}",
                frame.update,
            );
            if let SessionUpdate::MachineTurn { machine, .. } =
                std::sync::Arc::unwrap_or_clone(frame.update)
            {
                turns.push(machine);
            }
        }
        // **The build's own clear.** The begin announced the machine turn and
        // the lost seat spawns no successor whose record read would end it.
        assert_eq!(turns, vec![None], "the lost build hands the machine turn back");
    }

    /// The machine-turn frames a run emitted, in order.
    fn machine_turns(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::update_fanout::SeatUpdate>,
    ) -> Vec<Option<forge_primitives::runtime::MachineTurn>> {
        let mut out = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            if let SessionUpdate::MachineTurn { machine, .. } =
                std::sync::Arc::unwrap_or_clone(frame.update)
            {
                out.push(machine);
            }
        }
        out
    }

    /// **Every build that stops without a successor hands the machine turn
    /// back.** The begin announced it and no successor's record read follows,
    /// so a seat left holding the blocker would be one nobody can type into.
    #[tokio::test]
    async fn a_build_that_never_starts_hands_the_machine_turn_back() {
        let slot = SessionSlot::lead("TestOrg", "forge");

        // No token: the gate was never this build's.
        let (workspace, mut rx) = crate::Workspace::testing_stub();
        Arc::clone(&workspace).run_handoff(swap_request(&slot, None)).await;
        assert_eq!(machine_turns(&mut rx), vec![None], "no token, no machine turn");

        // The seat taken again before the build looks at it.
        let (workspace, mut rx) = crate::Workspace::testing_stub();
        let token = workspace.begin_swap(&slot);
        workspace.begin_swap(&slot);
        Arc::clone(&workspace).run_handoff(swap_request(&slot, Some(token))).await;
        assert_eq!(machine_turns(&mut rx), vec![None], "a seat lost before the build");
    }

    /// **A build whose successor cannot start hands the machine turn back.**
    /// No dispatch intercept means no route for `NewSession`, which is the
    /// failure the begin's own frame would otherwise outlive.
    #[tokio::test]
    async fn a_build_whose_successor_cannot_start_hands_the_machine_turn_back() {
        let (workspace, mut rx) = crate::Workspace::testing_stub();
        let slot = SessionSlot::lead("TestOrg", "forge");
        let token = workspace.begin_swap(&slot);

        Arc::clone(&workspace).run_handoff(swap_request(&slot, Some(token))).await;

        assert_eq!(machine_turns(&mut rx), vec![None], "the successor never started");
    }

    /// The successor's own first user row is the brief forge gave it, not a
    /// turn of its own - and its judgment half can carry a "do not" rule
    /// that would otherwise read as a correction.
    #[test]
    fn the_successor_counts_skip_the_brief_row() {
        let messages = vec![
            user("HANDOFF - 9cfe315c -> 4b21e0a7\n\nPART 2: JUDGMENT\ndo not delete the row"),
            user("carry on"),
            user("actually, keep the row"),
        ];
        let counts = successor_counts(&messages, &[]);
        assert_eq!(counts.turns, 2, "two turns, not the brief");
        assert_eq!(counts.corrections, 1, "and the correction is the later prompt: {counts:?}");
    }

    /// A transcript read that answered nothing writes no counts: zeros would
    /// read as a successor that re-read nothing, the best possible brief.
    #[test]
    fn an_empty_read_measures_nothing() {
        assert!(
            successor_measurement(&[], &[]).is_none(),
            "an empty read is a failure, not a perfect successor",
        );
        assert!(
            successor_measurement(&[user("carry on")], &[]).is_some(),
            "a read with a turn in it measures",
        );
        assert!(
            successor_measurement(
                &[
                    user("HANDOFF - old -> new\n\nPART 1: GROUND TRUTH"),
                    assistant(Vec::new(), None),
                ],
                &[],
            )
            .is_none(),
            "a read holding only the brief and the assistant's rows measures nothing",
        );
    }

    /// A predecessor transcript that is not there is stated, not read as a
    /// session with nothing in it.
    #[tokio::test]
    async fn an_absent_transcript_is_stated_in_the_ground_truth() {
        let dir = tempfile::tempdir().expect("tempdir");
        let transcript_path = dir.path().join("not-there.jsonl");
        let seat = HandoffSeat {
            slot: &SessionSlot::worker("Busytools", "forge", "handoff-cut"),
            from: "missing-session",
            cwd: dir.path(),
            transcript_path: &transcript_path,
            role: Role::Worker { charter_opening: None },
        };
        let ground = ground_truth(dir.path(), &seat, &[], false, Vec::new()).await;
        assert_eq!(ground.sections[0].label, "note", "the failure leads the brief");
        assert!(
            ground.sections[0].lines[0].contains("could not be read"),
            "and says what it is: {:?}",
            ground.sections[0].lines,
        );
    }

    /// A re-read is a file the PREDECESSOR had read: the same file the
    /// successor opened for its own reasons is not evidence the brief lost
    /// anything.
    #[test]
    fn a_reread_is_a_file_the_predecessor_had_read() {
        let messages = vec![
            call("r1", "Read", serde_json::json!({ "file_path": "src/a.rs" })),
            call("r2", "Read", serde_json::json!({ "file_path": "src/b.rs" })),
        ];
        let counts = successor_counts(&messages, &["src/a.rs".to_owned()]);
        assert_eq!(counts.reread_files, 1, "only the file both sessions read: {counts:?}");
    }

    /// Questions and corrections are what say the successor could not pick
    /// the work up from the brief alone.
    #[test]
    fn questions_and_corrections_are_counted() {
        let messages = vec![
            user("HANDOFF - brief"),
            user("go on"),
            call("q1", "AskUserQuestion", serde_json::json!({ "questions": [] })),
            user("as i said, the server row first"),
        ];
        let counts = successor_counts(&messages, &[]);
        assert_eq!(counts.questions, 1, "the ask is counted");
        assert_eq!(counts.corrections, 1, "and the repeat is a correction: {counts:?}");
    }

    /// The threshold is compared on the pair, before the share is rounded:
    /// an 84.6% reading rounds to 85 and must still not fire at 85.
    #[test]
    fn the_threshold_is_compared_before_rounding() {
        let just_under = FillReading { percent: 85, total_tokens: 846_000, max_tokens: 1_000_000 };
        assert!(!just_under.fires(85), "84.6% is under the line");
        let at = FillReading { percent: 85, total_tokens: 850_000, max_tokens: 1_000_000 };
        assert!(at.fires(85), "exactly 85% is at it");
        let share_only = FillReading { percent: 85, total_tokens: 0, max_tokens: 0 };
        assert!(share_only.fires(85), "a share-only reading falls back to its share");
    }

    /// **The turn runs memory first and ends on the exit call.** The prompt
    /// states the order and names the skill before the note's contract.
    #[test]
    fn the_judgment_prompt_runs_memory_then_the_exit() {
        let prompt = judgment_prompt();
        assert!(
            prompt.contains(
                "memory first, then hand over what is running, then call `agents__handoff`"
            ),
            "the order is stated: memory, hand over, exit",
        );
        assert!(
            prompt.find("Invoke the handoff skill").expect("the skill is named")
                < prompt.find("Write the continuation").expect("the contract follows"),
            "the skill runs before the note's contract",
        );
        assert!(
            prompt.contains("This note is Step 2's handoff document")
                && prompt.contains("pass the same text to `agents__handoff` as `brief`"),
            "the contract names the skill's document as the one note, not a separate file",
        );
    }

    /// **The contract asks for the continuation, not a template.** It has to
    /// name every fact the next session needs and leave the shape to its
    /// author; a heading list here would put forge's five back by the door
    /// the cut closed.
    #[test]
    fn the_contract_asks_for_the_continuation_in_the_models_own_shape() {
        let prompt = judgment_prompt();
        for clause in [
            "in whatever shape reads best",
            "there is no set of headings to fill in",
            "where things stand",
            "what is done and verified",
            "what is in flight",
            "the row, PR, branch or session",
            "what you tried that failed",
            "the exact next action",
            "It must also carry the live state this session started",
            "every subagent by task and transcript",
            "every running background command or monitor by command and output path",
            "every worktree this session created by path and branch",
            "each with the door that continues or restarts it",
            "PART 1 carries the project's own state",
            "the other live workers, the live crons and the open board rows, capped",
            "so point at it rather than repeating it",
            "Point at what you recorded instead of retelling it",
            "the memory files by name",
            "Never write a key, token, password or personal data",
        ] {
            assert!(prompt.contains(clause), "the contract drops '{clause}'");
        }
        for heading in ["Now", "Where it stood", "Pointers", "Next", "Done means"] {
            assert!(!prompt.contains(heading), "the contract prescribes '{heading}' again");
        }
    }

    /// **The shipped skill is Ved's handoff skill, verbatim, plus the forge
    /// additions.** His own sentences are never rewritten: the memory step, the
    /// handoff document and the index line are his text. The forge additions are
    /// two: the closing section, and the seat split that sends a worker to its
    /// own file - an override section rather than an edit to his sentences.
    #[test]
    fn the_shipped_skill_keeps_the_whole_handoff_procedure() {
        // Pinned on the words, not the wrap: the file is prose.
        let flat = SKILL.split_whitespace().collect::<Vec<_>>().join(" ");
        for (clause, why) in [
            ("## Step 1 - Memory first (REQUIRED, before any handoff text)", "his memory step"),
            ("## Where the handoff goes: lead or worker", "the seat decides the destination"),
            ("workers/<label>.md` in the same memory directory", "a worker writes its own file"),
            ("A worker writes no index line", "a worker writes no index line"),
            ("update it in place and delete superseded narration", "in-place updates"),
            (
                "Cross-project patterns or workarounds -> TIL files (`til/`), no need to ask.",
                "TILs",
            ),
            ("Update the memory index (`MEMORY.md`) in the SAME edit", "index in the same edit"),
            ("A learning that exists only in the handoff is not recorded", "memory over handoff"),
            ("The file is `handoff.md` in that directory", "the document he writes"),
            (
                "Write the continuation the next session needs, in your own shape",
                "the shape is its author's",
            ),
            ("There is no set of parts or headings to fill in", "no prescribed parts"),
            ("what is done and verified", "the verification clause"),
            ("the board row, PR, branch or session", "in-flight names its id"),
            ("what you tried that failed, and what stopped it", "dead ends are named"),
            (
                "the exact next action, and the file, command or row it starts at",
                "the next action starts somewhere",
            ),
            ("Redact sensitive information (API keys, passwords, PII).", "redaction"),
            ("SHIPPED / IN FLIGHT / BLOCKED", "the index token"),
            ("## Forge: hand over and exit", "the forge addition"),
            ("Capture the live state", "the live state is captured"),
            (
                "list what this session started and put each in the note with its id",
                "the note carries what the session started",
            ),
            ("every other live worker, from `agents__list`, by label and slot", "workers"),
            ("a live worker takes `agents__send_message`", "a worker's resume"),
            (
                "a failed one is the lead's to spawn again with `agents__spawn` and \
                 `resume_session: true`, reusing the charter `agents__list` reports",
                "a failed worker's resume",
            ),
            (
                "PART 1 carries the live workers, so point at it rather than repeating them",
                "the workers are PART 1's",
            ),
            ("a restarting one is already being healed", "a restarting worker's heal"),
            (
                "every subagent this session dispatched, by its task and where its transcript lives",
                "subagents",
            ),
            ("a subagent cannot be resumed", "a subagent's resume"),
            (
                "every running background command or monitor, by the command and where its \
                 output goes",
                "background commands",
            ),
            ("every live cron, from `cron__list`, by id and next fire", "crons"),
            (
                "PART 1 carries the live crons, so point at it rather than repeating them",
                "the crons are PART 1's",
            ),
            (
                "every open board row this session owns or is still running, from `tasks__list`, \
                 by id and owner",
                "board rows",
            ),
            ("a reserved row is the user's pick", "a reserved row's door"),
            ("a waiting one names what it waits on", "a waiting row's kind"),
            ("an unowned pending row takes `tasks__claim`", "a pending row's claim door"),
            (
                "an unowned row past pending is taken with `tasks__update`",
                "an unowned moving row's door",
            ),
            (
                "every worktree this session created, from `git worktree list`, by path and branch",
                "worktrees",
            ),
            (
                "**Durable state hands over; the session's own children stop.**",
                "the split between durable state and the session's children",
            ),
            ("Verify before you wait", "the successor checks liveness"),
            ("any worker PART 1 names", "the liveness check reads PART 1"),
            ("Leave nothing unfinished unrecorded", "unfinished work is named, not dropped"),
            ("pass the same text to `agents__handoff` as `brief`", "the exit call"),
            ("there are no headings to fill in", "forge prescribes no headings"),
            ("Memory first, then hand over what is running, then the note.", "the order"),
        ] {
            let clause = clause.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(flat.contains(&clause), "the shipped skill drops '{clause}' ({why})");
        }
        for heading in ["Where it stood", "Pointers", "Done means"] {
            assert!(!flat.contains(heading), "the shipped skill prescribes '{heading}' again");
        }
    }

    /// **The old wording stopped the work on the way out.** A handoff is a
    /// continuation: the live state is recorded and handed over, never killed
    /// so the successor has to restart it.
    #[test]
    fn the_shipped_skill_hands_the_live_state_over_instead_of_stopping_it() {
        let flat = SKILL.split_whitespace().collect::<Vec<_>>().join(" ");
        for gone in [
            "then stop it",
            "Close out what is running",
            "close out what is running",
            "must not outlive it",
            "Hand over, do not stop",
            "do not kill it on the way out",
        ] {
            assert!(
                !flat.contains(gone),
                "the skill still tells the session to stop the work: '{gone}'",
            );
        }
        assert!(
            flat.contains("**Durable state hands over; the session's own children stop.**"),
            "the skill splits what survives from what the swap stops",
        );
    }

    /// `is_machine_prompt` recognizes forge's own turn by this exact prefix;
    /// a reworded opening would have the judgment prompt read back as the
    /// newest ask, and its own instructions as a user constraint. The matcher
    /// is exercised itself, not only the string it is supposed to match.
    #[test]
    fn the_judgment_prompt_is_a_machine_row() {
        let prompt = judgment_prompt();
        assert!(
            judgment_opening().starts_with(MACHINE_PREFIX),
            "the opening carries the matcher's prefix",
        );
        assert!(
            is_machine_prompt(&user(&prompt)),
            "the matcher recognises the real prompt as forge's own row",
        );
        assert!(
            !prompt.contains("context is nearly full"),
            "the opening is true for /handoff as well as the fill trigger",
        );
    }

    /// The prompt ships to every install and names only forge's own things,
    /// the skill and the tool. It carries no path from one machine's tree.
    #[test]
    fn the_judgment_prompt_names_no_path() {
        let prompt = judgment_prompt();
        assert!(
            prompt.contains("Invoke the handoff skill"),
            "the compiled-in prompt is the real one, not an empty string",
        );
        for (token, why) in [
            ("CLAUDE", "one machine's instruction file"),
            ("MEMORY.md", "one machine's memory index"),
            ("~", "a home-relative path"),
            ("/", "a path at all"),
        ] {
            assert!(!prompt.contains(token), "the judgment prompt names '{token}' ({why})");
        }
    }

    fn skill_named(name: &str) -> &'static ShippedSkill {
        shipped_skills().iter().find(|skill| skill.name == name).expect("a shipped skill")
    }

    /// **Every shipped skill lands whole.** A fresh config dir gets both
    /// skills with every file the asset carries, byte for byte.
    #[test]
    fn every_shipped_skill_installs_all_its_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let names: Vec<&str> = shipped_skills().iter().map(|skill| skill.name).collect();
        assert_eq!(names, ["handoff", "wizard"], "the shipped set is both skills");

        for skill in shipped_skills() {
            assert_eq!(
                install_skill(dir.path(), skill).expect("install"),
                SkillInstall::Created,
                "{} is created",
                skill.name,
            );
            for (name, contents) in skill.files {
                let path = skill_dir(dir.path(), skill.name).join(name);
                assert_eq!(
                    std::fs::read(&path).expect("read"),
                    contents.as_bytes(),
                    "{}/{} is the asset, byte for byte",
                    skill.name,
                    name,
                );
            }
        }
        assert_eq!(
            std::fs::read(skill_path(dir.path(), "handoff")).expect("read"),
            SKILL.as_bytes(),
            "handoff's installed bytes are still its own asset",
        );
    }

    /// **An unchanged copy is not rewritten.** Its mtime stays put, and one
    /// edited file replaces only its own skill.
    #[test]
    fn a_second_install_touches_nothing_and_an_edit_replaces_only_its_skill() {
        let dir = tempfile::tempdir().expect("tempdir");
        for skill in shipped_skills() {
            install_skill(dir.path(), skill).expect("install");
        }
        let handoff = skill_path(dir.path(), "handoff");
        let before = std::fs::metadata(&handoff).expect("stat").modified().expect("mtime");
        for skill in shipped_skills() {
            assert_eq!(
                install_skill(dir.path(), skill).expect("install"),
                SkillInstall::Unchanged,
                "{} is unchanged",
                skill.name,
            );
        }
        let after = std::fs::metadata(&handoff).expect("stat").modified().expect("mtime");
        assert_eq!(before, after, "an identical skill is not rewritten");

        // **One byte is a difference.** A length-only or prefix comparator
        // would keep this copy and hand a fresh install an edited skill.
        let mut bytes = std::fs::read(&handoff).expect("read");
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        std::fs::write(&handoff, &bytes).expect("one byte off");
        assert_eq!(
            install_skill(dir.path(), skill_named("wizard")).expect("install"),
            SkillInstall::Unchanged,
            "the other skill is untouched",
        );
        assert_eq!(
            install_skill(dir.path(), skill_named("handoff")).expect("install"),
            SkillInstall::Replaced,
        );
        assert_eq!(
            std::fs::read(&handoff).expect("read"),
            SKILL.as_bytes(),
            "replaced with the asset"
        );
    }

    /// **Only its own `{file}.tmp` leftovers and names the skill retired are
    /// swept.** `<config_dir>/skills/` is the person's own directory too, and
    /// it sits in a sync-replicated tree, so a note, a helper, a foreign temp
    /// or a subdirectory beside `SKILL.md` survives a boot that rewrites the
    /// skill.
    #[test]
    fn the_sweep_takes_only_its_own_temps_and_retired_names() {
        let dir = tempfile::tempdir().expect("tempdir");
        let retired =
            ShippedSkill { name: "wizard", files: WIZARD_FILES, retired: &["old-stage.sh"] };
        install_skill(dir.path(), &retired).expect("install");
        let root = skill_dir(dir.path(), "wizard");
        std::fs::write(root.join("SKILL.md.tmp"), "half a write").expect("temp");
        std::fs::write(root.join("old-stage.sh"), "#!/bin/sh\n").expect("retired");
        std::fs::write(root.join("note.md"), "mine").expect("user file");
        std::fs::write(root.join("someone-else.tmp"), "theirs").expect("foreign temp");
        std::fs::create_dir(root.join("helpers")).expect("user dir");
        std::fs::write(root.join("helpers").join("old-stage.sh"), "keep").expect("inside a dir");

        assert_eq!(
            install_skill(dir.path(), &retired).expect("install"),
            SkillInstall::Swept,
            "a sweep alone is not a rewrite",
        );
        assert!(!root.join("SKILL.md.tmp").exists(), "its own leftover temp is swept");
        assert!(!root.join("old-stage.sh").exists(), "a retired name is swept");
        assert!(root.join("note.md").exists(), "the person's file survives");
        assert!(root.join("someone-else.tmp").exists(), "a foreign temp is not forge's");
        assert!(root.join("helpers").join("old-stage.sh").exists(), "a subdirectory is theirs");
    }

    /// A name the asset still ships is never swept, even if a retired list
    /// names it: a future asset ending in `.tmp` would delete itself.
    #[test]
    fn a_name_the_asset_still_ships_is_never_swept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let retired =
            ShippedSkill { name: "wizard", files: WIZARD_FILES, retired: &["template.sh"] };
        install_skill(dir.path(), &retired).expect("install");
        assert_eq!(
            install_skill(dir.path(), &retired).expect("install"),
            SkillInstall::Unchanged,
            "a shipped file listed as retired is still not swept",
        );
        assert!(
            skill_dir(dir.path(), "wizard").join("template.sh").exists(),
            "the shipped file is there",
        );
    }

    /// The shipped skills retire nothing today, so an unrecognised file is
    /// not even a change, let alone a removal.
    #[test]
    fn a_shipped_skill_sweeps_nothing_it_did_not_retire() {
        let dir = tempfile::tempdir().expect("tempdir");
        let wizard = skill_named("wizard");
        install_skill(dir.path(), wizard).expect("install");
        let user_file = skill_dir(dir.path(), "wizard").join("old-stage.sh");
        std::fs::write(&user_file, "#!/bin/sh\n").expect("user file");
        assert_eq!(
            install_skill(dir.path(), wizard).expect("install"),
            SkillInstall::Unchanged,
            "an unknown file is not the skill's to sweep",
        );
        assert!(user_file.exists(), "and it is still there");
    }

    /// A file the asset carries that has gone missing is put back, and the
    /// whole skill reports replaced.
    #[test]
    fn a_deleted_file_comes_back_on_the_next_install() {
        let dir = tempfile::tempdir().expect("tempdir");
        let wizard = skill_named("wizard");
        install_skill(dir.path(), wizard).expect("install");
        let template = skill_dir(dir.path(), "wizard").join("template.sh");
        std::fs::remove_file(&template).expect("delete");
        assert_eq!(install_skill(dir.path(), wizard).expect("install"), SkillInstall::Replaced);
        assert_eq!(std::fs::read(&template).expect("read"), WIZARD_TEMPLATE.as_bytes());
    }

    /// **A file the asset still carries is not rewritten when a sibling
    /// changes.** A whole-directory rewrite would move this file's mtime and
    /// hand a sync daemon two writes where one was owed.
    #[test]
    fn a_second_install_rewrites_only_the_file_that_differs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let wizard = skill_named("wizard");
        install_skill(dir.path(), wizard).expect("install");
        let root = skill_dir(dir.path(), "wizard");
        let template = root.join("template.sh");
        let before = std::fs::metadata(&template).expect("stat").modified().expect("mtime");
        let skill_md = root.join("SKILL.md");
        let mut bytes = std::fs::read(&skill_md).expect("read");
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        std::fs::write(&skill_md, bytes).expect("edit");
        assert_eq!(install_skill(dir.path(), wizard).expect("install"), SkillInstall::Replaced);
        let after = std::fs::metadata(&template).expect("stat").modified().expect("mtime");
        assert_eq!(before, after, "the unchanged file is left alone");
        assert_eq!(std::fs::read(&skill_md).expect("read"), WIZARD_SKILL.as_bytes());
    }

    /// A file this process may not read is an error from the read itself,
    /// and the bytes on disk are untouched.
    #[test]
    fn an_unreadable_skill_file_is_an_error_and_leaves_the_bytes_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let skill_md = skill_path(dir.path(), "handoff");
        std::fs::create_dir_all(skill_md.parent().expect("parent")).expect("dir");
        std::fs::write(&skill_md, b"mine").expect("write");
        std::fs::set_permissions(&skill_md, std::fs::Permissions::from_mode(0o000)).expect("mode");
        let result = install_skill(dir.path(), skill_named("handoff"));
        // Restore before asserting, so the tempdir can clean up either way.
        std::fs::set_permissions(&skill_md, std::fs::Permissions::from_mode(0o644)).expect("mode");

        let error = result.expect_err("an unreadable skill file is an error");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "the read's own error, not a later write: {error}",
        );
        assert_eq!(std::fs::read(&skill_md).expect("read"), b"mine", "the bytes are untouched");
    }

    /// **A removal that fails is not an install that failed.** The content is
    /// already current; the leftover is retried next boot and a WARN says so.
    #[test]
    fn a_failed_sweep_does_not_fail_the_install() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let wizard = skill_named("wizard");
        install_skill(dir.path(), wizard).expect("install");
        let root = skill_dir(dir.path(), "wizard");
        let leftover = root.join("SKILL.md.tmp");
        std::fs::write(&leftover, "half a write").expect("temp");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).expect("mode");
        let result = install_skill(dir.path(), wizard);
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).expect("mode");

        assert_eq!(
            result.expect("a failed removal is not an install failure"),
            SkillInstall::Swept,
            "the content was already current; only the sweep was owed",
        );
        assert!(leftover.exists(), "the leftover is left for the next boot");
    }

    /// **No file is renamed until every differing file is staged.** With a
    /// directory sitting where the second temp belongs, the first file must
    /// still hold its edited bytes and leave no temp behind.
    #[test]
    fn a_staged_write_that_fails_leaves_every_file_as_it_was() {
        let dir = tempfile::tempdir().expect("tempdir");
        let wizard = skill_named("wizard");
        install_skill(dir.path(), wizard).expect("install");
        let root = skill_dir(dir.path(), "wizard");
        let skill_md = root.join("SKILL.md");
        let template = root.join("template.sh");
        let edited = b"edited by the person".to_vec();
        std::fs::write(&skill_md, &edited).expect("edit");
        std::fs::write(&template, b"edited too").expect("edit");
        // The second file's temp cannot be written: a directory is there.
        std::fs::create_dir(root.join("template.sh.tmp")).expect("block the second temp");

        assert!(install_skill(dir.path(), wizard).is_err(), "the staged write fails");
        assert_eq!(std::fs::read(&skill_md).expect("read"), edited, "nothing was renamed");
        assert!(!root.join("SKILL.md.tmp").exists(), "the staged temp is cleaned up");
    }

    /// **A symlinked skill directory is refused, not written through and not
    /// swept.** Both would reach a tree outside the config dir.
    #[test]
    fn a_symlinked_skill_directory_is_refused_and_left_alone() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("SKILL.md.tmp"), "half a write").expect("leftover");
        std::fs::create_dir_all(dir.path().join("skills")).expect("skills dir");
        symlink(outside.path(), skill_dir(dir.path(), "wizard")).expect("symlink");

        let error = install_skill(dir.path(), skill_named("wizard")).expect_err("refused");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::InvalidInput,
            "a refusal, not a write: {error}",
        );
        assert!(outside.path().join("SKILL.md.tmp").exists(), "nothing outside is swept");
        assert!(!outside.path().join("SKILL.md").exists(), "nothing outside is written");
    }

    /// The name the prompt invokes is the name the skill declares and the
    /// directory it installs under, so the three cannot drift apart.
    #[test]
    fn the_prompt_invokes_the_skill_by_its_shipped_name() {
        let name = SKILL
            .lines()
            .find_map(|line| line.strip_prefix("name:"))
            .map(str::trim)
            .expect("the skill declares its name");
        assert!(
            judgment_prompt().contains(&format!("Invoke the {name} skill")),
            "the prompt names '{name}', the frontmatter's own name",
        );
        assert_eq!(
            skill_path(Path::new("/tmp/cfg"), name),
            Path::new("/tmp/cfg").join("skills").join(name).join("SKILL.md"),
            "and the install directory is that name",
        );
    }

    /// **The wizard is a skill, not a stub.** Its two files are real, its
    /// frontmatter names the directory it installs under, and it keeps every
    /// part this cut merged in: the terminal protocol, the browser step, the
    /// credentials order, the stage-state file and the handoff pointer.
    #[test]
    fn the_wizard_asset_is_whole() {
        assert!(WIZARD_SKILL.len() > 1_000, "the skill is a document, not a placeholder");
        assert!(WIZARD_TEMPLATE.len() > 1_000, "the template carries the library");
        let name = WIZARD_SKILL
            .lines()
            .find_map(|line| line.strip_prefix("name:"))
            .map(str::trim)
            .expect("the skill declares its name");
        assert_eq!(name, "wizard");
        assert_eq!(
            skill_path(Path::new("/tmp/cfg"), name),
            Path::new("/tmp/cfg").join("skills").join("wizard").join("SKILL.md"),
            "the install directory is the frontmatter's name",
        );
        // **Pinned on the words, not the wrap**: the file is prose, and a
        // clause that happens to straddle a line is still the same promise.
        let flat = WIZARD_SKILL.split_whitespace().collect::<Vec<_>>().join(" ");
        for (clause, why) in [
            ("terminal__open", "the seat's own terminal"),
            ("terminal__hand_off", "the human-only hand-off"),
            ("`terminal__read` and `terminal__write` are refused", "the blind window"),
            ("browser_navigate", "the seat's browser"),
            ("browser_hand_off", "the tab hand-off"),
            ("`open_url` in the script is the fallback", "the no-browser fallback"),
            ("`settings__get`", "credentials: settings first"),
            (
                "when it is a stored credential and your tool list carries the vault family",
                "the \
              vault is conditional on the family",
            ),
            ("If the family was withheld from this session, ask your lead", "the withheld family"),
            ("If forge has no `[vault]` configured", "the unconfigured vault"),
            ("`ask_secret` in the terminal", "then hidden entry"),
            ("Never ask for a secret in chat", "no secret in chat"),
            ("never embedded in the script", "a found value is not written into the script"),
            (
                "the agent types it at the stage's own prompt with `terminal__write`",
                "the prompt's answer",
            ),
            ("`gh variable`", "the CI destination set"),
            ("`wizards/<slug>.md`", "the stage file a handoff resumes"),
            ("a worker in its own `workers/<label>.md`", "the seat rule in the opening"),
            ("a worker keeps it in its own `workers/<label>.md`", "the seat rule"),
            ("if confirm \"Delete the old webhook?\"", "the confirm idiom"),
            ("the `handoff` skill's", "the handoff pointer, not a copy of it"),
            ("never invent UI steps", "the no-invented-UI boundary"),
        ] {
            let clause = clause.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(flat.contains(&clause), "the wizard skill drops '{clause}' ({why})");
        }
        assert!(
            WIZARD_TEMPLATE.contains("Wizard library") && WIZARD_TEMPLATE.contains("STAGES"),
            "the template keeps its library and its authoring marker",
        );
        assert!(
            WIZARD_TEMPLATE.contains("The agent runs this in the seat's own terminal"),
            "the template's header tells the same story as the skill",
        );
    }

    /// **The shipped skills ship to every install, so they name only what a
    /// fresh install has.** A user-scope skill, a plugin, a slash command or
    /// a path in one machine's home resolves to nothing there.
    #[test]
    fn the_shipped_skills_assume_no_local_environment() {
        for (skill, text) in
            [("handoff", SKILL), ("wizard", WIZARD_SKILL), ("wizard template", WIZARD_TEMPLATE)]
        {
            for (token, why) in [
                ("~/.claude", "a path in one machine's home"),
                ("superpowers", "a plugin, absent on a fresh install"),
                ("pr-review-loop", "a user-scope skill, absent on a fresh install"),
                ("dev-stack", "a project skill, absent on a fresh install"),
                ("commit-commands", "a plugin, absent on a fresh install"),
                ("`/audit-claude`", "a user-scope command, absent on a fresh install"),
                ("unslop", "a user-scope skill, absent on a fresh install"),
            ] {
                assert!(!text.contains(token), "{skill} names '{token}' ({why})");
            }
        }
    }

    /// **The memory roots are wired into the brief itself.** Passing `&[]` in
    /// `ground_truth` would leave every other test green; this seeds a real
    /// transcript and reads the brief that build produces.
    #[tokio::test]
    async fn the_ground_truth_drops_the_memory_edits_from_the_files_row() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).expect("project dir");
        let cwd = std::fs::canonicalize(&project).expect("canonical");
        let session = "9cfe315c-aaaa-bbbb-cccc-dddddddddddd";
        let key = forge_agent::userdata::catalog::scan::project_key_for_directory(Some(
            &cwd.to_string_lossy(),
        ));
        let transcript =
            forge_sdk::projects_dir_for(config).join(&key).join(format!("{session}.jsonl"));
        std::fs::create_dir_all(transcript.parent().expect("parent")).expect("projects dir");
        let memory = config.join("projects").join(&key).join("memory").join("note.md");
        let rows = [
            serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": [{"type": "text", "text": "do the thing"}]},
                "session_id": session,
            }),
            serde_json::json!({
                "type": "assistant",
                "session_id": session,
                "message": {
                    "id": "m1",
                    "role": "assistant",
                    "model": "a-model",
                    "content": [{"type": "tool_use", "id": "t1", "name": "Edit",
                                 "input": {"file_path": memory.to_string_lossy()}}],
                },
            }),
            serde_json::json!({
                "type": "assistant",
                "session_id": session,
                "message": {
                    "id": "m2",
                    "role": "assistant",
                    "model": "a-model",
                    "content": [{"type": "tool_use", "id": "t2", "name": "Edit",
                                 "input": {"file_path": "src/lib.rs"}}],
                },
            }),
        ];
        let body = rows.iter().fold(String::new(), |mut body, row| {
            body.push_str(&row.to_string());
            body.push('\n');
            body
        });
        std::fs::write(&transcript, body).expect("write transcript");

        let seat = HandoffSeat {
            slot: &SessionSlot::worker("Busytools", "forge", "handoff-cut"),
            from: session,
            cwd: &cwd,
            transcript_path: &transcript,
            role: Role::Worker { charter_opening: None },
        };
        let ground = ground_truth(config, &seat, &[], false, Vec::new()).await;
        let files = ground.sections.iter().find(|section| section.label == "files").expect("files");
        let changed =
            files.lines.iter().find(|line| line.starts_with("changed:")).expect("changed");
        assert!(changed.contains("src/lib.rs"), "the project edit is named: {changed}");
        assert!(!changed.contains("memory"), "and the memory edit is not: {changed}");
    }

    /// **A headings-only shell is not the note.** A reply carrying nothing but
    /// its own labels is an empty shell; one with any body under them is the
    /// brief.
    #[test]
    fn a_headings_only_reply_is_not_a_note() {
        assert!(!parses_as_note("## Where things stand\n## Next"));
        assert!(parses_as_note("## Next\nfix the parser."));
    }

    /// **A note at the length the prompt asks for is not truncated.** A later
    /// lowering of the cap would cut a note that followed the prompt.
    #[test]
    fn a_compliant_note_fits_under_the_cap() {
        // Realistic word lengths: at 7-8 letters a 400-word note is roughly
        // 3,200 characters, so a cap set at the note's own length proves
        // nothing about the headroom a complying session has.
        let words = |n: usize, tag: &str| vec![tag; n].join(" ");
        let note = format!("{}\n{}", words(200, "morning"), words(200, "abandon"));
        assert!(
            note.split_whitespace().count() >= 400,
            "the fixture is at least the length the prompt asks for",
        );
        assert!(
            note.chars().count() > 3_000,
            "and long enough that a materially lower ceiling would cut it: {} chars",
            note.chars().count(),
        );
        let sections = parse_judgment(&note);
        assert_eq!(sections.len(), 1, "a heading-less note parses whole");
        assert_eq!(sections[0].label, "note", "as its one note section");
        assert!(
            sections
                .iter()
                .flat_map(|section| &section.lines)
                .all(|line| !line.contains("in the transcript named above")),
            "and the cap does not cut it",
        );
    }

    /// Both memory roots are excluded: the project's and the environment's
    /// own, where the cross-project notes live.
    #[test]
    fn the_memory_roots_cover_the_project_and_the_environment() {
        let roots = memory_roots(Path::new("/tmp/cfg"), Path::new("/tmp/proj"));
        assert!(
            roots.contains(&PathBuf::from("/tmp/cfg/projects/-tmp-proj/memory")),
            "the project's memory dir exactly, not its key dir: {roots:?}",
        );
        assert!(
            roots.contains(&PathBuf::from("/tmp/cfg/memory")),
            "and the environment's, where the cross-project notes live: {roots:?}",
        );
    }

    /// **Every spelling of the memory directory matches, and the boundary
    /// still holds.** A `~/` path, a canonical spelling of a symlinked root,
    /// and a sibling sharing the prefix are the three ways a raw string
    /// comparison gets this wrong.
    #[test]
    fn the_memory_path_match_covers_spellings_and_stops_at_the_boundary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("memory");
        std::fs::create_dir_all(&root).expect("dir");
        let roots = [root.clone()];
        assert!(
            is_memory_path(&root.join("note.md").to_string_lossy(), &roots),
            "the plain spelling",
        );
        let canonical = std::fs::canonicalize(&root).expect("canonical");
        assert!(
            is_memory_path(&canonical.join("note.md").to_string_lossy(), &roots),
            "a canonical spelling of a root reached through a symlink",
        );
        let home = dirs::home_dir().expect("home");
        assert!(
            is_memory_path("~/.claude-memory-test/note.md", &[home.join(".claude-memory-test")]),
            "a home-relative spelling",
        );
        assert!(
            !is_memory_path(&dir.path().join("memory-not/x.md").to_string_lossy(), &roots),
            "a sibling that merely shares the prefix is not inside",
        );
    }

    /// **The memory the handoff writes is not the session's work.** Counting
    /// it would displace the project files the successor needs.
    #[test]
    fn the_memory_the_handoff_writes_is_not_a_project_change() {
        let roots =
            [PathBuf::from("/tmp/cfg/projects/-tmp-proj/memory"), PathBuf::from("/tmp/cfg/memory")];
        let messages = vec![
            call(
                "m1",
                "Edit",
                serde_json::json!({ "file_path": "/tmp/cfg/projects/-tmp-proj/memory/note.md" }),
            ),
            call("m2", "Edit", serde_json::json!({ "file_path": "src/handoff.rs" })),
            call(
                "m3",
                "Read",
                serde_json::json!({ "file_path": "/tmp/cfg/projects/-tmp-proj/memory/index.md" }),
            ),
            call("m4", "Read", serde_json::json!({ "file_path": "src/lib.rs" })),
            call(
                "m5",
                "Edit",
                serde_json::json!({ "file_path": "/tmp/cfg/memory/til/a-lesson.md" }),
            ),
        ];
        let section = files_section(&messages, &HandoffGitState::default(), &roots);
        assert!(
            section.lines.contains(&"changed: src/handoff.rs".to_owned()),
            "only the project edit is a change: {:?}",
            section.lines,
        );
        assert!(
            section.lines.contains(&"read: src/lib.rs".to_owned()),
            "and only the project read is a read: {:?}",
            section.lines,
        );
    }

    /// The successor is measured against what its PREDECESSOR read; the
    /// predecessor's own handoff writes are not that.
    #[test]
    fn the_memory_the_handoff_reads_is_not_a_predecessor_read() {
        let roots =
            [PathBuf::from("/tmp/cfg/projects/-tmp-proj/memory"), PathBuf::from("/tmp/cfg/memory")];
        let messages = vec![
            call(
                "r1",
                "Read",
                serde_json::json!({ "file_path": "/tmp/cfg/projects/-tmp-proj/memory/index.md" }),
            ),
            call("r2", "Read", serde_json::json!({ "file_path": "src/lib.rs" })),
            call(
                "r3",
                "Read",
                serde_json::json!({ "file_path": "/tmp/cfg/memory/til/a-lesson.md" }),
            ),
        ];
        assert_eq!(read_set(&messages, &roots), vec!["src/lib.rs".to_owned()]);
    }
}
