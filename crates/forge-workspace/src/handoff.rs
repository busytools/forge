//! The handoff brief: forge's own ground truth, and the handing-over
//! session's judgment.
//!
//! The ground truth is the capture facts: what the seat was, where it worked,
//! the branch and HEAD at the swap, and where the rest of the truth lives.
//! **It prints no live list.** The board, the threads, the crons and the
//! files are all one query away, and a list captured here is a second copy
//! that goes stale while the successor reads it. The judgment is the old
//! session's reply to forge's own prompt, captured before the swap while its
//! context still holds the work.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use forge_agent::client::SessionLaunchSettings;
use forge_primitives::{
    ContentBlock, HandoffBrief, HandoffCycle, HandoffGitState, HandoffReason, HandoffRecord,
    HandoffSection, Message,
};

use crate::SessionSlot;
use crate::protocol::{Command, NoticeSeverity, SessionUpdate};
use crate::skills_assets::{
    FORGE_ACCESSIBILITY, FORGE_ANCHOR, FORGE_API_REVIEW, FORGE_ARCHITECTURE_REVIEW,
    FORGE_AUTHENTICATION_PATTERNS, FORGE_BANNER, FORGE_BLAST_RADIUS, FORGE_BOARD_SWEEP,
    FORGE_BRAINSTORMING, FORGE_BRAND, FORGE_BUG_REVIEW, FORGE_BUILD, FORGE_CODE_REFINEMENT,
    FORGE_CONTENT_SANITIZATION, FORGE_CUT_BRIEF, FORGE_DAMAGE_CONTROL, FORGE_DATAVIZ,
    FORGE_DECISION_JOURNAL, FORGE_DESIGN_DIRECTION, FORGE_DESIGN_REVIEW, FORGE_DESIGN_SYSTEM,
    FORGE_DISPATCHING_PARALLEL_AGENTS, FORGE_DOCUMENT_CONVERSION, FORGE_DRAWING_FIRST,
    FORGE_ERROR_PATTERNS, FORGE_ESCALATION_GOVERNANCE, FORGE_EVALUATION_FRAMEWORK,
    FORGE_EXECUTING_PLANS, FORGE_FINISHING_A_DEVELOPMENT_BRANCH, FORGE_FRICTION_DETECTOR,
    FORGE_GIT_PLATFORM, FORGE_HARDEN, FORGE_HOOK_AUTHORING, FORGE_HOOK_SCOPE_GUIDE,
    FORGE_HOOKS_EVAL, FORGE_INCIDENT_TRIAGE, FORGE_LAND, FORGE_LOOP_OPTIMIZATION,
    FORGE_MAKEFILE_REVIEW, FORGE_MARKDOWN_FORMATTING, FORGE_MATH_REVIEW,
    FORGE_METACOGNITIVE_SELF_MOD, FORGE_METHODOLOGY_CURATOR, FORGE_MODULAR_SKILLS,
    FORGE_MUTATION_TESTING, FORGE_ORCHESTRATE, FORGE_PEER_HANDOFF, FORGE_PERFORMANCE_REVIEW,
    FORGE_PLAN_AUDIT, FORGE_PLUGIN_REVIEW, FORGE_PROGRESSIVE_LOADING, FORGE_PYTEST_CONFIG,
    FORGE_QUOTA_MANAGEMENT, FORGE_RECEIVING_CODE_REVIEW, FORGE_REQUESTING_CODE_REVIEW,
    FORGE_REVIEW, FORGE_RISK_CLASSIFICATION, FORGE_ROUTER, FORGE_RULES_EVAL, FORGE_RUST_REVIEW,
    FORGE_SAFETY_CRITICAL_PATTERNS, FORGE_SEM_INTEGRATION, FORGE_SERVICE_REGISTRY,
    FORGE_SESSION_DIAGNOSIS, FORGE_SHELL_REVIEW, FORGE_SKILL_AUTHORING, FORGE_SKILL_GRAPH_AUDIT,
    FORGE_SKILL_PORTFOLIO_REVIEW, FORGE_SKILLS_EVAL, FORGE_SLIDES, FORGE_SPEC, FORGE_STEWARDSHIP,
    FORGE_STORAGE_TEMPLATES, FORGE_SUBAGENT_DRIVEN_DEVELOPMENT, FORGE_SUBAGENT_TESTING,
    FORGE_SUPPLY_CHAIN_ADVISORY, FORGE_SYSTEMATIC_DEBUGGING, FORGE_TEST_DRIVEN_DEVELOPMENT,
    FORGE_TEST_REVIEW, FORGE_TESTING_QUALITY_STANDARDS, FORGE_THREAD, FORGE_THREAD_LIFECYCLE,
    FORGE_TIERED_AUDIT, FORGE_TOUCH_AND_MOBILE, FORGE_UI_BUILD, FORGE_UNIFIED_REVIEW,
    FORGE_USAGE_LOGGING, FORGE_USING_GIT_WORKTREES, FORGE_UTILITY, FORGE_UX_REVIEW,
    FORGE_VERIFICATION_BEFORE_COMPLETION, FORGE_WRITING_PLANS,
};

/// The judgment half's ceiling, in the characters it renders with. The
/// contract and the shipped skill both name it: the cap drops the tail, and
/// the next action and live children are written last, so a note over this
/// loses them first.
const JUDGMENT_CAP: usize = 5_000;

/// What the seat is, so the brief can say which charter it belongs to
/// without repeating a charter the launch already carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Role {
    Orchestrator,
    Thread { charter_opening: Option<String> },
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
pub(crate) async fn ground_truth(config_dir: &Path, seat: &HandoffSeat<'_>) -> GroundTruth {
    let read = {
        let config_dir = config_dir.to_path_buf();
        let session_id = seat.from.to_owned();
        let cwd = seat.cwd.to_path_buf();
        // The read is the whole transcript; the predecessor's read set and this
        // swap's cycle counts come off it, which only a pass over the file can
        // answer. **The session's own rows only**: a sub-agent's reads and
        // edits are the sub-agent's work, not the predecessor's, so they join
        // neither its read set nor its turn counts. Sidecar frames also carry
        // no chat row.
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
    // session's work.** Counting its reads would make the successor's re-read
    // measurement measure the handoff's own cost, so those paths are dropped
    // from the read set.
    let memory_roots = memory_roots(config_dir, seat.cwd);
    let mut truth = assemble(seat, &messages, &git, &memory_roots);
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
                    "the previous session's transcript could not be read; the predecessor's \
                     read set and this swap's cycle counts cannot be read for that reason"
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
    memory_roots: &[PathBuf],
) -> GroundTruth {
    let turns = user_prompt_count(messages);
    let mut sections = seat_sections(seat, git);
    sections.push(role_section(&seat.role));
    sections.push(uncommitted_section(git));
    sections.push(captured_section());
    sections.push(record_section(seat));
    GroundTruth { sections, cycle: cycle(messages, turns), reads: read_set(messages, memory_roots) }
}

/// The directories the handoff's own memory writes land in: the project's
/// memory dir, and the environment's own where the cross-project notes live.
///
/// **Both, not only the project's.** Either one read would measure the
/// handoff's own cost as the predecessor's, so both are dropped from the
/// read set.
fn memory_roots(config_dir: &Path, cwd: &Path) -> Vec<PathBuf> {
    let project = forge_agent::userdata::memory::project_memory_path(config_dir, cwd);
    [project.parent().map(Path::to_path_buf), Some(config_dir.join("memory"))]
        .into_iter()
        .flatten()
        .collect()
}

/// Whether `path` is inside one of the memory directories.
///
/// **The handoff turn writes memory itself.** Counting their reads would
/// measure the successor against the handoff's own cost, so its paths are
/// dropped from the read set.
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
/// **This fold counts the same prompts the watch counts.** The first user row
/// is the brief forge gave it, and the judgment prompt and the harness's own
/// notices are not turns either; everything else the CLI ran is one, a peer
/// message, a cron fire and a board chase included. The watch's counter and
/// this fold share [`counts_as_successor_turn`], so the turn the watch
/// measures at is the turn this reads.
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
                if !counts_as_successor_turn(&text) {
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
    sections.push(if let Some(branch) = git.branch.as_deref() {
        match git.head.as_deref() {
            Some(head) => fact("branch", format!("{branch} @ {head}")),
            None => fact("branch", branch.to_owned()),
        }
    } else if git.branch_unreadable {
        // **Not the same as an answer.** A probe that never ran must not be
        // read as "this is not a repository".
        fact("branch", "not read - the git probe could not run".to_owned())
    } else {
        fact("branch", "not a git repository".to_owned())
    });
    sections
}

fn fact(label: &str, line: String) -> HandoffSection {
    HandoffSection { label: label.to_owned(), lines: vec![line] }
}

fn role_section(role: &Role) -> HandoffSection {
    let lines = match role {
        Role::Orchestrator => vec!["project orchestrator".to_owned()],
        Role::Thread { charter_opening } => match charter_opening {
            Some(opening) => vec![format!("thread, charter opens: {opening}")],
            None => vec!["thread".to_owned()],
        },
    };
    HandoffSection { label: "role".to_owned(), lines }
}

/// How much of the tree is uncommitted. **The count is the capture fact, not
/// the paths**: `git status` lists them, and a path list captured at the swap
/// is the same live list the rest of this half refuses to print.
fn uncommitted_section(git: &HandoffGitState) -> HandoffSection {
    if git.dirty_unreadable {
        // **A probe that did not run is not a clean tree.** The capture line
        // below says these facts are the state at the swap, so "none" here
        // would be a claim the probe never made.
        return fact("uncommitted", "not read - the status probe could not run".to_owned());
    }
    let total = usize::try_from(git.dirty_total).unwrap_or(usize::MAX);
    fact(
        "uncommitted",
        match total {
            0 => "none".to_owned(),
            1 => "1 path".to_owned(),
            _ => format!("{total} paths"),
        },
    )
}

/// What the facts above are: read once, at the swap. **A successor must not
/// read the branch and HEAD as a promise about now**, which is the class of
/// claim PART 2's restatements got wrong.
fn captured_section() -> HandoffSection {
    fact(
        "PART 1 captured at the swap",
        "the branch and HEAD above are the state at this moment, not a promise about now"
            .to_owned(),
    )
}

fn record_section(seat: &HandoffSeat<'_>) -> HandoffSection {
    HandoffSection {
        label: "record".to_owned(),
        lines: vec![
            seat.transcript_path.display().to_string(),
            format!("session {}", seat.from),
            "anything this brief does not carry is in that transcript, not guessed".to_owned(),
            "live state is queried, not printed: the board (tasks__list), threads \
             (agents__list), crons (cron__list), files (git status)"
                .to_owned(),
        ],
    }
}

/// **One line per handoff, so the brief's shape is visible in the log
/// rather than asserted.** The bytes are what the successor pays for before
/// its first turn; the two part counts say whether a live list has crept
/// back in.
fn log_brief_built(record: &HandoffRecord, bytes: usize) {
    tracing::debug!(
        target: "forge_workspace::handoff",
        event_name = "handoff_brief_built",
        slot = %record.slot.display(),
        pair = record.pair(),
        bytes,
        ground_truth = record.brief.ground_truth.len(),
        judgment = record.brief.judgment.len(),
        "the brief the successor is given",
    );
}

/// `log_brief_built` for the default-directives guard: the filter is what is
/// under test, so the record has to come from this site rather than a target
/// written in the test.
#[cfg(any(test, feature = "testing"))]
pub fn log_brief_built_for_test(record: &HandoffRecord, bytes: usize) {
    log_brief_built(record, bytes);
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

/// Whether a prompt starts a turn of the successor's own work. **One
/// predicate for the watch and the fold**: the watch says *when* the ten
/// turns are up and the transcript fold says *what* those turns did, so a
/// watch counting a narrower set fires on a transcript holding more turns
/// than it counted - which is how the instrument went blind to every
/// delivery that was not a person's send.
pub(crate) fn counts_as_successor_turn(text: &str) -> bool {
    !is_machine_prompt_text(text)
}

/// The machine's own openings, recognised by their words alone.
///
/// **The brief, the judgment prompt and the harness's notices are not
/// turns.** They arrive as ordinary user rows, and counting one would
/// measure the successor against the harness's words.
fn is_machine_prompt_text(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with("HANDOFF - ")
        || text.starts_with(MACHINE_PREFIX)
        || crate::conversation_turns::is_task_notice(text)
        || crate::conversation_turns::is_interrupt_marker(text)
        // The CLI's own nudge after an empty response; the client draws it as
        // its own line from the same opening (`noOutputNudge`).
        || text.starts_with("[Your previous response had no visible output.")
}

/// Whether a user row is forge's own prompt rather than one that started a
/// turn.
///
/// **A forged prompt is an ordinary user row in the transcript**, and the
/// forged id is the only mark the CLI keeps. Without this the judgment
/// prompt and the brief a session arrived by would count as the session's
/// own turns in the cycle.
fn is_machine_prompt(message: &Message) -> bool {
    let Message::User { uuid, message: envelope, .. } = message else { return false };
    if uuid.as_deref().is_some_and(|id| id.starts_with("forge_nudge_")) {
        return true;
    }
    text_of(&envelope.content).is_some_and(|text| is_machine_prompt_text(&text))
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
///
/// **The ceiling is the characters the half renders with.** The section's
/// label, its colon, the indent on every later line and every line break all
/// count against [`JUDGMENT_CAP`], so a heading-heavy note cannot slip past
/// it on its bodies alone.
fn cap_judgment(mut sections: Vec<HandoffSection>) -> Vec<HandoffSection> {
    let mut budget = JUDGMENT_CAP;
    let mut kept: Vec<HandoffSection> = Vec::new();
    let mut cut = false;
    for section in sections.drain(..) {
        let mut lines = Vec::new();
        for line in section.lines {
            let cost = if lines.is_empty() {
                // `label: line`, then the line break.
                section.label.chars().count() + 2 + line.chars().count() + 1
            } else {
                // Every later line is indented four spaces.
                4 + line.chars().count() + 1
            };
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
/// **Which half is authoritative is stated first.** PART 1 is captured off
/// the seat, git and the record at the swap, so it is the half the successor
/// trusts for facts; PART 2 is its predecessor's own account, written in
/// whatever shape that session chose.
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
Invoke the forge-handoff skill and follow it. It completes this session's learnings \
into memory, records what is still running and hands it over so the new session \
can continue it, then calls `agents__handoff` with the note. If this environment \
has no such skill, do those three steps from this prompt: memory first, then \
hand over what is running, then call `agents__handoff` with the note.";

/// Forge's output contract for the note the exit call carries.
///
/// **The minimum, not a template.** Forge asks for the continuation the next
/// session needs and no shape to write it in, so the note can read however its
/// author finds clearest. What it does state is the bound: [`JUDGMENT_CAP`] is
/// a hard cut, and the next action and live children are written last, so the
/// shape is what keeps a note off the trim.
fn judgment_contract() -> String {
    format!(
        "Write the continuation the next session needs, in whatever shape reads best - \
         there is no set of headings to fill in. It must carry: where things stand, and what \
         is done and verified; what is in flight, with the row, PR, branch or session id that \
         names it; the decisions still governing the work, and why - at most five, one line \
         each; what you tried that failed, and what stopped it; and the exact next action, \
         anchored at the repo root or worktree it starts in, with the stable ids that name \
         the work (epic, board row, PR, branch) and the commit hash it is pinned to. It must \
         also carry the live state this session started: every live thread it started, by label \
         and slot; every subagent by task and transcript; every running background command or \
         monitor by command and output path; and every worktree this session created by path \
         and branch, each with the door that continues or restarts it. The live crons and the \
         open board rows are queried, not printed: PART 1 names the tools, so query rather \
         than restating those lists. Do not restate the branch and HEAD you are on, or any \
         PID: PART 1 captures the branch and HEAD at the swap and is authoritative for them, and \
         a copy written earlier is the one that goes stale. Point at what you recorded instead \
         of retelling it: \
         the memory files by name, the rolling handoff document, the board rows by id, the PR \
         numbers, the transcript. Never write a key, token, password or personal data into \
         the note. This note is Step 2's handoff document; pass the same text to \
         `agents__handoff` as `brief`. The shape above is the primary instruction; as the \
         guard against the trim, keep it under 400 words. Forge keeps at most \
         {JUDGMENT_CAP} characters of the note as it renders and drops the tail, and the \
         next action and live children are written last, so a note over the limit loses them \
         first."
    )
}

/// The judgment prompt the turn runs: forge's own words, the skill it names,
/// and the output contract for the note the exit call carries.
pub(crate) fn judgment_prompt() -> String {
    format!("{}\n\n{JUDGMENT_BODY}\n\n{}", judgment_opening(), judgment_contract())
}

/// The handoff skill forge ships and installs into the config dir.
const SKILL: &str = include_str!("handoff/SKILL.md");

/// The wizard skill's procedure, and the bash library its stages ride.
const WIZARD_SKILL: &str = include_str!("wizard/SKILL.md");
const WIZARD_TEMPLATE: &str = include_str!("wizard/template.sh");

/// The review loop's procedure.
const REVIEW_LOOP_SKILL: &str = include_str!("review_loop/SKILL.md");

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
const REVIEW_LOOP_FILES: &[(&str, &str)] = &[("SKILL.md", REVIEW_LOOP_SKILL)];

/// Every skill forge installs at boot.
///
/// **Handoff stays first.** It is the skill the seat's own handoff prompt
/// invokes; the wizard is a second directory beside it.
const SHIPPED_SKILLS: &[ShippedSkill] = &[
    ShippedSkill { name: "forge-handoff", files: HANDOFF_FILES, retired: &[] },
    ShippedSkill { name: "forge-wizard", files: WIZARD_FILES, retired: &[] },
    ShippedSkill { name: "forge-review-loop", files: REVIEW_LOOP_FILES, retired: &[] },
    ShippedSkill { name: "forge-router", files: &[("SKILL.md", FORGE_ROUTER)], retired: &[] },
    ShippedSkill {
        name: "forge-orchestrate",
        files: &[("SKILL.md", FORGE_ORCHESTRATE)],
        retired: &[],
    },
    ShippedSkill { name: "forge-thread", files: &[("SKILL.md", FORGE_THREAD)], retired: &[] },
    ShippedSkill { name: "forge-build", files: &[("SKILL.md", FORGE_BUILD)], retired: &[] },
    ShippedSkill { name: "forge-review", files: &[("SKILL.md", FORGE_REVIEW)], retired: &[] },
    ShippedSkill { name: "forge-cut-brief", files: &[("SKILL.md", FORGE_CUT_BRIEF)], retired: &[] },
    ShippedSkill {
        name: "forge-thread-lifecycle",
        files: &[("SKILL.md", FORGE_THREAD_LIFECYCLE)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-board-sweep",
        files: &[("SKILL.md", FORGE_BOARD_SWEEP)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-peer-handoff",
        files: &[("SKILL.md", FORGE_PEER_HANDOFF)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-incident-triage",
        files: &[("SKILL.md", FORGE_INCIDENT_TRIAGE)],
        retired: &[],
    },
    ShippedSkill { name: "forge-spec", files: &[("SKILL.md", FORGE_SPEC)], retired: &[] },
    ShippedSkill {
        name: "forge-plan-audit",
        files: &[("SKILL.md", FORGE_PLAN_AUDIT)],
        retired: &[],
    },
    ShippedSkill { name: "forge-anchor", files: &[("SKILL.md", FORGE_ANCHOR)], retired: &[] },
    ShippedSkill { name: "forge-land", files: &[("SKILL.md", FORGE_LAND)], retired: &[] },
    ShippedSkill {
        name: "forge-brainstorming",
        files: &[("SKILL.md", FORGE_BRAINSTORMING)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-writing-plans",
        files: &[("SKILL.md", FORGE_WRITING_PLANS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-executing-plans",
        files: &[("SKILL.md", FORGE_EXECUTING_PLANS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-subagent-driven-development",
        files: &[("SKILL.md", FORGE_SUBAGENT_DRIVEN_DEVELOPMENT)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-dispatching-parallel-agents",
        files: &[("SKILL.md", FORGE_DISPATCHING_PARALLEL_AGENTS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-test-driven-development",
        files: &[("SKILL.md", FORGE_TEST_DRIVEN_DEVELOPMENT)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-systematic-debugging",
        files: &[("SKILL.md", FORGE_SYSTEMATIC_DEBUGGING)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-verification-before-completion",
        files: &[("SKILL.md", FORGE_VERIFICATION_BEFORE_COMPLETION)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-requesting-code-review",
        files: &[("SKILL.md", FORGE_REQUESTING_CODE_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-receiving-code-review",
        files: &[("SKILL.md", FORGE_RECEIVING_CODE_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-using-git-worktrees",
        files: &[("SKILL.md", FORGE_USING_GIT_WORKTREES)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-finishing-a-development-branch",
        files: &[("SKILL.md", FORGE_FINISHING_A_DEVELOPMENT_BRANCH)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-session-diagnosis",
        files: &[("SKILL.md", FORGE_SESSION_DIAGNOSIS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-skill-authoring",
        files: &[("SKILL.md", FORGE_SKILL_AUTHORING)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-api-review",
        files: &[("SKILL.md", FORGE_API_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-architecture-review",
        files: &[("SKILL.md", FORGE_ARCHITECTURE_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-blast-radius",
        files: &[("SKILL.md", FORGE_BLAST_RADIUS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-bug-review",
        files: &[("SKILL.md", FORGE_BUG_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-code-refinement",
        files: &[("SKILL.md", FORGE_CODE_REFINEMENT)],
        retired: &[],
    },
    ShippedSkill { name: "forge-harden", files: &[("SKILL.md", FORGE_HARDEN)], retired: &[] },
    ShippedSkill {
        name: "forge-makefile-review",
        files: &[("SKILL.md", FORGE_MAKEFILE_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-math-review",
        files: &[("SKILL.md", FORGE_MATH_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-performance-review",
        files: &[("SKILL.md", FORGE_PERFORMANCE_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-rust-review",
        files: &[("SKILL.md", FORGE_RUST_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-safety-critical-patterns",
        files: &[("SKILL.md", FORGE_SAFETY_CRITICAL_PATTERNS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-shell-review",
        files: &[("SKILL.md", FORGE_SHELL_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-test-review",
        files: &[("SKILL.md", FORGE_TEST_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-tiered-audit",
        files: &[("SKILL.md", FORGE_TIERED_AUDIT)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-unified-review",
        files: &[("SKILL.md", FORGE_UNIFIED_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-risk-classification",
        files: &[("SKILL.md", FORGE_RISK_CLASSIFICATION)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-evaluation-framework",
        files: &[("SKILL.md", FORGE_EVALUATION_FRAMEWORK)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-supply-chain-advisory",
        files: &[("SKILL.md", FORGE_SUPPLY_CHAIN_ADVISORY)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-content-sanitization",
        files: &[("SKILL.md", FORGE_CONTENT_SANITIZATION)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-damage-control",
        files: &[("SKILL.md", FORGE_DAMAGE_CONTROL)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-decision-journal",
        files: &[("SKILL.md", FORGE_DECISION_JOURNAL)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-markdown-formatting",
        files: &[("SKILL.md", FORGE_MARKDOWN_FORMATTING)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-progressive-loading",
        files: &[("SKILL.md", FORGE_PROGRESSIVE_LOADING)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-error-patterns",
        files: &[("SKILL.md", FORGE_ERROR_PATTERNS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-testing-quality-standards",
        files: &[("SKILL.md", FORGE_TESTING_QUALITY_STANDARDS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-skills-eval",
        files: &[("SKILL.md", FORGE_SKILLS_EVAL)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-subagent-testing",
        files: &[("SKILL.md", FORGE_SUBAGENT_TESTING)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-skill-graph-audit",
        files: &[("SKILL.md", FORGE_SKILL_GRAPH_AUDIT)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-methodology-curator",
        files: &[("SKILL.md", FORGE_METHODOLOGY_CURATOR)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-modular-skills",
        files: &[("SKILL.md", FORGE_MODULAR_SKILLS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-design-direction",
        files: &[("SKILL.md", FORGE_DESIGN_DIRECTION)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-design-system",
        files: &[("SKILL.md", FORGE_DESIGN_SYSTEM)],
        retired: &[],
    },
    ShippedSkill { name: "forge-ui-build", files: &[("SKILL.md", FORGE_UI_BUILD)], retired: &[] },
    ShippedSkill { name: "forge-ux-review", files: &[("SKILL.md", FORGE_UX_REVIEW)], retired: &[] },
    ShippedSkill {
        name: "forge-accessibility",
        files: &[("SKILL.md", FORGE_ACCESSIBILITY)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-touch-and-mobile",
        files: &[("SKILL.md", FORGE_TOUCH_AND_MOBILE)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-drawing-first",
        files: &[("SKILL.md", FORGE_DRAWING_FIRST)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-design-review",
        files: &[("SKILL.md", FORGE_DESIGN_REVIEW)],
        retired: &[],
    },
    ShippedSkill { name: "forge-dataviz", files: &[("SKILL.md", FORGE_DATAVIZ)], retired: &[] },
    ShippedSkill {
        name: "forge-mutation-testing",
        files: &[("SKILL.md", FORGE_MUTATION_TESTING)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-skill-portfolio-review",
        files: &[("SKILL.md", FORGE_SKILL_PORTFOLIO_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-authentication-patterns",
        files: &[("SKILL.md", FORGE_AUTHENTICATION_PATTERNS)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-document-conversion",
        files: &[("SKILL.md", FORGE_DOCUMENT_CONVERSION)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-git-platform",
        files: &[("SKILL.md", FORGE_GIT_PLATFORM)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-loop-optimization",
        files: &[("SKILL.md", FORGE_LOOP_OPTIMIZATION)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-pytest-config",
        files: &[("SKILL.md", FORGE_PYTEST_CONFIG)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-quota-management",
        files: &[("SKILL.md", FORGE_QUOTA_MANAGEMENT)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-sem-integration",
        files: &[("SKILL.md", FORGE_SEM_INTEGRATION)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-service-registry",
        files: &[("SKILL.md", FORGE_SERVICE_REGISTRY)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-stewardship",
        files: &[("SKILL.md", FORGE_STEWARDSHIP)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-storage-templates",
        files: &[("SKILL.md", FORGE_STORAGE_TEMPLATES)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-usage-logging",
        files: &[("SKILL.md", FORGE_USAGE_LOGGING)],
        retired: &[],
    },
    ShippedSkill { name: "forge-utility", files: &[("SKILL.md", FORGE_UTILITY)], retired: &[] },
    ShippedSkill {
        name: "forge-escalation-governance",
        files: &[("SKILL.md", FORGE_ESCALATION_GOVERNANCE)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-friction-detector",
        files: &[("SKILL.md", FORGE_FRICTION_DETECTOR)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-hook-authoring",
        files: &[("SKILL.md", FORGE_HOOK_AUTHORING)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-hook-scope-guide",
        files: &[("SKILL.md", FORGE_HOOK_SCOPE_GUIDE)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-hooks-eval",
        files: &[("SKILL.md", FORGE_HOOKS_EVAL)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-metacognitive-self-mod",
        files: &[("SKILL.md", FORGE_METACOGNITIVE_SELF_MOD)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-plugin-review",
        files: &[("SKILL.md", FORGE_PLUGIN_REVIEW)],
        retired: &[],
    },
    ShippedSkill {
        name: "forge-rules-eval",
        files: &[("SKILL.md", FORGE_RULES_EVAL)],
        retired: &[],
    },
    ShippedSkill { name: "forge-brand", files: &[("SKILL.md", FORGE_BRAND)], retired: &[] },
    ShippedSkill { name: "forge-slides", files: &[("SKILL.md", FORGE_SLIDES)], retired: &[] },
    ShippedSkill { name: "forge-banner", files: &[("SKILL.md", FORGE_BANNER)], retired: &[] },
];

/// The skills forge installs at boot.
pub fn shipped_skills() -> &'static [ShippedSkill] {
    SHIPPED_SKILLS
}

/// How a shipped file set (a skill's directory or the agent directory) was
/// left on disk by its install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallOutcome {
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
pub fn install_skill(config_dir: &Path, skill: &ShippedSkill) -> std::io::Result<InstallOutcome> {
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
    let (held_a_copy, differing) = compare_file_set(&dir, skill.files)?;
    let sweep = sweep_candidates(&dir, skill.files, skill.retired);
    let Some(outcome) = install_outcome(held_a_copy, &differing, &sweep) else {
        return Ok(InstallOutcome::Unchanged);
    };
    write_file_set(&dir, &differing)?;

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

/// Compare a set of files against what `dir` already holds.
///
/// Returns whether any copy was already installed, and the files whose bytes
/// differ (or are missing) with their intended contents. A read that fails
/// for any reason other than absence is an error naming the path.
pub(crate) fn compare_file_set<'a>(
    dir: &Path,
    files: &[(&'a str, &'a str)],
) -> std::io::Result<(bool, Vec<(&'a str, &'a str)>)> {
    let mut held_a_copy = false;
    let mut differing: Vec<(&'a str, &'a str)> = Vec::new();
    for (name, contents) in files {
        match std::fs::read(dir.join(name)) {
            Ok(existing) => {
                held_a_copy = true;
                if existing != contents.as_bytes() {
                    differing.push((*name, *contents));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                differing.push((*name, *contents));
            }
            Err(error) => return Err(named(&error, &dir.join(name))),
        }
    }
    Ok((held_a_copy, differing))
}

/// How an install left its files on disk, or `None` when it changed nothing.
///
/// **A sweep is not a write.** A run that only removed a leftover or a
/// retired file reports `Swept`, so a boot's line must not claim the files
/// were written.
pub(crate) fn install_outcome(
    held_a_copy: bool,
    differing: &[(&str, &str)],
    sweep: &[PathBuf],
) -> Option<InstallOutcome> {
    if !held_a_copy {
        Some(InstallOutcome::Created)
    } else if !differing.is_empty() {
        Some(InstallOutcome::Replaced)
    } else if !sweep.is_empty() {
        Some(InstallOutcome::Swept)
    } else {
        None
    }
}

/// Write the differing files into `dir`, staging every one before any is
/// renamed into place.
///
/// **All content is staged before any of it is renamed into place.** A
/// two-file set whose second write failed would otherwise leave the first
/// file new and the second old. **Nothing half-written is left behind**: the
/// temps sit in a config dir a sync daemon watches, so a failure removes
/// every one.
pub(crate) fn write_file_set(dir: &Path, differing: &[(&str, &str)]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(differing.len());
    for (name, contents) in differing {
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
        if let Err(error) = std::fs::rename(temp, path) {
            remove_all(&staged);
            return Err(named(&error, path));
        }
    }
    Ok(())
}

/// The files inside one install's directory that are forge's to remove: the
/// `{file}.tmp` one of its own files leaves when a write failed, or a name
/// the install retires.
///
/// **Only its own temp names.** The directory sits in a sync-replicated
/// tree, so any other `.tmp` beside it belongs to something else. A name the
/// asset still ships is never swept, even when it is also listed as retired:
/// a future asset ending in `.tmp` would otherwise delete itself on its next
/// boot.
pub(crate) fn sweep_candidates(
    dir: &Path,
    files: &[(&str, &str)],
    retired: &[&str],
) -> Vec<PathBuf> {
    let mut sweep = Vec::new();
    let mut push = |path: PathBuf| {
        if std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_file()) {
            sweep.push(path);
        }
    };
    for (name, _) in files {
        push(dir.join(format!("{name}.tmp")));
    }
    for retired in retired {
        if !files.iter().any(|(name, _)| name == retired) {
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
    /// The Slack claim this prompt carries, when it is one of a delivery's
    /// messages: the drain records it on the domain with the queued entry,
    /// and the prompt's own lifecycle settles it - a started prompt commits
    /// it, and a window that ends without a successor releases it - so the
    /// message is neither counted delivered before it ran nor lost (#3190,
    /// #3225).
    pub slack_delivery: Option<SlackHeldDelivery>,
}

/// The Slack delivery a held prompt carries: the batch one hand-off claimed,
/// and the destination that claim was taken under, so whichever way the
/// window closes can settle the claim instead of leaving it in flight.
///
/// **A claim is never committed before its prompt starts**, so it carries
/// no token: its release gives back whatever mark the message has, which is
/// the documented contract for a never-committed claim
/// (`slack_delivery_release`).
#[derive(Debug, Clone)]
pub(crate) struct SlackHeldDelivery {
    pub project: String,
    pub team_role: Option<String>,
    pub messages: Vec<forge_primitives::slack::SlackMessage>,
    /// What this claim may write when its prompt starts, recorded when the
    /// claim is taken: the class the pass matched the delivery under - never
    /// the live subscription set at settlement - the replies another
    /// hand-off holds in flight, below which the reply high-water must stop
    /// (#3229), and the outstanding edit corrections the pass's read-through
    /// threads owe, which settle under the full-coverage proof (#3284).
    pub thread_stamp: ThreadStamp,
}

/// What a claim records for its followed threads: which classes write a
/// reply high-water, the replies another hand-off holds in flight, and the
/// outstanding edit corrections to settle at the prompt's start.
#[derive(Debug, Clone, Default)]
pub(crate) struct ThreadStamp {
    /// Whether the delivery's class records a high-water at all: true for an
    /// all-replies watch, the DM class, or the thread walk's own delivery;
    /// false for a mentions-only watch, a search-driven mention, a
    /// `MixedBlock` whose whole-replies claim the pump could not prove, or a
    /// single-message delivery - each stamp would hide replies it never
    /// carried. **The DM class records regardless of any mentions watch on
    /// the same destination**: the block that delivered the reply was the DM
    /// class's, and it carried every reply of that thread.
    pub records: bool,
    /// **Each thread's oldest reply another hand-off holds in flight.** The
    /// stamp stops below it: that reply's outcome is unknown, and a
    /// high-water above it filters it out of every later walk if the holding
    /// hand-off releases it (#3229).
    pub held_floors: Vec<HeldReplyFloor>,
    /// **The outstanding edit corrections the pass's read-through threads
    /// owe.** The pump cannot advance a thread's shared edit watermark at
    /// hand-off time any more: a parked or routed block may never run, and a
    /// mark over a correction it never delivered hides the correction from
    /// every later walk. The claim settles them when its prompt starts, over
    /// the whole carried set: every owner, participant and - when the row's
    /// stored class is a DM or unknown - every workspace DM subscriber must
    /// cover every correction (#3284, judge L2).
    pub corrections: Vec<forge_tools::slack::SlackEditCorrection>,
}

/// One thread's in-flight floor, carried on a claim.
#[derive(Debug, Clone)]
pub(crate) struct HeldReplyFloor {
    pub workspace: String,
    pub conversation: String,
    pub parent_ts: String,
    /// The oldest reply held in flight for this thread.
    pub floor_ts: String,
}

impl ThreadStamp {
    /// A delivery whose class records a high-water: an all-replies watch, the
    /// DM class, or the walk's own delivery. Fixtures only: production builds
    /// the stamp from the class the pump passed.
    #[cfg(test)]
    pub(crate) fn recording() -> Self {
        Self { records: true, held_floors: Vec::new(), corrections: Vec::new() }
    }

    /// A claim whose settlement writes no high-water: a mentions-only or
    /// search-driven delivery, or a test's hand-built park. Fixtures only:
    /// production carries the pump's own stamp on the park.
    #[cfg(test)]
    pub(crate) fn none() -> Self {
        Self::default()
    }
}

impl SlackHeldDelivery {
    /// The prompt landed on a live session: the delivery is carried, so its
    /// claim becomes delivered and the sweep stops re-offering it. **The
    /// followed threads' reply high-water and the carried edit corrections
    /// settle beside it**: the pump could not write either for a held
    /// delivery, so replies and corrections a parked or routed block carried
    /// would otherwise be re-offered once the walk reaches them (#3229,
    /// #3284).
    pub(crate) fn commit(&self, workspace: &crate::Workspace) {
        workspace.slack.slack_delivery_commit(
            &self.project,
            self.team_role.as_deref(),
            &self.messages,
        );
        self.settle_thread_high_water(workspace);
        self.settle_thread_edits(workspace);
    }

    /// Advance each carried reply's thread to the newest reply this delivery
    /// handed its destination, on the row as it stands now.
    ///
    /// Three guards decide what may be written, all mirrored from the pump:
    ///
    /// - **The class the pass matched**, recorded on the claim when it was
    ///   taken and never re-read here: only a delivery that carried every
    ///   reply of its thread stamps. A watch-mode flip inside the window
    ///   cannot turn a mention into a stamp that hides the replies it never
    ///   carried.
    /// - **The stamp stops below every reply another hand-off holds in
    ///   flight**: its outcome is unknown, and a high-water above it filters
    ///   it out of every later walk if the holder releases it - the walk
    ///   being the only path to a parent outside the newest history page.
    /// - **The row's cursor is at or above the conversation watermark**: a
    ///   block admits replies above that watermark, so only then is every
    ///   reply between the two one this delivery carried.
    ///
    /// **The read-through guarantee lives in the class, not in a check
    /// here.** The stamp requires the recording class, and the pump declines
    /// to hand one over when any reply in the block has a parent it did not
    /// read whole - so a block mixing a broadcast reply carried from the
    /// history page with a whole-read parent's replies records no stamp at
    /// all. Replies reach a delivery three ways: a block whose replies were
    /// all read through, the thread walk's whole read, or a single-message
    /// delivery (a socket event, or a mention sweep's hit). The first two
    /// carry every reply from the row's cursor, which is what the class
    /// records; a single message carries only itself, so the seam classes
    /// it non-recording. **The residual is a duplicate, never a loss**: a
    /// mixed block's whole-read replies can be re-offered once after a
    /// restart. **A missing row is not a followed thread**,
    /// so nothing walks it to re-offer the reply; a read error is not a
    /// missing row, and its retry is a duplicate rather than a loss.
    fn settle_thread_high_water(&self, workspace: &crate::Workspace) {
        use forge_tools::slack::SlackStore as _;

        if !self.thread_stamp.records {
            return;
        }
        let mut floors: std::collections::BTreeMap<(&str, &str, &str), &str> =
            std::collections::BTreeMap::new();
        for floor in &self.thread_stamp.held_floors {
            floors
                .entry((
                    floor.workspace.as_str(),
                    floor.conversation.as_str(),
                    floor.parent_ts.as_str(),
                ))
                .and_modify(|oldest| {
                    if floor.floor_ts.as_str() < *oldest {
                        *oldest = floor.floor_ts.as_str();
                    }
                })
                .or_insert(floor.floor_ts.as_str());
        }
        let mut newest: std::collections::BTreeMap<(&str, &str, &str), &str> =
            std::collections::BTreeMap::new();
        for message in &self.messages {
            let Some(parent) = message.thread_ts.as_deref() else { continue };
            // The parent repeated as its thread's own first row is not a
            // reply, and the reply high-water compares against reply `ts`.
            if parent == message.ts {
                continue;
            }
            let key = (message.workspace.as_str(), message.conversation.as_str(), parent);
            if floors.get(&key).is_some_and(|floor| message.ts.as_str() >= *floor) {
                continue;
            }
            newest
                .entry(key)
                .and_modify(|held| {
                    if message.ts.as_str() > *held {
                        *held = message.ts.as_str();
                    }
                })
                .or_insert(message.ts.as_str());
        }
        let owner = forge_primitives::slack::SlackThreadOwner {
            project: self.project.clone(),
            team_role: self.team_role.clone(),
        };
        for ((workspace_label, conversation, parent), ts) in newest {
            let row = match workspace.slack_ports.thread(workspace_label, conversation, parent) {
                Ok(Some(row)) => row,
                Ok(None) => continue,
                Err(error) => {
                    // The pump's own convention: the first failure of a kind
                    // is forge's problem and warns; the same failure after it
                    // is the same news and stays behind RUST_LOG.
                    if workspace.slack.first_sweep_mark_failure(
                        workspace_label,
                        "settle",
                        "thread-row",
                    ) {
                        tracing::warn!(
                            target: "forge_workspace::handoff",
                            event_name = "slack_thread_high_water_read_failed",
                            workspace = workspace_label,
                            conversation,
                            parent,
                            %error,
                            "reading a Slack thread row failed; a started delivery does not \
                             advance its high-water",
                        );
                    } else {
                        tracing::debug!(
                            target: "forge_workspace::handoff",
                            event_name = "slack_thread_high_water_read_failed",
                            workspace = workspace_label,
                            conversation,
                            parent,
                            %error,
                            "reading a Slack thread row still fails; a started delivery does not \
                             advance its high-water",
                        );
                    }
                    continue;
                }
            };
            let watermark = match workspace.slack_ports.watermark(workspace_label, conversation) {
                Ok(watermark) => watermark,
                Err(error) => {
                    if workspace.slack.first_sweep_mark_failure(
                        workspace_label,
                        "settle",
                        "conversation-cursor",
                    ) {
                        tracing::warn!(
                            target: "forge_workspace::handoff",
                            event_name = "slack_thread_high_water_read_failed",
                            workspace = workspace_label,
                            conversation,
                            parent,
                            %error,
                            "reading a conversation cursor failed; a started delivery does not \
                             advance its thread's high-water",
                        );
                    } else {
                        tracing::debug!(
                            target: "forge_workspace::handoff",
                            event_name = "slack_thread_high_water_read_failed",
                            workspace = workspace_label,
                            conversation,
                            parent,
                            %error,
                            "reading a conversation cursor still fails; a started delivery does \
                             not advance its thread's high-water",
                        );
                    }
                    continue;
                }
            };
            if watermark.as_deref().is_some_and(|watermark| row.cursor.as_str() < watermark) {
                continue;
            }
            if let Err(error) = workspace.slack_ports.set_thread_delivery(
                workspace_label,
                conversation,
                parent,
                &owner,
                ts,
                row.generation,
            ) {
                if workspace.slack.first_sweep_mark_failure(
                    workspace_label,
                    "settle",
                    "thread-high-water",
                ) {
                    tracing::warn!(
                        target: "forge_workspace::handoff",
                        event_name = "slack_thread_high_water_write_failed",
                        workspace = workspace_label,
                        conversation,
                        parent,
                        %error,
                        "writing a Slack thread high-water failed; a reply may be re-offered once",
                    );
                } else {
                    tracing::debug!(
                        target: "forge_workspace::handoff",
                        event_name = "slack_thread_high_water_write_failed",
                        workspace = workspace_label,
                        conversation,
                        parent,
                        %error,
                        "writing a Slack thread high-water still fails; a reply may be \
                         re-offered once",
                    );
                }
            }
        }
    }

    /// **Advance a thread's shared edit watermark only over its whole
    /// outstanding set, with every in-scope destination covering every
    /// correction.** The carried set is the pass's per-parent outstanding
    /// corrections (the block's read-through threads), so the mark cannot
    /// pass an older correction this block happened to miss: `news` is
    /// every carried correction above the row's mark, and one uncovered
    /// correction holds the mark for all of them. This claim covers `me`
    /// only for the corrections its own messages carry
    /// ([`forge_tools::slack::edit_corrections`]); every other destination
    /// must have posted the replied message itself (its own post is never
    /// delivered to it). In-scope is the row's owners and participants plus
    /// the workspace's DirectMessages subscriptions whenever the row's
    /// stored class is a DM or unknown (`dm_class != Some(false)`): the walk
    /// derives its class from the listing as well as the stored row, so a
    /// settlement reading the row before the walk's first classified read
    /// must cover the DM subscribers conservatively - a class stored as a
    /// channel is the only one that removes them. **When the proof holds,
    /// the walk is no fallback, and when it does not, the walk is the
    /// fallback**: a mark this settlement leaves alone is settled by the
    /// thread walk's own delivery, which clears the corrections it hands to
    /// the remaining destinations. The write is one `max(news)` bound to the
    /// generation of the row that was read, so a row pruned and re-created
    /// under the same key takes no stamp (#3284, #3230).
    fn settle_thread_edits(&self, workspace: &crate::Workspace) {
        use forge_tools::slack::SlackStore as _;

        if self.thread_stamp.corrections.is_empty() {
            return;
        }
        let me = forge_primitives::slack::SlackThreadOwner {
            project: self.project.clone(),
            team_role: self.team_role.clone(),
        };
        // Corrections this claim's own messages carry, for `me`'s coverage.
        let own = forge_tools::slack::edit_corrections(&self.messages);
        let mut groups: std::collections::BTreeMap<
            (&str, &str, &str),
            Vec<&forge_tools::slack::SlackEditCorrection>,
        > = std::collections::BTreeMap::new();
        for correction in &self.thread_stamp.corrections {
            groups
                .entry((
                    correction.workspace.as_str(),
                    correction.conversation.as_str(),
                    correction.parent_ts.as_str(),
                ))
                .or_default()
                .push(correction);
        }
        for ((workspace_label, conversation, parent_ts), carried) in groups {
            let Ok(Some(row)) =
                workspace.slack_ports.thread(workspace_label, conversation, parent_ts)
            else {
                // A missing row is not a followed thread: nothing walks it
                // to re-offer the correction either. A read that fails is
                // skipped too; its retry is a duplicate at worst.
                continue;
            };
            // **Every carried correction above the mark is news.** The mark
            // may not pass one of them for the others' sake.
            let news: Vec<&forge_tools::slack::SlackEditCorrection> = carried
                .into_iter()
                .filter(|correction| {
                    row.edit_watermark
                        .as_deref()
                        .is_none_or(|mark| correction.edit_ts.as_str() > mark)
                })
                .collect();
            if news.is_empty() {
                continue;
            }
            let mut in_scope: Vec<forge_primitives::slack::SlackThreadOwner> = row.owners.clone();
            for participant in &row.participants {
                if !in_scope.contains(participant) {
                    in_scope.push(participant.clone());
                }
            }
            // **A DM or unknown class takes every DM-class subscriber in the
            // workspace as a destination, whichever project owns it.** The
            // walk derives its class from the listing as well as the stored
            // row, so an unknown class must cover the DM subscribers
            // conservatively: a class stored as a channel is the only one
            // that removes them.
            if row.dm_class != Some(false) {
                for owner in workspace.slack.slack_dm_owners_for_workspace(workspace_label) {
                    if !in_scope.contains(&owner) {
                        in_scope.push(owner);
                    }
                }
            }
            let mut covered = true;
            for destination in &in_scope {
                for correction in &news {
                    let holds = if *destination == me {
                        // This claim must carry the correction itself; the
                        // outstanding set also names corrections an older
                        // pass delivered (or failed to).
                        own.iter().any(|held| {
                            held.parent_ts == correction.parent_ts
                                && held.reply_ts == correction.reply_ts
                                && held.edit_ts.as_str() >= correction.edit_ts.as_str()
                        })
                    } else {
                        workspace
                            .slack_ports
                            .own_post_by(
                                workspace_label,
                                conversation,
                                &correction.reply_ts,
                                Some(destination),
                            )
                            .unwrap_or(false)
                    };
                    if !holds {
                        covered = false;
                        break;
                    }
                }
                if !covered {
                    break;
                }
            }
            if !covered {
                continue;
            }
            let Some(newest) = news.iter().map(|correction| correction.edit_ts.as_str()).max()
            else {
                continue;
            };
            // The prune-and-recreate gate: a test can replace the row
            // between this read and the write, proving the write is bound
            // to the generation read here.
            crate::Workspace::run_slack_edit_settle_gate(workspace);
            workspace.slack.set_slack_thread_edit_watermark(
                workspace_label,
                conversation,
                parent_ts,
                newest,
                row.generation,
            );
        }
    }

    /// The prompt will never run: give the claim back so the next sweep
    /// re-offers the message rather than counting it delivered.
    pub(crate) fn release(&self, workspace: &crate::Workspace) {
        workspace.slack.slack_delivery_release(
            &self.project,
            self.team_role.as_deref(),
            &self.messages,
        );
    }
}

impl crate::Workspace {
    /// Fire the edit-settlement gate, if a test installed one. It runs
    /// between the row read and the stamp write, with no lock held, so a
    /// test can prune and re-create the row in exactly that window
    /// (#3284).
    pub(crate) fn run_slack_edit_settle_gate(&self) {
        #[cfg(not(any(test, feature = "testing")))]
        let _ = self;
        #[cfg(any(test, feature = "testing"))]
        if let Some(gate) = self.slack_edit_settle_gate.lock().as_mut() {
            gate();
        }
    }

    /// Install the edit-settlement gate. Test-only: see
    /// [`Self::run_slack_edit_settle_gate`].
    #[cfg(test)]
    pub(crate) fn set_slack_edit_settle_gate(&self, gate: Box<dyn FnMut() + Send>) {
        *self.slack_edit_settle_gate.lock() = Some(gate);
    }
}

/// The oldest reply another hand-off holds in flight, per thread, out of the
/// batch this delivery claimed only part of: the floors its stamp must stop
/// below.
pub(crate) fn held_reply_floors(
    batch: &[forge_primitives::slack::SlackMessage],
    held: &[String],
) -> Vec<HeldReplyFloor> {
    let held: std::collections::HashSet<&str> = held.iter().map(String::as_str).collect();
    let mut floors: std::collections::BTreeMap<(&str, &str, &str), &str> =
        std::collections::BTreeMap::new();
    for message in batch {
        if !held.contains(message.ts.as_str()) {
            continue;
        }
        let Some(parent) = message.thread_ts.as_deref() else { continue };
        // The parent repeated as its thread's own first row is not a reply.
        if parent == message.ts {
            continue;
        }
        floors
            .entry((message.workspace.as_str(), message.conversation.as_str(), parent))
            .and_modify(|oldest| {
                if message.ts.as_str() < *oldest {
                    *oldest = message.ts.as_str();
                }
            })
            .or_insert(message.ts.as_str());
    }
    floors
        .into_iter()
        .map(|((workspace, conversation, parent), floor_ts)| HeldReplyFloor {
            workspace: workspace.to_owned(),
            conversation: conversation.to_owned(),
            parent_ts: parent.to_owned(),
            floor_ts: floor_ts.to_owned(),
        })
        .collect()
}

/// One seat's occupant-replacement window: what opened it, the occupant it is
/// waiting for, and the prompts it holds.
#[derive(Debug)]
pub(crate) struct Window {
    pub kind: WindowKind,
    /// The attempt that opened it, minted at open. **The window's identity**:
    /// a closer naming another attempt finds nothing, so a superseded task's
    /// death cannot take a later spawn's holds (#3225).
    pub attempt: Attempt,
    /// The session the window is waiting for, once it is known: the id a
    /// `/new`/`/resume` minted, or the one a handoff build recorded. A
    /// connect under any other id is a different occupant and closes
    /// nothing; `None` (a handoff still in its judgment turn, or a fresh
    /// worker spawn that mints its own id) is named by that spawn when it
    /// adopts the window, or closes on the next connect as it always has.
    pub successor: Option<String>,
    /// **True once a running task or an adopting spawn owns this window.**
    /// The window's lifecycle is a state machine under this one lock:
    /// Open -> Owned -> Closed, or Open -> Settled(reason). Every opener
    /// acting for a running task sets it in the same lock acquisition that
    /// installs the window ([`crate::Workspace::open_replacement_owned`] for
    /// a respawn that names its successor, and
    /// [`crate::Workspace::open_replacement_for_task`] for a handoff whose
    /// successor is not minted yet), and [`crate::Workspace::adopt_window`]
    /// sets it in the same lock acquisition as the successor match for a
    /// spawn-opened window. A settler refuses a window that carries it - so
    /// an adoption and a settle can never both win, and a running task's
    /// window is never takeable (#3225, W1, A).
    pub owned: bool,
    pub held: Vec<HeldPrompt>,
}

/// One replacement attempt's identity, minted when its window opens. Only the
/// handoff module mints one; the session state carries them so a task knows
/// which window it is the closer of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attempt(u64);

/// A second replacement command arrived while one is in flight on the seat.
/// The named refusal a caller answers with, never an unknown-session error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReplacementInFlight;

/// What a closed window left: which kind it was, so a failure can word its
/// holds for the replacement that actually happened, and everything held.
#[derive(Debug)]
pub(crate) struct ClosedWindow {
    pub kind: WindowKind,
    pub held: Vec<HeldPrompt>,
}

/// Which kind of window a seat is under. The kind decides what its close
/// means - a handoff's build may still spawn under its token, a respawn owns
/// no handoff gate - and how a failure words the prompts it held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowKind {
    /// A handoff owns the seat; its attempt keeps a build that lost it from
    /// spawning.
    Handoff,
    /// A plain `/new` or `/resume` is replacing the occupant.
    Respawn,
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
    /// The attempt the gate was opened under; the build abandons if it is no
    /// longer the current one.
    pub token: Option<Attempt>,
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

    /// Open one replacement attempt on the seat: a handoff's swap or a plain
    /// `/new`/`/resume` respawn. From the moment it opens until the successor
    /// connects, a prompt aimed at the seat is held rather than run by the
    /// session on its way out.
    ///
    /// **One replacement at a time.** A window already open means another
    /// replacement owns the seat; the second open is refused with a named
    /// answer its caller can deliver, never silently taken over. Superseding
    /// the first successor is what stranded a window on a task-less resume
    /// (#3225, C1).
    pub(crate) fn open_replacement(
        &self,
        slot: &SessionSlot,
        kind: WindowKind,
    ) -> Result<Attempt, ReplacementInFlight> {
        self.open_replacement_inner(slot, kind, None, false)
    }

    /// Open a replacement on behalf of the running task that will close it,
    /// marking the window owned in the same lock acquisition that names its
    /// successor.
    ///
    /// **Owned from the moment it exists.** A live task's respawn is the
    /// spawn's, not a settler's: if the window reached any visible state
    /// unowned, a heal or a losing spawn could take it and settle the held
    /// deliveries out from under the successor on its way (#3225, A).
    pub(crate) fn open_replacement_owned(
        &self,
        slot: &SessionSlot,
        kind: WindowKind,
        successor: &str,
    ) -> Result<Attempt, ReplacementInFlight> {
        self.open_replacement_inner(slot, kind, Some(successor), true)
    }

    /// Open the window a handoff build runs under, owned at open even though
    /// its successor is not minted yet.
    ///
    /// **Any opener acting for a running task owns its window.** The handoff
    /// build opens this window before its judgment turn and names the
    /// successor only once the CLI's new id exists; in that gap a concurrent
    /// spawn naming the same successor could otherwise settle a live
    /// handoff's window and strand its deliveries, because the settler keys
    /// on the window's own marker rather than the domain's (#3225, delta 1).
    pub(crate) fn open_replacement_for_task(
        &self,
        slot: &SessionSlot,
        kind: WindowKind,
    ) -> Result<Attempt, ReplacementInFlight> {
        self.open_replacement_inner(slot, kind, None, true)
    }

    fn open_replacement_inner(
        &self,
        slot: &SessionSlot,
        kind: WindowKind,
        successor: Option<&str>,
        owned: bool,
    ) -> Result<Attempt, ReplacementInFlight> {
        let mut windows = self.windows.lock();
        if windows.contains_key(slot) {
            return Err(ReplacementInFlight);
        }
        let attempt =
            Attempt(self.swap_epochs.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1);
        windows.insert(
            slot.clone(),
            Window {
                kind,
                attempt,
                successor: successor.map(str::to_owned),
                // An opener acting for a running task owns from the first
                // instant the window is visible, so no settler can win it.
                owned,
                held: Vec::new(),
            },
        );
        tracing::info!(
            target: "forge_workspace::handoff",
            event_name = "replacement_window_opened",
            slot = %slot.display(),
            kind = ?kind,
            attempt = attempt.0,
            "a replacement window opened",
        );
        Ok(attempt)
    }

    /// Open a respawn for a plain `/new` or `/resume` on a running task and
    /// name the occupant it waits for, in one step.
    ///
    /// **The window is owned at open** (see
    /// [`Self::open_replacement_owned`]): a task-less start opens through
    /// [`Self::open_replacement`] instead and a spawn adopts its window.
    pub(crate) fn begin_respawn(
        &self,
        slot: &SessionSlot,
        successor: &str,
    ) -> Result<Attempt, ReplacementInFlight> {
        self.open_replacement_owned(slot, WindowKind::Respawn, successor)
    }

    /// Name the successor a window is waiting for, once it is known: the
    /// window then closes only on that occupant's connect, so a login or
    /// logout landing mid-build cannot take its holds.
    ///
    /// **Set once.** A second name on the same attempt is refused rather than
    /// overwriting the first: an overwritten successor is the id the first
    /// connect cannot match, which stranded the window (#3225, C1). Answers
    /// whether the name was taken.
    pub(crate) fn set_successor(
        &self,
        slot: &SessionSlot,
        attempt: Attempt,
        successor: &str,
    ) -> bool {
        let mut windows = self.windows.lock();
        let Some(window) = windows.get_mut(slot) else { return false };
        if window.attempt != attempt || window.successor.is_some() {
            return false;
        }
        window.successor = Some(successor.to_owned());
        tracing::info!(
            target: "forge_workspace::handoff",
            event_name = "replacement_window_successor",
            slot = %slot.display(),
            attempt = attempt.0,
            successor = %successor,
            "a replacement window named the successor it waits for",
        );
        true
    }

    /// Whether a handoff's swap is in flight on this seat. A respawn's window
    /// is a different kind and owns none of the handoff gates; see
    /// [`Self::window_in_progress`] for the generic test.
    pub(crate) fn swap_in_progress(&self, slot: &SessionSlot) -> bool {
        matches!(self.windows.lock().get(slot).map(|window| window.kind), Some(WindowKind::Handoff))
    }

    /// Whether any window - a handoff's swap or a plain respawn - is in
    /// flight on this seat: the occupant is being replaced, so nothing new
    /// may begin on it.
    pub(crate) fn window_in_progress(&self, slot: &SessionSlot) -> bool {
        self.windows.lock().contains_key(slot)
    }

    /// The attempt a spawned task becomes the closer of: the seat's open
    /// window when it belongs to this spawn.
    ///
    /// **The missing closer for a window the workspace opened.** A task-less
    /// `/resume` or a `/new` opens its window before the spawn; the task that
    /// spawn builds adopts it, so a task that dies before its first connect
    /// closes the window and settles what it held (#3225).
    ///
    /// **Only the spawn the window names may adopt it** (rule B). The
    /// window's successor is the opener's intended session id, and a spawn
    /// whose own intended id differs is a different replacement: adopting
    /// here would run the window's holds under the wrong occupant. The
    /// comparison is the intended id, never the one the CLI finally connects
    /// under - a spawn whose resume and same-id create are both refused still
    /// belongs to the window it was started under. A window that names none
    /// belongs to the spawn that mints inside it (a fresh worker `/new`), so
    /// that spawn records its intended id as the name here, once.
    pub(crate) fn adopt_window(&self, slot: &SessionSlot, intended: &str) -> Option<Attempt> {
        let mut windows = self.windows.lock();
        let window = windows.get_mut(slot)?;
        match window.successor.as_deref() {
            Some(expected) if expected == intended => {
                // **Open -> Owned, in this one lock.** A settler's take
                // checks the same marker under the same lock, so the two
                // transitions cannot both win (#3225, W1).
                window.owned = true;
                Some(window.attempt)
            }
            Some(_) => None,
            None => {
                window.successor = Some(intended.to_owned());
                window.owned = true;
                let attempt = window.attempt;
                tracing::info!(
                    target: "forge_workspace::handoff",
                    event_name = "replacement_window_successor",
                    slot = %slot.display(),
                    attempt = attempt.0,
                    successor = %intended,
                    "a replacement window named the successor it waits for",
                );
                Some(attempt)
            }
        }
    }

    /// **One held prompt's ending, at the seam.** Take any queue copy under
    /// `uuid` out of the domain - the caller's ending is the one this prompt
    /// gets, and no later queue settle may announce or end it again - and
    /// give its claim back: the domain's by-uuid record first (a routed
    /// delivery's, which the re-hold does not carry), the hold's own copy
    /// second. Every window/held-prompt ending path calls this once
    /// (#3225, rule B's settlement corollary, P2).
    pub(crate) fn settle_held_prompt(
        &self,
        slot: &SessionSlot,
        uuid: &str,
        hold_claim: Option<&SlackHeldDelivery>,
    ) {
        let domain = self.domain_session_for(slot);
        let mut domain_claim = None;
        if let Some(domain) = &domain {
            let mut guard = domain.lock();
            guard.drop_queued_prompt(uuid);
            domain_claim = guard.take_slack_claim(uuid);
        }
        if let Some(claim) = domain_claim {
            claim.release(self);
        } else if let Some(claim) = hold_claim {
            claim.release(self);
        }
    }

    /// Close `attempt`'s window, if it is still the seat's. **Owner-scoped**:
    /// an earlier attempt's closer finds the later window and closes
    /// nothing, so a superseded task's death cannot take its successor's
    /// holds.
    pub(crate) fn close_window(
        &self,
        slot: &SessionSlot,
        attempt: Attempt,
        via: &'static str,
    ) -> Option<ClosedWindow> {
        let mut windows = self.windows.lock();
        // **A settler closes only an Open window.** An owned window belongs
        // to the task or spawn inside it and is closed by that owner's own
        // closer (#3225, W1).
        if windows.get(slot).is_none_or(|window| window.attempt != attempt || window.owned) {
            return None;
        }
        let window = windows.remove(slot)?;
        tracing::info!(
            target: "forge_workspace::handoff",
            event_name = "replacement_window_closed",
            slot = %slot.display(),
            attempt = attempt.0,
            kind = ?window.kind,
            held = window.held.len(),
            via,
            "a replacement window closed",
        );
        Some(ClosedWindow { kind: window.kind, held: window.held })
    }

    /// The adopting spawn's own close: `attempt`'s window, adopted or not.
    /// Only the task that adopted an attempt knows the attempt it adopted,
    /// so this is the closer its connect and death use.
    pub(crate) fn close_owned_window(
        &self,
        slot: &SessionSlot,
        attempt: Attempt,
        via: &'static str,
    ) -> Option<ClosedWindow> {
        let mut windows = self.windows.lock();
        if windows.get(slot).is_none_or(|window| window.attempt != attempt) {
            return None;
        }
        let window = windows.remove(slot)?;
        tracing::info!(
            target: "forge_workspace::handoff",
            event_name = "replacement_window_closed",
            slot = %slot.display(),
            attempt = attempt.0,
            kind = ?window.kind,
            held = window.held.len(),
            via,
            "a replacement window closed",
        );
        Some(ClosedWindow { kind: window.kind, held: window.held })
    }

    /// A loser's settle: take the window this spawn named, **only while it is
    /// still Open**, in one lock acquisition. A spawn that adopted it between
    /// the loser's fast-path check and here keeps its window; one that never
    /// did cannot (rule B's corollary, #3225 W1).
    pub(crate) fn take_unadopted_window_named(
        &self,
        slot: &SessionSlot,
        intended: &str,
    ) -> Option<ClosedWindow> {
        let mut windows = self.windows.lock();
        let window = windows.get(slot)?;
        if window.successor.as_deref() != Some(intended) || window.owned {
            return None;
        }
        let window = windows.remove(slot)?;
        tracing::info!(
            target: "forge_workspace::handoff",
            event_name = "replacement_window_closed",
            slot = %slot.display(),
            attempt = window.attempt.0,
            kind = ?window.kind,
            held = window.held.len(),
            via = "lost_the_race",
            "a replacement window closed",
        );
        Some(ClosedWindow { kind: window.kind, held: window.held })
    }

    /// The successor's own close: `attempt`'s window, and only while
    /// `session_id` is the occupant it named (a window that names none
    /// closes on the next connect, as it always has). A login or logout
    /// connect leaves the window open for the session the replacement
    /// actually started.
    pub(crate) fn close_successor(
        &self,
        slot: &SessionSlot,
        attempt: Attempt,
        session_id: &str,
    ) -> Option<ClosedWindow> {
        let mut windows = self.windows.lock();
        let window = windows.get(slot)?;
        if window.attempt != attempt {
            return None;
        }
        if window.successor.as_deref().is_some_and(|expected| expected != session_id) {
            return None;
        }
        let window = windows.remove(slot)?;
        tracing::info!(
            target: "forge_workspace::handoff",
            event_name = "replacement_window_closed",
            slot = %slot.display(),
            attempt = attempt.0,
            kind = ?window.kind,
            held = window.held.len(),
            via = "successor_connect",
            successor = %session_id,
            "a replacement window closed",
        );
        Some(ClosedWindow { kind: window.kind, held: window.held })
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

    /// Whether `attempt` is still the seat's window.
    ///
    /// **A build that lost the seat must not spawn.** A replacement during
    /// `ground_truth` closes the gate, and a later handoff may open a new
    /// one; only the attempt says whether the NewSession this build is about
    /// to dispatch is still its own.
    pub(crate) fn attempt_is_current(&self, slot: &SessionSlot, attempt: Attempt) -> bool {
        self.windows.lock().get(slot).is_some_and(|window| window.attempt == attempt)
    }

    /// Whether the seat's open window is owned, for a test that pins the
    /// state an opener creates without reading the window itself.
    #[cfg(test)]
    pub(crate) fn window_owned_for_test(&self, slot: &SessionSlot) -> Option<bool> {
        self.windows.lock().get(slot).map(|window| window.owned)
    }

    /// Whether `attempt`'s window is open and waits for `successor`.
    ///
    /// **The handoff build dispatches its successor through the same
    /// `NewSession` a `/new` sends**, with the window already open and named.
    /// The session task must not read that as a second replacement and refuse
    /// its own build's spawn.
    pub(crate) fn successor_is(
        &self,
        slot: &SessionSlot,
        attempt: Attempt,
        successor: &str,
    ) -> bool {
        self.windows.lock().get(slot).is_some_and(|window| {
            window.attempt == attempt && window.successor.as_deref() == Some(successor)
        })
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
            slack_delivery: None,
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

    /// Hold a prompt for the successor. `true` when a handoff swap or a
    /// respawn took it - both end at the successor's connect, which drains
    /// what they held.
    ///
    /// **The check and the hold are one lock**: a window closing between
    /// them would leave a prompt held for a successor nothing is bringing.
    pub(crate) fn hold_prompt(&self, slot: &SessionSlot, prompt: HeldPrompt) -> bool {
        let mut windows = self.windows.lock();
        let Some(window) = windows.get_mut(slot) else {
            return false;
        };
        window.held.push(prompt);
        true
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
        if !self.attempt_is_current(&request.slot, token) {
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
        let seat = HandoffSeat {
            slot: &request.slot,
            from: &request.from,
            cwd: &cwd,
            transcript_path: &transcript_path,
            role: request.role.clone(),
        };
        let truth = ground_truth(self.config_dir(), &seat).await;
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
        if !self.attempt_is_current(&request.slot, token) {
            tracing::debug!(
                target: "forge_workspace::handoff",
                event_name = "handoff_build_lost_the_seat",
                slot = %request.slot.display(),
                "the swap gate closed while the brief was built; the handoff is not run",
            );
            self.end_machine_turn(&request.slot);
            return;
        }
        log_brief_built(&record, text.len());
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
            handoff_build: true,
        }) {
            self.clear_pending_brief(&request.slot);
            // Only the window this build opened is its to close: a seat taken
            // again while it dispatched has another handoff's holds.
            let held = match request.token {
                Some(token) => self
                    .close_owned_window(&request.slot, token, "handoff_build_failed")
                    .map_or_else(Vec::new, |closed| closed.held),
                None => Vec::new(),
            };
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
                // Nothing held here will run: take the queue copy out and
                // give the claim back, wherever it is held - the ending
                // below is this prompt's only one.
                self.settle_held_prompt(
                    &request.slot,
                    &prompt.uuid,
                    prompt.slack_delivery.as_ref(),
                );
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

    fn seat() -> HandoffSeat<'static> {
        HandoffSeat {
            slot: Box::leak(Box::new(SessionSlot::thread("Busytools", "forge", "handoff-cut"))),
            from: "9cfe315c-aaaa-bbbb-cccc-dddddddddddd",
            cwd: Path::new("/tmp/forge"),
            transcript_path: Path::new("/tmp/projects/forge/9cfe315c.jsonl"),
            role: Role::Thread { charter_opening: Some("You build the cut.".to_owned()) },
        }
    }

    /// The brief as the successor reads it. **A label that names a removed
    /// list still prints**, so an absence test that joins the lines alone
    /// cannot see one.
    fn render_ground(ground: &GroundTruth) -> String {
        brief_text(
            "9cfe315c -> 4b21e0a7",
            &forge_primitives::HandoffBrief {
                ground_truth: ground.sections.clone(),
                judgment: Vec::new(),
            },
        )
    }

    /// The seat and the record are what tell the successor which session
    /// this brief belongs to, and where the rest of the truth is.
    ///
    /// **The seat's facts are one labelled row each.** The brief draws a
    /// table, so a fact carried inside another row's value has no column of
    /// its own and reads as part of the label above it.
    #[test]
    fn the_seat_and_the_record_name_the_identity_and_the_transcript() {
        let ground = assemble(&seat(), &[], &HandoffGitState::default(), &[]);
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
        let on_a_branch = assemble(&seat(), &[], &git, &[]);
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
        assert!(
            record.lines.iter().any(|line| {
                line.contains("live state is queried, not printed")
                    && line.contains("tasks__list")
                    && line.contains("agents__list")
                    && line.contains("cron__list")
                    && line.contains("git status")
            }),
            "and the query each live list is reached by: {:?}",
            record.lines,
        );
        let role = ground.sections.iter().find(|section| section.label == "role").expect("role");
        assert_eq!(
            role.lines,
            vec!["thread, charter opens: You build the cut.".to_owned()],
            "the role line says which charter this brief belongs to",
        );
    }

    /// **The capture caveat and the transcript pointer are shipped text.** A
    /// rewording that flips either changes what the successor trusts: the
    /// caveat is what stops the branch being read as a promise, and the
    /// pointer is the only address of everything the brief does not carry.
    #[test]
    fn the_capture_caveat_and_the_transcript_pointer_are_pinned() {
        let ground = assemble(&seat(), &[], &HandoffGitState::default(), &[]);
        let captured = ground
            .sections
            .iter()
            .find(|section| section.label == "PART 1 captured at the swap")
            .expect("the capture caveat");
        assert_eq!(
            captured.lines,
            vec![
                "the branch and HEAD above are the state at this moment, not a promise about now"
                    .to_owned()
            ],
        );
        let record =
            ground.sections.iter().find(|section| section.label == "record").expect("the record");
        assert!(
            record.lines.contains(
                &"anything this brief does not carry is in that transcript, not guessed".to_owned()
            ),
            "the transcript pointer is the address of everything else: {:?}",
            record.lines,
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

    /// **The watch and the fold count the same prompts.** The instrument used
    /// to count a person's send alone while the transcript counted every
    /// delivery, so a successor whose first turns were peer messages, cron
    /// fires or board chases went unmeasured.
    #[test]
    fn a_peer_cron_or_board_prompt_is_a_successor_turn() {
        for prompt in [
            "[Message id=m-1 from agent 'forge/steward' (org 'Busytools')]\n\nis the cron filed?",
            "run the nightly sweep",
            "a row you own has gone ready: 24be45da the handoff continuation",
        ] {
            assert!(counts_as_successor_turn(prompt), "'{prompt}' starts a turn");
        }
        for machine in [
            "HANDOFF - old -> new\n\nPART 1: GROUND TRUTH",
            "A handoff is starting for this session: its context is nearly full",
            "<task-notification>\n<task-id>b1</task-id>\n</task-notification>",
            "[Request interrupted by user for tool use]",
            "[Your previous response had no visible output. Please continue.]",
        ] {
            assert!(!counts_as_successor_turn(machine), "'{machine}' is the machine's own");
        }

        // **The board chase is a machinery row by id and a turn by its
        // words.** The fold counts what the CLI ran, so the forged id does
        // not hide a turn the way it hides the machinery from a chat fold.
        let mut board = user("a row you own has gone ready: 24be45da");
        if let Message::User { uuid, .. } = &mut board {
            *uuid = Some("forge_nudge_7_deadbeef".to_owned());
        }
        let messages = vec![
            user("HANDOFF - old -> new"),
            user("[Message id=m-2 from agent 'forge/steward' (org 'Busytools')]\n\nstatus?"),
            user("run the nightly sweep"),
            board,
        ];
        assert_eq!(
            successor_counts(&messages, &[]).turns,
            3,
            "the three deliveries are turns; the brief is not",
        );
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

    /// **The count is the capture fact; the paths are not.** A tree with 60
    /// changed paths says 60, and a successor lists them with `git status`.
    /// A path here would be the live list PART 1 refuses to carry.
    #[test]
    fn the_uncommitted_count_is_the_trees_and_the_paths_stay_out() {
        let git = HandoffGitState {
            branch: Some("main".to_owned()),
            head: Some("abc".to_owned()),
            dirty_total: 60,
            ..HandoffGitState::default()
        };
        assert_eq!(
            uncommitted_section(&git).lines,
            vec!["60 paths".to_owned()],
            "the tree's own count",
        );
        let one = HandoffGitState { dirty_total: 1, ..HandoffGitState::default() };
        assert_eq!(uncommitted_section(&one).lines, vec!["1 path".to_owned()], "one is singular");
        assert_eq!(
            uncommitted_section(&HandoffGitState::default()).lines,
            vec!["none".to_owned()],
            "a clean tree says none",
        );
        let unread = HandoffGitState { dirty_unreadable: true, ..HandoffGitState::default() };
        assert_eq!(
            uncommitted_section(&unread).lines,
            vec!["not read - the status probe could not run".to_owned()],
            "a probe that did not run is not a clean tree",
        );
    }

    /// **A probe that could not run is not an answer.** The capture line
    /// right below these facts says they are the state at the swap, so a
    /// timeout must read as "not read", never as "not a git repository" or a
    /// clean tree.
    #[test]
    fn a_git_probe_that_could_not_run_is_not_read() {
        let unread = HandoffGitState {
            branch_unreadable: true,
            dirty_unreadable: true,
            ..HandoffGitState::default()
        };
        let ground = assemble(&seat(), &[], &unread, &[]);
        let branch =
            ground.sections.iter().find(|section| section.label == "branch").expect("branch");
        assert_eq!(
            branch.lines,
            vec!["not read - the git probe could not run".to_owned()],
            "a probe that did not run is stated, not answered",
        );
        let uncommitted = ground
            .sections
            .iter()
            .find(|section| section.label == "uncommitted")
            .expect("uncommitted");
        assert_eq!(uncommitted.lines, vec!["not read - the status probe could not run".to_owned()],);

        // **A directory git answered as outside a repository keeps its own
        // fact.** That refusal is an answer, not a failed probe.
        let outside = assemble(&seat(), &[], &HandoffGitState::default(), &[]);
        let branch =
            outside.sections.iter().find(|section| section.label == "branch").expect("branch");
        assert_eq!(branch.lines, vec!["not a git repository".to_owned()]);
    }

    /// **A sub-agent's calls are the instance's, not the session's.** A
    /// parented Read never reaches the predecessor's read set, whether the
    /// handoff read folded a sidecar or a caller handed the fold a parented
    /// frame (#1763).
    #[test]
    fn a_subagents_calls_stay_out_of_the_read_set() {
        let mut child = call("t-child", "Read", serde_json::json!({ "file_path": "p/child.txt" }));
        if let Message::Assistant { parent_tool_use_id, .. } = &mut child {
            *parent_tool_use_id = Some("toolu_dispatch".to_owned());
        }
        let main = call("t-main", "Read", serde_json::json!({ "file_path": "p/main.txt" }));
        let messages = vec![child, main];

        assert_eq!(
            read_set(&messages, &[]),
            vec!["p/main.txt".to_owned()],
            "the session's own read is the set; the sub-agent's is not",
        );
    }

    /// **The brief prints no file list.** The predecessor's edits, its reads,
    /// the dirty paths and the diff were the largest live list in PART 1; a
    /// successor runs `git status`. Re-adding any of them fails the shape
    /// test and this one.
    #[test]
    fn the_brief_prints_no_changed_or_read_files() {
        let messages = vec![
            call("t1", "Read", serde_json::json!({ "file_path": "src/lib.rs" })),
            call("t2", "Edit", serde_json::json!({ "file_path": "src/handoff.rs" })),
            call("t3", "Write", serde_json::json!({ "file_path": "docs/handoff.md" })),
        ];
        let git = HandoffGitState {
            branch: Some("worktree-handoff-cut".to_owned()),
            head: Some("94cab2f20".to_owned()),
            dirty_total: 1,
            ..HandoffGitState::default()
        };
        let ground = assemble(&seat(), &messages, &git, &[]);
        let text = render_ground(&ground);
        for gone in [
            "changed:",
            "read:",
            "diff:",
            " M src/handoff.rs",
            "src/lib.rs",
            "docs/handoff.md",
            "src/handoff.rs | 10",
        ] {
            assert!(!text.contains(gone), "the brief prints no file list, found '{gone}': {text}");
        }
        let uncommitted =
            ground.sections.iter().find(|section| section.label == "uncommitted").expect("the row");
        assert_eq!(uncommitted.lines, vec!["1 path".to_owned()], "the count stays");
    }

    /// **PART 1 is the capture facts and nothing else, in order.** A live
    /// list added back - the seat's board block, the open rows, the files,
    /// the threads, the crons, a child list or the process tree - changes
    /// this list and fails. That equality is the mutation check for every
    /// removal, and the production path is pinned again in
    /// `a_handoff_swaps_under_the_id_its_row_names`.
    #[test]
    fn the_ground_truth_is_exactly_the_capture_facts() {
        let messages = vec![
            user("go"),
            call("t1", "Edit", serde_json::json!({ "file_path": "src/a.rs" })),
            call("t2", "Read", serde_json::json!({ "file_path": "src/b.rs" })),
        ];
        let git = HandoffGitState {
            branch: Some("main".to_owned()),
            head: Some("abc".to_owned()),
            dirty_total: 0,
            ..HandoffGitState::default()
        };
        let ground = assemble(&seat(), &messages, &git, &[]);
        let labels: Vec<&str> = ground.sections.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "seat",
                "cwd",
                "branch",
                "role",
                "uncommitted",
                "PART 1 captured at the swap",
                "record",
            ],
            "the brief is exactly the capture facts",
        );
        for gone in [
            "board",
            "files",
            "agents",
            "background",
            "monitors",
            "processes",
            "live threads",
            "live crons",
            "open board rows",
        ] {
            assert!(
                !labels.contains(&gone),
                "the removed live list '{gone}' is not a section: {labels:?}",
            );
        }
    }

    /// **PART 1 carries no live child list.** The successor has to know what
    /// to resume, and the note's live-children line is where those go; a
    /// list forge read itself would be the same fact twice, one of them
    /// stale by the time it is read.
    #[test]
    fn the_brief_prints_no_live_children_or_processes() {
        let ground = assemble(&seat(), &[], &HandoffGitState::default(), &[]);
        let text = render_ground(&ground);
        for gone in ["agents:", "background:", "monitors:", "processes:", "none running"] {
            assert!(!text.contains(gone), "the brief prints no child list, found '{gone}': {text}");
        }
    }

    /// **PART 1 carries no project live state.** The threads, the crons and
    /// the open rows are queries, and the record section names each tool.
    /// A captured copy goes stale while the successor reads it.
    #[test]
    fn the_brief_prints_no_threads_crons_or_open_rows() {
        let ground = assemble(&seat(), &[], &HandoffGitState::default(), &[]);
        let text = render_ground(&ground);
        for gone in [
            "live threads:",
            "live crons:",
            "open board rows:",
            "none live",
            "none scheduled",
            "none open",
        ] {
            assert!(
                !text.contains(gone),
                "the brief prints no project live state, found '{gone}': {text}",
            );
        }
        assert!(
            text.contains("threads (agents__list)") && text.contains("crons (cron__list)"),
            "the query it is reached by is named instead: {text}",
        );
    }

    /// **PART 1 carries no seat board block.** The rows the seat owns and
    /// their links were the largest block in the brief; the board is queried.
    #[test]
    fn the_brief_prints_no_seat_board_block() {
        let ground = assemble(
            &seat(),
            &[call("t1", "Read", serde_json::json!({ "file_path": "src/lib.rs" }))],
            &HandoffGitState::default(),
            &[],
        );
        let labels: Vec<&str> = ground.sections.iter().map(|s| s.label.as_str()).collect();
        assert!(!labels.contains(&"board"), "the seat's board block is not a section: {labels:?}");
        let text = render_ground(&ground);
        assert!(!text.contains("no rows owned"), "and the empty state is not claimed: {text}");
        assert!(!text.contains("links:"), "nor the rows' links: {text}");
    }

    /// **PART 1 carries no live state at all.** The four families above are
    /// the whole of what it used to print; the record section is the one
    /// place the successor is told how to ask.
    #[test]
    fn the_brief_prints_no_live_list_of_any_family() {
        let ground = assemble(&seat(), &[], &HandoffGitState::default(), &[]);
        let labels: Vec<&str> = ground.sections.iter().map(|s| s.label.as_str()).collect();
        for gone in [
            "board",
            "files",
            "live threads",
            "live crons",
            "open board rows",
            "agents",
            "background",
            "monitors",
            "processes",
        ] {
            assert!(!labels.contains(&gone), "'{gone}' is not a section: {labels:?}");
        }
        assert_eq!(labels.len(), 7, "the capture facts and nothing else: {labels:?}");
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

    /// **The cap counts characters at its exact boundary.** A note of
    /// exactly `JUDGMENT_CAP` characters fits whole; one more cuts, and the
    /// cut is stated. The multi-byte cases fail a `len()` refactor, which
    /// would cut a CJK note at about a third of what its author wrote.
    #[test]
    fn the_cap_counts_characters_at_its_boundary_and_in_multi_byte_text() {
        let cut_in = |sections: &[HandoffSection]| {
            sections.iter().flat_map(|section| &section.lines).any(|line| {
                line.contains("transcript named above")
                    || line.contains("longer than the brief allows")
            })
        };
        // **A heading-less note renders as `note: body`, then its break.** Its
        // six characters of label and colon and one break are charged too, so
        // a body of 4,993 characters renders at exactly the ceiling.
        let rendered = |body: usize| "note: ".chars().count() + body + 1;
        for (body, fits) in [
            (JUDGMENT_CAP - 8, true),  // 4,999 rendered
            (JUDGMENT_CAP - 7, true),  // 5,000 rendered, at the ceiling
            (JUDGMENT_CAP - 6, false), // 5,001 rendered
        ] {
            assert_eq!(
                cut_in(&parse_judgment(&"a".repeat(body))),
                !fits,
                "a note rendering {} characters fits only up to the ceiling",
                rendered(body),
            );
        }

        // **The labels count too.** These bodies and breaks are 4,982
        // characters; the two headings add 25 more and take it past the
        // ceiling, which a bodies-only cap would have let through.
        let heavy =
            format!("## Where things stand\n{}\n## Next\n{}", "a".repeat(2_490), "b".repeat(2_490));
        assert!(
            cut_in(&parse_judgment(&heavy)),
            "heading labels count against the cap: {:?}",
            parse_judgment(&heavy),
        );

        // **The indent counts too.** 2,490 and 2,499 characters on two lines
        // are 4,997 with the label and breaks; the four spaces before the
        // second line take it past the ceiling.
        let indented = format!("{}\n{}", "a".repeat(2_490), "b".repeat(2_499));
        assert!(
            cut_in(&parse_judgment(&indented)),
            "the second line's indent counts: {:?}",
            parse_judgment(&indented),
        );

        // **Characters, not bytes.** 4,993 CJK characters are 14,979 bytes;
        // a byte cap would cut this note well below its rendered length.
        let wide = "漢".repeat(JUDGMENT_CAP - 8);
        let sections = parse_judgment(&wide);
        let lines: Vec<&str> =
            sections.iter().flat_map(|section| &section.lines).map(String::as_str).collect();
        assert!(
            !cut_in(&sections),
            "a multi-byte note at the character ceiling is not cut: {lines:?}",
        );
        assert_eq!(
            lines.first().map(|line| line.chars().count()),
            Some(JUDGMENT_CAP - 8),
            "the whole note survives",
        );
        let over = "漢".repeat(JUDGMENT_CAP - 6);
        assert!(
            cut_in(&parse_judgment(&over)),
            "one character past the rendered ceiling states the cut: {:?}",
            parse_judgment(&over),
        );
    }

    /// The successor reads the facts before the judgment, under the two
    /// part headings.
    #[test]
    fn the_brief_puts_the_ground_truth_before_the_judgment() {
        let brief = HandoffBrief {
            ground_truth: vec![HandoffSection {
                label: "seat".to_owned(),
                lines: vec!["Busytools/forge/orchestrator".to_owned()],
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
        assert!(text.contains("seat: Busytools/forge/orchestrator"), "the facts are rendered");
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
        let slot = SessionSlot::orchestrator("Busytools", "forge");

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
        let slot = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.register_domain_session(slot.clone(), None);

        assert!(!workspace.handoff_in_flight(&slot), "an idle seat takes input");

        workspace.domain_session_for(&slot).expect("the domain").lock().handoff.awaiting = true;
        assert!(workspace.handoff_in_flight(&slot), "the judgment turn owns it");
        workspace.domain_session_for(&slot).expect("the domain").lock().handoff.awaiting = false;

        let attempt =
            workspace.open_replacement(&slot, WindowKind::Handoff).expect("the seat is free");
        assert!(workspace.handoff_in_flight(&slot), "the swap's build and spawn own it");
        let _ = workspace.close_window(&slot, attempt, "test");
        assert!(!workspace.handoff_in_flight(&slot), "the successor hands the seat back");
    }

    /// Every machinery delivery goes through one gate, so a cron, a peer
    /// message, a Gotify push and a Slack message all wait for the successor
    /// rather than starting a turn on the session that is leaving.
    #[test]
    fn a_machinery_prompt_waits_for_the_successor() {
        use crate::protocol::PromptSource;

        let (workspace, _rx) = crate::Workspace::testing_stub();
        let slot = SessionSlot::orchestrator("Busytools", "forge");
        let attempt =
            workspace.open_replacement(&slot, WindowKind::Handoff).expect("the seat is free");

        workspace
            .dispatch_workspace_prompt_under(
                &slot,
                "the cron fired".to_owned(),
                PromptSource::Cron,
                "cron-1",
            )
            .expect("a held prompt is an accepted prompt");

        let held = workspace.close_window(&slot, attempt, "test").expect("the window").held;
        assert_eq!(held.len(), 1, "the delivery is held, not run: {held:?}");
        assert_eq!(held[0].text, "the cron fired");
        assert_eq!(held[0].source, PromptSource::Cron, "and it keeps who sent it");
        assert!(!workspace.swap_in_progress(&slot), "the gate closes with the take");
    }

    /// **A plain `/new` or `/resume` respawn holds deliveries without owning
    /// the seat.** The window is the swap's smallest half - a prompt aimed at
    /// the seat waits for its successor - and nothing handoff-shaped may read
    /// it: the composer stays live and a handoff exit is still refused,
    /// because no handoff is running (#3190).
    #[test]
    fn a_respawn_holds_prompts_without_reading_as_a_handoff() {
        use crate::protocol::PromptSource;

        let (workspace, _rx) = crate::Workspace::testing_stub();
        let slot = SessionSlot::orchestrator("Busytools", "forge");
        let attempt = workspace.begin_respawn(&slot, "slack-successor").expect("the seat is free");

        assert!(!workspace.swap_in_progress(&slot), "no handoff opened a swap");
        assert!(!workspace.handoff_in_flight(&slot), "and the composer stays live");
        workspace
            .dispatch_workspace_prompt_under(
                &slot,
                "a slack delivery".to_owned(),
                PromptSource::Slack,
                "slack-1",
            )
            .expect("a held prompt is an accepted prompt");
        let held = workspace.close_owned_window(&slot, attempt, "test").expect("the window").held;
        assert_eq!(held.len(), 1, "the delivery waits for the successor: {held:?}");
        assert_eq!(held[0].uuid, "slack-1", "under the id it was accepted with");
        assert!(!workspace.window_in_progress(&slot), "and the window closes with the take");

        // **A handoff's swap is the authority while it runs.** A respawn
        // begun on it is refused, so the build's attempt still names the seat.
        let attempt =
            workspace.open_replacement(&slot, WindowKind::Handoff).expect("the seat is free");
        assert!(
            workspace.begin_respawn(&slot, "respawn-successor").is_err(),
            "a respawn must leave a running handoff's swap alone",
        );
        assert!(workspace.attempt_is_current(&slot, attempt), "the opener still owns the gate");
        let _ = workspace.close_window(&slot, attempt, "test");
    }

    /// **Only the spawn a window names may adopt it.** A second spawn that
    /// reaches the seat carries its own intended id; adopting the window
    /// would run its holds under the wrong occupant (rule B).
    #[test]
    fn a_spawn_with_a_different_intended_id_does_not_adopt_the_window() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        let slot = SessionSlot::orchestrator("Busytools", "forge");
        let attempt =
            workspace.begin_respawn(&slot, "the-intended-occupant").expect("the seat is free");
        assert_eq!(
            workspace.adopt_window(&slot, "another-spawns-id"),
            None,
            "a different intended id is a different replacement",
        );
        assert!(workspace.window_in_progress(&slot), "and the window stays its owner's");
        assert_eq!(
            workspace.adopt_window(&slot, "the-intended-occupant"),
            Some(attempt),
            "the spawn the window names adopts it",
        );
        // An adopted window is the spawn's to close; a settler's close
        // refuses it (rule B's state machine).
        assert!(
            workspace.close_window(&slot, attempt, "test").is_none(),
            "a settler cannot close an adopted window",
        );
        let _ = workspace.close_owned_window(&slot, attempt, "test");
    }

    /// **A window that names none belongs to the spawn that mints inside
    /// it.** A fresh worker `/new` mints its id inside the spawn, so the
    /// spawn records its intended id as the window's name as it adopts it,
    /// and no later spawn can take it (rule B).
    #[test]
    fn a_window_that_names_none_takes_the_adopting_spawns_intended_id() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        let slot = SessionSlot::thread("Busytools", "forge", "fresh");
        let attempt =
            workspace.open_replacement(&slot, WindowKind::Respawn).expect("the seat is free");
        assert_eq!(workspace.adopt_window(&slot, "minted-inside"), Some(attempt));
        assert!(
            workspace.successor_is(&slot, attempt, "minted-inside"),
            "the window carries the spawn's intended id",
        );
        assert_eq!(
            workspace.adopt_window(&slot, "a-later-spawn"),
            None,
            "and a later spawn with another id does not take it",
        );
        let _ = workspace.close_owned_window(&slot, attempt, "test");
    }

    fn slack_message_at(ts: &str) -> forge_primitives::slack::SlackMessage {
        forge_primitives::slack::SlackMessage {
            workspace: "acme".to_owned(),
            conversation: "D1".to_owned(),
            conversation_label: "U9".to_owned(),
            ts: ts.to_owned(),
            thread_ts: None,
            user: Some("U9".to_owned()),
            author: None,
            text: "hello".to_owned(),
            parent_user_id: None,
            latest_reply: None,
            edited: None,
            files: Vec::new(),
            deleted: false,
            reaction: None,
        }
    }

    /// **A window failure gives back a routed-then-reheld prompt's claim.**
    /// The domain's by-uuid record is the routed delivery's, which the re-hold
    /// does not carry; releasing only the hold's copy left the sweep holding
    /// its cursor over a message nothing would run (rule A, every settlement
    /// once, #3225 R5).
    #[test]
    fn a_window_failure_releases_the_domains_claim_by_uuid_first() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        let slot = SessionSlot::thread("TestOrg", "forge", "r5-domain");
        let message = slack_message_at("100.000001");
        let (claimed, _) =
            workspace.slack.slack_delivery_claim("forge", Some("r5-domain"), vec![message.clone()]);
        workspace
            .domain_session_for(&slot)
            .unwrap_or_else(|| workspace.register_domain_session(slot.clone(), None))
            .lock()
            .record_slack_claim(
                "slack-1",
                SlackHeldDelivery {
                    project: "forge".to_owned(),
                    team_role: Some("r5-domain".to_owned()),
                    messages: claimed,
                    thread_stamp: ThreadStamp::recording(),
                },
            );
        workspace.settle_held_prompt(&slot, "slack-1", None);

        let (pending, held) =
            workspace.slack.slack_delivery_claim("forge", Some("r5-domain"), vec![message]);
        assert_eq!(pending.len(), 1, "the domain's claim goes back to its sweep");
        assert!(held.is_empty(), "and is not left in flight");
    }

    /// **The hold's own copy is the fallback.** A claim that never reached
    /// the domain is still the hold's to give back (#3225, R5).
    #[test]
    fn a_window_failure_releases_the_holds_own_claim_when_the_domain_has_none() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        let slot = SessionSlot::thread("TestOrg", "forge", "r5-hold");
        let message = slack_message_at("100.000001");
        let (claimed, _) =
            workspace.slack.slack_delivery_claim("forge", Some("r5-hold"), vec![message.clone()]);
        let hold_claim = SlackHeldDelivery {
            project: "forge".to_owned(),
            team_role: Some("r5-hold".to_owned()),
            messages: claimed,
            thread_stamp: ThreadStamp::recording(),
        };
        workspace.settle_held_prompt(&slot, "slack-1", Some(&hold_claim));

        let (pending, held) =
            workspace.slack.slack_delivery_claim("forge", Some("r5-hold"), vec![message]);
        assert_eq!(pending.len(), 1, "the hold's claim goes back to its sweep");
        assert!(held.is_empty(), "and is not left in flight");
    }

    fn swap_request(slot: &SessionSlot, token: Option<Attempt>) -> SwapRequest {
        SwapRequest {
            slot: slot.clone(),
            from: "old-session-id".to_owned(),
            to: "new-session-id".to_owned(),
            token,
            reason: forge_primitives::HandoffReason::Manual,
            fill: None,
            at_percent: 85,
            role: Role::Orchestrator,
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
        let slot = SessionSlot::orchestrator("Busytools", "forge");
        let attempt =
            workspace.open_replacement(&slot, WindowKind::Handoff).expect("the seat is free");

        Arc::clone(&workspace).run_handoff(swap_request(&slot, Some(attempt))).await;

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

    /// **One window per seat.** A second begin is refused while one is open,
    /// so a handoff can never take a seat a swap or a respawn already owns;
    /// closing the window leaves an attempt naming nothing.
    #[test]
    fn a_second_begin_is_refused_while_a_window_is_open() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        let slot = SessionSlot::orchestrator("Busytools", "forge");
        let first =
            workspace.open_replacement(&slot, WindowKind::Handoff).expect("the seat is free");
        assert!(workspace.attempt_is_current(&slot, first), "the opener owns the gate");

        assert!(
            workspace.open_replacement(&slot, WindowKind::Handoff).is_err(),
            "a second begin is refused",
        );
        assert!(workspace.attempt_is_current(&slot, first), "and the opener still owns it");

        let closed = workspace.close_window(&slot, first, "test").expect("the window");
        assert_eq!(closed.kind, WindowKind::Handoff, "the close says what it ended");
        assert!(closed.held.is_empty(), "nothing was held: {:?}", closed.held);
        assert!(!workspace.attempt_is_current(&slot, first), "a closed gate owns nothing");
    }

    /// **One replacement at a time.** A second replacement command while a
    /// respawn window is open is refused, so the first successor's connect
    /// still closes the window it was opened for. Superseding the successor is
    /// what stranded a task-less resume: the first connect matched no id, the
    /// window stayed open and every delivery was held for ever (#3225, C1).
    #[test]
    fn a_second_replacement_between_open_and_connect_is_refused() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        let slot = SessionSlot::orchestrator("Busytools", "forge");
        let first = workspace.begin_respawn(&slot, "first-id").expect("the seat is free");
        // What the first window held stays with it.
        workspace
            .dispatch_workspace_prompt_under(
                &slot,
                "held for the successor".to_owned(),
                crate::protocol::PromptSource::You,
                "held-1",
            )
            .expect("the window holds it");

        assert!(
            workspace.begin_respawn(&slot, "second-id").is_err(),
            "a second replacement is refused, not taken over",
        );
        assert!(workspace.attempt_is_current(&slot, first), "the first window survives");

        // The first successor's connect closes it, with its holds.
        let closed =
            workspace.close_successor(&slot, first, "first-id").expect("the first connect");
        assert_eq!(closed.kind, WindowKind::Respawn);
        assert_eq!(closed.held.len(), 1, "and takes the prompt it kept");
        assert!(!workspace.window_in_progress(&slot), "no window is stranded");
    }

    /// **The window names the id a task-less resume started, and closes only
    /// on that occupant's connect.** A login or logout connect leaves it
    /// open for the successor it waits for (#3225).
    #[test]
    fn a_task_less_resume_window_closes_only_on_its_successor() {
        let (workspace, _rx) = crate::Workspace::testing_stub();
        let slot = SessionSlot::orchestrator("Busytools", "forge");
        let attempt = workspace.begin_respawn(&slot, "resumed-id").expect("the seat is free");

        assert!(
            workspace.close_successor(&slot, attempt, "another-id").is_none(),
            "a different connect closes nothing",
        );
        assert!(workspace.attempt_is_current(&slot, attempt), "the window waits for its successor");

        let closed = workspace
            .close_successor(&slot, attempt, "resumed-id")
            .expect("the successor's connect");
        assert_eq!(closed.kind, WindowKind::Respawn);
        assert!(!workspace.window_in_progress(&slot));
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
        let slot = SessionSlot::orchestrator("Busytools", "forge");
        let attempt =
            workspace.open_replacement(&slot, WindowKind::Handoff).expect("the seat is free");
        let mut build =
            Box::pin(Arc::clone(&workspace).run_handoff(swap_request(&slot, Some(attempt))));

        // Drive the build to its first await: the transcript read.
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(
            matches!(build.as_mut().poll(&mut cx), Poll::Pending),
            "precondition: the build suspended on its read",
        );
        // The seat's window closes and another takes it while the first
        // build is still reading, so the attempt it holds names nothing.
        let _ = workspace.close_window(&slot, attempt, "test");
        let _ = workspace.open_replacement(&slot, WindowKind::Handoff);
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
        let slot = SessionSlot::orchestrator("TestOrg", "forge");

        // No token: the gate was never this build's.
        let (workspace, mut rx) = crate::Workspace::testing_stub();
        Arc::clone(&workspace).run_handoff(swap_request(&slot, None)).await;
        assert_eq!(machine_turns(&mut rx), vec![None], "no token, no machine turn");

        // The seat closed and taken again before the build looks at it.
        let (workspace, mut rx) = crate::Workspace::testing_stub();
        let attempt =
            workspace.open_replacement(&slot, WindowKind::Handoff).expect("the seat is free");
        let _ = workspace.close_window(&slot, attempt, "test");
        let _ = workspace.open_replacement(&slot, WindowKind::Handoff);
        Arc::clone(&workspace).run_handoff(swap_request(&slot, Some(attempt))).await;
        assert_eq!(machine_turns(&mut rx), vec![None], "a seat lost before the build");
    }

    /// **A build whose successor cannot start hands the machine turn back.**
    /// No dispatch intercept means no route for `NewSession`, which is the
    /// failure the begin's own frame would otherwise outlive.
    #[tokio::test]
    async fn a_build_whose_successor_cannot_start_hands_the_machine_turn_back() {
        let (workspace, mut rx) = crate::Workspace::testing_stub();
        let slot = SessionSlot::orchestrator("TestOrg", "forge");
        let attempt =
            workspace.open_replacement(&slot, WindowKind::Handoff).expect("the seat is free");

        Arc::clone(&workspace).run_handoff(swap_request(&slot, Some(attempt))).await;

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
            slot: &SessionSlot::thread("Busytools", "forge", "handoff-cut"),
            from: "missing-session",
            cwd: dir.path(),
            transcript_path: &transcript_path,
            role: Role::Thread { charter_opening: None },
        };
        let ground = ground_truth(dir.path(), &seat).await;
        assert_eq!(ground.sections[0].label, "note", "the failure leads the brief");
        assert!(
            ground.sections[0].lines[0].contains("could not be read"),
            "and says what it is: {:?}",
            ground.sections[0].lines,
        );
        assert!(
            ground.sections[0].lines[0].contains("read set")
                && ground.sections[0].lines[0].contains("cycle counts"),
            "and names the loss this brief actually takes: {:?}",
            ground.sections[0].lines,
        );
        assert!(
            !ground.sections[0].lines[0].contains("files"),
            "the files row is no longer the loss: {:?}",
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
            prompt.find("Invoke the forge-handoff skill").expect("the skill is named")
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
            "the decisions still governing the work, and why",
            "at most five, one line each",
            "what you tried that failed",
            "the exact next action",
            "anchored at the repo root or worktree it starts in",
            "the stable ids that name the work",
            "the commit hash it is pinned to",
            "It must also carry the live state this session started",
            "every live thread it started, by label and slot",
            "every subagent by task and transcript",
            "every running background command or monitor by command and output path",
            "every worktree this session created by path and branch",
            "each with the door that continues or restarts it",
            "The live crons and the open board rows are queried, not printed",
            "PART 1 names the tools",
            "query rather than restating those lists",
            "Do not restate the branch and HEAD you are on, or any PID",
            "PART 1 captures the branch and HEAD at the swap and is authoritative for them",
            "Point at what you recorded instead of retelling it",
            "the memory files by name",
            "Never write a key, token, password or personal data",
        ] {
            assert!(prompt.contains(clause), "the contract drops '{clause}'");
        }
        assert!(
            prompt.contains(&format!(
                "keeps at most {JUDGMENT_CAP} characters of the note as it renders"
            )),
            "the contract names the cap it is cut at, from the constant itself",
        );
        assert!(
            prompt.contains("under 400 words"),
            "the retained word target is the guard against the trim: {prompt}",
        );
        assert!(
            prompt.contains("drops the tail") && prompt.contains("loses them first"),
            "the contract says what the cut costs: {prompt}",
        );
        assert!(
            prompt.contains("The shape above is the primary instruction")
                && prompt.contains("as the guard against the trim"),
            "the shape leads and the number is its guard: {prompt}",
        );
        for heading in ["Now", "Where it stood", "Pointers", "Next", "Done means"] {
            assert!(!prompt.contains(heading), "the contract prescribes '{heading}' again");
        }
    }

    /// **The shipped skill is the maintainer's handoff skill, plus the forge additions.**
    /// Their memory step, their handoff document and their index line are their text
    /// and stay verbatim. The forge additions are the closing section, the
    /// seat split that sends a thread to its own file, and - since the
    /// handoff-shape cut - the note's shape clauses: the bounded decisions
    /// slot, the anchored next action, no restated branch or PID, and the
    /// word target beside the trim.
    #[test]
    fn the_shipped_skill_keeps_the_whole_handoff_procedure() {
        // Pinned on the words, not the wrap: the file is prose.
        let flat = SKILL.split_whitespace().collect::<Vec<_>>().join(" ");
        for (clause, why) in [
            ("## Step 1 - Memory first (REQUIRED, before any handoff text)", "their memory step"),
            (
                "## Where the handoff goes: orchestrator or thread",
                "the seat decides the destination",
            ),
            ("threads/<label>.md` in the same directory", "a thread writes its own file"),
            ("A thread writes no index line", "a thread writes no index line"),
            ("update it in place and delete superseded narration", "in-place updates"),
            (
                "Cross-project patterns or workarounds -> TIL files (`til/`), no need to ask.",
                "TILs",
            ),
            ("Update the memory index (`MEMORY.md`) in the SAME edit", "index in the same edit"),
            ("A learning that exists only in the handoff is not recorded", "memory over handoff"),
            ("The file is `handoff.md` in that directory", "the document they write"),
            (
                "Write the continuation the next session needs, in your own shape",
                "the shape is its author's",
            ),
            ("There is no set of parts or headings to fill in", "no prescribed parts"),
            ("what is done and verified", "the verification clause"),
            ("the board row, PR, branch or session", "in-flight names its id"),
            (
                "the decisions still governing the work, and why - at most five, one line each",
                "the bounded decisions slot",
            ),
            ("what you tried that failed, and what stopped it", "dead ends are named"),
            (
                "the exact next action, anchored: the repo root or worktree it starts in",
                "the next action is anchored",
            ),
            ("the stable ids that name the work", "the ids that name it"),
            ("the commit hash it is pinned to", "the hash is the pin"),
            (
                "Do not restate the branch and HEAD you are on, or any PID",
                "no restated branch, commit or PID",
            ),
            (
                "a PART 1 captured at the swap is authoritative for the branch and HEAD",
                "the caveat says what the capture governs",
            ),
            ("a note over that limit loses them first", "the guard says what the cut costs"),
            ("Redact sensitive information (API keys, passwords, PII).", "redaction"),
            ("SHIPPED / IN FLIGHT / BLOCKED", "the index token"),
            ("## Forge: hand over and exit", "the forge addition"),
            ("Capture the live state", "the live state is captured"),
            (
                "account for what this session started and what it is handing over",
                "the note accounts for what the session started",
            ),
            ("every other live thread, from `agents__list`, by label and slot", "threads"),
            ("a live thread takes `agents__send_message`", "a thread's resume"),
            (
                "a failed one is the orchestrator's to spawn again with `agents__spawn` and \
                 `resume_session: true`, reusing the charter `agents__list` reports",
                "a failed thread's resume",
            ),
            ("a restarting one is already being healed", "a restarting thread's heal"),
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
            (
                "the live crons, from `cron__list` - check the schedule so you know what is \
                 running and point at it",
                "crons are a query",
            ),
            (
                "the open board rows this session owns or is still running, from `tasks__list` \
                 - check the board so you know what is open and point at it",
                "board rows are a query",
            ),
            ("do not restate the list", "the lists are not restated"),
            ("A reserved row is the user's pick", "a reserved row's door"),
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
            ("before the successor waits on any thread the note names", "the liveness check"),
            ("Leave nothing unfinished unrecorded", "unfinished work is named, not dropped"),
            ("the guard against forge's trim is 400 words", "the word target stays as the guard"),
            (
                "keeps at most 5,000 characters of the note as it renders and drops the tail",
                "the cap is stated where the note is written",
            ),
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
        // **The threads are carried in the note; only crons and rows are
        // queries.** A threads bullet deferred to the query contradicts the
        // contract and the study's live-children line.
        assert!(
            !flat.contains("`agents__list` rather than printing them")
                && !flat.contains("successor queries the rest"),
            "the threads bullet defers to a query the note is meant to carry",
        );
        // **The skill's cap and the code's cap are one number.** The asset is
        // prose and cannot interpolate the constant, so the two are pinned
        // together here rather than left to drift.
        assert_eq!(JUDGMENT_CAP, 5_000, "the skill states 5,000 characters");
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
            prompt.contains("Invoke the forge-handoff skill"),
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

    /// **Every shipped skill lands whole.** A fresh config dir gets every
    /// skill with every file the asset carries, byte for byte.
    #[test]
    fn every_shipped_skill_installs_all_its_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let names: Vec<&str> = shipped_skills().iter().map(|skill| skill.name).collect();
        assert_eq!(
            names,
            [
                "forge-handoff",
                "forge-wizard",
                "forge-review-loop",
                "forge-router",
                "forge-orchestrate",
                "forge-thread",
                "forge-build",
                "forge-review",
                "forge-cut-brief",
                "forge-thread-lifecycle",
                "forge-board-sweep",
                "forge-peer-handoff",
                "forge-incident-triage",
                "forge-spec",
                "forge-plan-audit",
                "forge-anchor",
                "forge-land",
                "forge-brainstorming",
                "forge-writing-plans",
                "forge-executing-plans",
                "forge-subagent-driven-development",
                "forge-dispatching-parallel-agents",
                "forge-test-driven-development",
                "forge-systematic-debugging",
                "forge-verification-before-completion",
                "forge-requesting-code-review",
                "forge-receiving-code-review",
                "forge-using-git-worktrees",
                "forge-finishing-a-development-branch",
                "forge-session-diagnosis",
                "forge-skill-authoring",
                "forge-api-review",
                "forge-architecture-review",
                "forge-blast-radius",
                "forge-bug-review",
                "forge-code-refinement",
                "forge-harden",
                "forge-makefile-review",
                "forge-math-review",
                "forge-performance-review",
                "forge-rust-review",
                "forge-safety-critical-patterns",
                "forge-shell-review",
                "forge-test-review",
                "forge-tiered-audit",
                "forge-unified-review",
                "forge-risk-classification",
                "forge-evaluation-framework",
                "forge-supply-chain-advisory",
                "forge-content-sanitization",
                "forge-damage-control",
                "forge-decision-journal",
                "forge-markdown-formatting",
                "forge-progressive-loading",
                "forge-error-patterns",
                "forge-testing-quality-standards",
                "forge-skills-eval",
                "forge-subagent-testing",
                "forge-skill-graph-audit",
                "forge-methodology-curator",
                "forge-modular-skills",
                "forge-design-direction",
                "forge-design-system",
                "forge-ui-build",
                "forge-ux-review",
                "forge-accessibility",
                "forge-touch-and-mobile",
                "forge-drawing-first",
                "forge-design-review",
                "forge-dataviz",
                "forge-mutation-testing",
                "forge-skill-portfolio-review",
                "forge-authentication-patterns",
                "forge-document-conversion",
                "forge-git-platform",
                "forge-loop-optimization",
                "forge-pytest-config",
                "forge-quota-management",
                "forge-sem-integration",
                "forge-service-registry",
                "forge-stewardship",
                "forge-storage-templates",
                "forge-usage-logging",
                "forge-utility",
                "forge-escalation-governance",
                "forge-friction-detector",
                "forge-hook-authoring",
                "forge-hook-scope-guide",
                "forge-hooks-eval",
                "forge-metacognitive-self-mod",
                "forge-plugin-review",
                "forge-rules-eval",
                "forge-brand",
                "forge-slides",
                "forge-banner",
            ],
            "the shipped set is the three pre-existing skills, the fourteen core assets, \
             the fifty-five planned portfolio assets and the twenty-three expansion assets"
        );

        for skill in shipped_skills() {
            assert_eq!(
                install_skill(dir.path(), skill).expect("install"),
                InstallOutcome::Created,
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
            std::fs::read(skill_path(dir.path(), "forge-handoff")).expect("read"),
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
        let handoff = skill_path(dir.path(), "forge-handoff");
        let before = std::fs::metadata(&handoff).expect("stat").modified().expect("mtime");
        for skill in shipped_skills() {
            assert_eq!(
                install_skill(dir.path(), skill).expect("install"),
                InstallOutcome::Unchanged,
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
            install_skill(dir.path(), skill_named("forge-wizard")).expect("install"),
            InstallOutcome::Unchanged,
            "the other skill is untouched",
        );
        assert_eq!(
            install_skill(dir.path(), skill_named("forge-handoff")).expect("install"),
            InstallOutcome::Replaced,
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
            ShippedSkill { name: "forge-wizard", files: WIZARD_FILES, retired: &["old-stage.sh"] };
        install_skill(dir.path(), &retired).expect("install");
        let root = skill_dir(dir.path(), "forge-wizard");
        std::fs::write(root.join("SKILL.md.tmp"), "half a write").expect("temp");
        std::fs::write(root.join("old-stage.sh"), "#!/bin/sh\n").expect("retired");
        std::fs::write(root.join("note.md"), "mine").expect("user file");
        std::fs::write(root.join("someone-else.tmp"), "theirs").expect("foreign temp");
        std::fs::create_dir(root.join("helpers")).expect("user dir");
        std::fs::write(root.join("helpers").join("old-stage.sh"), "keep").expect("inside a dir");

        assert_eq!(
            install_skill(dir.path(), &retired).expect("install"),
            InstallOutcome::Swept,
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
            ShippedSkill { name: "forge-wizard", files: WIZARD_FILES, retired: &["template.sh"] };
        install_skill(dir.path(), &retired).expect("install");
        assert_eq!(
            install_skill(dir.path(), &retired).expect("install"),
            InstallOutcome::Unchanged,
            "a shipped file listed as retired is still not swept",
        );
        assert!(
            skill_dir(dir.path(), "forge-wizard").join("template.sh").exists(),
            "the shipped file is there",
        );
    }

    /// The shipped skills retire nothing today, so an unrecognised file is
    /// not even a change, let alone a removal.
    #[test]
    fn a_shipped_skill_sweeps_nothing_it_did_not_retire() {
        let dir = tempfile::tempdir().expect("tempdir");
        let wizard = skill_named("forge-wizard");
        install_skill(dir.path(), wizard).expect("install");
        let user_file = skill_dir(dir.path(), "forge-wizard").join("old-stage.sh");
        std::fs::write(&user_file, "#!/bin/sh\n").expect("user file");
        assert_eq!(
            install_skill(dir.path(), wizard).expect("install"),
            InstallOutcome::Unchanged,
            "an unknown file is not the skill's to sweep",
        );
        assert!(user_file.exists(), "and it is still there");
    }

    /// A file the asset carries that has gone missing is put back, and the
    /// whole skill reports replaced.
    #[test]
    fn a_deleted_file_comes_back_on_the_next_install() {
        let dir = tempfile::tempdir().expect("tempdir");
        let wizard = skill_named("forge-wizard");
        install_skill(dir.path(), wizard).expect("install");
        let template = skill_dir(dir.path(), "forge-wizard").join("template.sh");
        std::fs::remove_file(&template).expect("delete");
        assert_eq!(install_skill(dir.path(), wizard).expect("install"), InstallOutcome::Replaced);
        assert_eq!(std::fs::read(&template).expect("read"), WIZARD_TEMPLATE.as_bytes());
    }

    /// **A file the asset still carries is not rewritten when a sibling
    /// changes.** A whole-directory rewrite would move this file's mtime and
    /// hand a sync daemon two writes where one was owed.
    #[test]
    fn a_second_install_rewrites_only_the_file_that_differs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let wizard = skill_named("forge-wizard");
        install_skill(dir.path(), wizard).expect("install");
        let root = skill_dir(dir.path(), "forge-wizard");
        let template = root.join("template.sh");
        let before = std::fs::metadata(&template).expect("stat").modified().expect("mtime");
        let skill_md = root.join("SKILL.md");
        let mut bytes = std::fs::read(&skill_md).expect("read");
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        std::fs::write(&skill_md, bytes).expect("edit");
        assert_eq!(install_skill(dir.path(), wizard).expect("install"), InstallOutcome::Replaced);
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
        let skill_md = skill_path(dir.path(), "forge-handoff");
        std::fs::create_dir_all(skill_md.parent().expect("parent")).expect("dir");
        std::fs::write(&skill_md, b"mine").expect("write");
        std::fs::set_permissions(&skill_md, std::fs::Permissions::from_mode(0o000)).expect("mode");
        let result = install_skill(dir.path(), skill_named("forge-handoff"));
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
        let wizard = skill_named("forge-wizard");
        install_skill(dir.path(), wizard).expect("install");
        let root = skill_dir(dir.path(), "forge-wizard");
        let leftover = root.join("SKILL.md.tmp");
        std::fs::write(&leftover, "half a write").expect("temp");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).expect("mode");
        let result = install_skill(dir.path(), wizard);
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).expect("mode");

        assert_eq!(
            result.expect("a failed removal is not an install failure"),
            InstallOutcome::Swept,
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
        let wizard = skill_named("forge-wizard");
        install_skill(dir.path(), wizard).expect("install");
        let root = skill_dir(dir.path(), "forge-wizard");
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
        symlink(outside.path(), skill_dir(dir.path(), "forge-wizard")).expect("symlink");

        let error = install_skill(dir.path(), skill_named("forge-wizard")).expect_err("refused");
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
        assert_eq!(name, "forge-wizard");
        assert_eq!(
            skill_path(Path::new("/tmp/cfg"), name),
            Path::new("/tmp/cfg").join("skills").join("forge-wizard").join("SKILL.md"),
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
            (
                "If the family was withheld from this session, ask your orchestrator",
                "the withheld family",
            ),
            ("If forge has no `[vault]` configured", "the unconfigured vault"),
            ("`ask_secret` in the terminal", "then hidden entry"),
            ("Never ask for a secret in chat", "no secret in chat"),
            ("never embedded in the script", "a found value is not written into the script"),
            ("The answer is a path, never a value", "the vault answers paths, not values"),
            ("never open, cat or print the file yourself", "the never-read-the-file rule"),
            ("`vault__fill`", "the in-place typing path"),
            ("`gh variable`", "the CI destination set"),
            ("`wizards/<slug>.md`", "the stage file a handoff resumes"),
            ("a thread in its own `threads/<label>.md`", "the seat rule in the opening"),
            ("a thread keeps it in its own `threads/<label>.md`", "the seat rule"),
            ("if confirm \"Delete the old webhook?\"", "the confirm idiom"),
            ("the `forge-handoff` skill's", "the handoff pointer, not a copy of it"),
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
        let mut surfaces: Vec<(&str, &str)> = vec![("forge-wizard template", WIZARD_TEMPLATE)];
        for skill in shipped_skills() {
            for (_, contents) in skill.files {
                surfaces.push((skill.name, *contents));
            }
        }
        for (skill, text) in surfaces {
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

    /// **The board sweep leaves a hand-over wait alone.** A thread's hand-over
    /// wait carries no question and is held to the cut's merge or close: the
    /// row is completed at the merge, or canceled with the close's verdict.
    /// A sweep that answered every orchestrator wait would complete the row
    /// early; the sweep states the carve-out and reports the held waits. Its
    /// first read is the whole board, so the waiting rows it settles are in
    /// hand.
    #[test]
    fn the_board_sweep_skill_holds_a_hand_over_wait() {
        let sweep = skill_named("forge-board-sweep");
        let body = sweep
            .files
            .iter()
            .find_map(|(file, contents)| (*file == "SKILL.md").then_some(*contents))
            .expect("the board sweep ships SKILL.md");
        for clause in [
            "except a hand-over wait (a `kind: orchestrator` wait with no question)",
            "leave it waiting; complete the row at the cut's merge, or cancel it with the \
             close's verdict",
            "a completed row with no children and no epic above it is deleted then",
            "hand-over waits held",
        ] {
            assert!(
                body.contains(clause),
                "the board sweep does not carry the hand-over carve-out ({clause}): {body}",
            );
        }
        assert!(
            body.contains(
                "List the board with tasks__list - the default read carries pending, \
                 in-progress, waiting and failed rows"
            ),
            "the sweep's first read carries the waiting rows: {body}",
        );
    }

    /// The `forge-*` compounds the eval runner's guidance check allows
    /// (`GUIDANCE_COMPOUNDS` in `evals/agents/run.py`), because they name the
    /// project rather than an agent type. **Every skill asset that ships in
    /// the tree is a `forge-*` name too** - the three pre-existing bodies and
    /// the ninety-two assets the portfolio registers - and a shipped skill
    /// may name its neighbours; a skill token is not an agent type, so the
    /// surface guard allows the set.
    const GUIDANCE_COMPOUNDS: [&str; 99] = [
        "forge-driven",
        "forge-reserved",
        "forge-sdk",
        "forge-specific",
        "forge-handoff",
        "forge-wizard",
        "forge-review-loop",
        "forge-router",
        "forge-orchestrate",
        "forge-thread",
        "forge-build",
        "forge-review",
        "forge-cut-brief",
        "forge-thread-lifecycle",
        "forge-board-sweep",
        "forge-peer-handoff",
        "forge-incident-triage",
        "forge-spec",
        "forge-plan-audit",
        "forge-anchor",
        "forge-land",
        "forge-accessibility",
        "forge-api-review",
        "forge-architecture-review",
        "forge-authentication-patterns",
        "forge-banner",
        "forge-blast-radius",
        "forge-brainstorming",
        "forge-brand",
        "forge-bug-review",
        "forge-code-refinement",
        "forge-content-sanitization",
        "forge-damage-control",
        "forge-dataviz",
        "forge-decision-journal",
        "forge-design-direction",
        "forge-design-review",
        "forge-design-system",
        "forge-dispatching-parallel-agents",
        "forge-document-conversion",
        "forge-drawing-first",
        "forge-error-patterns",
        "forge-escalation-governance",
        "forge-evaluation-framework",
        "forge-executing-plans",
        "forge-finishing-a-development-branch",
        "forge-friction-detector",
        "forge-git-platform",
        "forge-harden",
        "forge-hook-authoring",
        "forge-hook-scope-guide",
        "forge-hooks-eval",
        "forge-loop-optimization",
        "forge-makefile-review",
        "forge-markdown-formatting",
        "forge-math-review",
        "forge-metacognitive-self-mod",
        "forge-methodology-curator",
        "forge-modular-skills",
        "forge-mutation-testing",
        "forge-performance-review",
        "forge-plugin-review",
        "forge-progressive-loading",
        "forge-pytest-config",
        "forge-quota-management",
        "forge-receiving-code-review",
        "forge-requesting-code-review",
        "forge-risk-classification",
        "forge-rules-eval",
        "forge-rust-review",
        "forge-safety-critical-patterns",
        "forge-sem-integration",
        "forge-service-registry",
        "forge-session-diagnosis",
        "forge-shell-review",
        "forge-skill-authoring",
        "forge-skill-graph-audit",
        "forge-skill-portfolio-review",
        "forge-skills-eval",
        "forge-slides",
        "forge-stewardship",
        "forge-storage-templates",
        "forge-subagent-driven-development",
        "forge-subagent-testing",
        "forge-supply-chain-advisory",
        "forge-systematic-debugging",
        "forge-test-driven-development",
        "forge-test-review",
        "forge-testing-quality-standards",
        "forge-tiered-audit",
        "forge-touch-and-mobile",
        "forge-ui-build",
        "forge-unified-review",
        "forge-usage-logging",
        "forge-using-git-worktrees",
        "forge-utility",
        "forge-ux-review",
        "forge-verification-before-completion",
        "forge-writing-plans",
    ];

    /// The commands forge ships, so a slash reference to one is not foreign.
    const SHIPPED_COMMANDS: [&str; 95] = [
        "forge-handoff",
        "forge-wizard",
        "forge-review-loop",
        "forge-router",
        "forge-orchestrate",
        "forge-thread",
        "forge-build",
        "forge-review",
        "forge-cut-brief",
        "forge-thread-lifecycle",
        "forge-board-sweep",
        "forge-peer-handoff",
        "forge-incident-triage",
        "forge-spec",
        "forge-plan-audit",
        "forge-anchor",
        "forge-land",
        "forge-brainstorming",
        "forge-writing-plans",
        "forge-executing-plans",
        "forge-subagent-driven-development",
        "forge-dispatching-parallel-agents",
        "forge-test-driven-development",
        "forge-systematic-debugging",
        "forge-verification-before-completion",
        "forge-requesting-code-review",
        "forge-receiving-code-review",
        "forge-using-git-worktrees",
        "forge-finishing-a-development-branch",
        "forge-session-diagnosis",
        "forge-skill-authoring",
        "forge-api-review",
        "forge-architecture-review",
        "forge-blast-radius",
        "forge-bug-review",
        "forge-code-refinement",
        "forge-harden",
        "forge-makefile-review",
        "forge-math-review",
        "forge-performance-review",
        "forge-rust-review",
        "forge-safety-critical-patterns",
        "forge-shell-review",
        "forge-test-review",
        "forge-tiered-audit",
        "forge-unified-review",
        "forge-risk-classification",
        "forge-evaluation-framework",
        "forge-supply-chain-advisory",
        "forge-content-sanitization",
        "forge-damage-control",
        "forge-decision-journal",
        "forge-markdown-formatting",
        "forge-progressive-loading",
        "forge-error-patterns",
        "forge-testing-quality-standards",
        "forge-skills-eval",
        "forge-subagent-testing",
        "forge-skill-graph-audit",
        "forge-methodology-curator",
        "forge-modular-skills",
        "forge-design-direction",
        "forge-design-system",
        "forge-ui-build",
        "forge-ux-review",
        "forge-accessibility",
        "forge-touch-and-mobile",
        "forge-drawing-first",
        "forge-design-review",
        "forge-dataviz",
        "forge-mutation-testing",
        "forge-skill-portfolio-review",
        "forge-authentication-patterns",
        "forge-document-conversion",
        "forge-git-platform",
        "forge-loop-optimization",
        "forge-pytest-config",
        "forge-quota-management",
        "forge-sem-integration",
        "forge-service-registry",
        "forge-stewardship",
        "forge-storage-templates",
        "forge-usage-logging",
        "forge-utility",
        "forge-escalation-governance",
        "forge-friction-detector",
        "forge-hook-authoring",
        "forge-hook-scope-guide",
        "forge-hooks-eval",
        "forge-metacognitive-self-mod",
        "forge-plugin-review",
        "forge-rules-eval",
        "forge-brand",
        "forge-slides",
        "forge-banner",
    ];

    /// The first path segments a shipped skill may name. Without these a
    /// `/tmp` in prose reads as a slash command.
    const PATH_ROOTS: [&str; 17] = [
        "tmp", "var", "etc", "usr", "opt", "home", "private", "dev", "proc", "sys", "run", "mnt",
        "srv", "bin", "sbin", "root", "nix",
    ];

    /// Ordinary words the study found in user-scope skill directories. They
    /// are banned only where they read as a skill reference, so a skill may
    /// still say "read the CI logs".
    const ORDINARY_SKILL_WORDS: [&str; 3] = ["logs", "observability", "deep-dive"];

    /// What a shipped surface may not name: an agent type the catalogue does
    /// not ship, a user-scope plugin or skill (by name, by a `plugin:skill`
    /// token or by a foreign `/command` token), or a personal detail from one
    /// machine. The token shapes are checked generically so a name this list
    /// has never heard of still fails.
    /// A token keeps the characters a name, a plugin id or a path is spelled
    /// with, so `pensive:code-reviewer` arrives whole.
    fn surface_tokens(text: &str) -> Vec<&str> {
        text.split(|c: char| {
            !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '/' | '~'))
        })
        .filter(|token| !token.is_empty())
        .collect()
    }

    fn shipped_surface_violations(text: &str) -> Vec<String> {
        let mut violations = Vec::new();
        let shipped: Vec<&str> =
            crate::agents::shipped_agents().iter().map(|agent| agent.name).collect();
        let tokens = surface_tokens(text);
        for token in &tokens {
            // A trailing colon introduces a clause (`forge-land: merge on
            // your press`); the name before it is still the name.
            let token = token.trim_end_matches(':');
            if token.starts_with("forge-")
                && token.len() > "forge-".len()
                && !shipped.contains(&token)
                && !GUIDANCE_COMPOUNDS.contains(&token)
            {
                violations.push(format!("names '{token}', which is not a shipped agent"));
            }
        }
        // **A trailing colon ends a label or a namespace; the name before it
        // is still the name.** Without the trim, `superpowers:` would pass a
        // token-based check that the old contains-based one caught.
        for (name, why) in [
            ("pr-review-loop", "the retired user-scope command"),
            ("superpowers", "a user-scope plugin"),
            ("pensive", "a user-scope plugin"),
            ("pr-review-toolkit", "a user-scope plugin"),
            ("ui-ux-pro-max", "a user-scope plugin"),
            ("claude-night-market", "a user-scope plugin"),
            ("commit-commands", "a user-scope plugin"),
            ("dev-stack", "a project skill"),
            ("audit-claude", "a user-scope command"),
            ("unslop", "a user-scope skill"),
        ] {
            if tokens.iter().any(|token| token.trim_end_matches(':') == name) {
                violations.push(format!("names '{name}' ({why})"));
            }
        }
        for word in ORDINARY_SKILL_WORDS {
            for shape in [format!("skills/{word}"), format!("`{word}` skill")] {
                if text.contains(&shape) {
                    violations.push(format!("names the user-scope skill '{word}' ({shape})"));
                }
            }
        }
        let name_part = |part: &str| {
            !part.is_empty()
                && part.chars().any(|c| c.is_ascii_lowercase())
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
        };
        for token in &tokens {
            if let Some((plugin, skill)) = token.split_once(':')
                && name_part(plugin)
                && name_part(skill)
            {
                violations.push(format!("names the plugin-shaped token '{token}'"));
            }
            if let Some(command) = token.strip_prefix('/')
                && name_part(command)
                && !SHIPPED_COMMANDS.contains(&command)
                && !PATH_ROOTS.contains(&command)
            {
                violations.push(format!("names the command-shaped token '{token}'"));
            }
        }
        for (pattern, why) in [
            ("~/.claude", "a path in one machine's home"),
            ("/Users/", "a path in one machine's home"),
            ("Ved", "one person's name"),
        ] {
            if text.contains(pattern) {
                violations.push(format!("names '{pattern}' ({why})"));
            }
        }
        violations
    }

    /// **The review-loop skill ships to every install, so CI must catch a
    /// roster or environment mistake there without a live dispatch.** Every
    /// `forge-*` token is a shipped agent type, and no user-scope plugin,
    /// command or personal detail appears. The synthetic control trips each
    /// rule once before the clean answer is believed.
    #[test]
    fn the_review_loop_skill_names_only_shipped_agents_and_no_local_environment() {
        assert!(
            REVIEW_LOOP_SKILL.starts_with("---\nname: forge-review-loop\n"),
            "the compiled-in asset is the forge-review-loop skill, not an empty string",
        );
        let violations = shipped_surface_violations(REVIEW_LOOP_SKILL);
        assert!(
            violations.is_empty(),
            "the review-loop skill breaks the shipped-surface rules: {violations:?}",
        );

        // The plugin and command names are deliberately absent from the
        // named list: only the shape checks can catch them.
        let bad = "Review with pr-review-loop and Ved at /Users/x; \
                   other-market:some-reviewer and /some-command; forge-not-an-agent.";
        let mut caught = shipped_surface_violations(bad);
        caught.sort();
        let mut expected = [
            "names 'forge-not-an-agent', which is not a shipped agent",
            "names 'pr-review-loop' (the retired user-scope command)",
            "names the plugin-shaped token 'other-market:some-reviewer'",
            "names the command-shaped token '/some-command'",
            "names '/Users/' (a path in one machine's home)",
            "names 'Ved' (one person's name)",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<String>>();
        expected.sort();
        assert_eq!(
            caught, expected,
            "the control trips each rule exactly once (agent, name, plugin shape, \
             command shape, home path, personal name)",
        );
    }

    /// **The guard is a shipped-surface rule, not a review-loop rule.** Every
    /// skill forge installs must pass it, so a path (`/tmp`), a shipped
    /// command (`/handoff`) or the ordinary word `logs` in prose cannot be
    /// what the check calls a violation.
    #[test]
    fn every_shipped_skill_passes_the_shipped_surface_rules() {
        for skill in shipped_skills() {
            for (file, contents) in skill.files {
                let violations = shipped_surface_violations(contents);
                assert!(
                    violations.is_empty(),
                    "{}/{} breaks the shipped-surface rules: {violations:?}",
                    skill.name,
                    file,
                );
            }
        }
    }

    /// The three skills whose bodies predate the asset contract, and the
    /// tests that own each: `forge-handoff` is pinned by the judgment-prompt
    /// tests, `forge-wizard` whole by `the_wizard_asset_is_whole`, and
    /// `forge-review-loop` clause by clause by the review-loop tests. The
    /// contract below covers the ninety-two registered assets.
    const PRE_EXISTING_SKILLS: [&str; 3] = ["forge-handoff", "forge-wizard", "forge-review-loop"];

    /// The user-scope skill names a shipped asset may not carry, bare or
    /// namespaced. A `forge-` compound is the portfolio's own translated
    /// name, not a reference to one of these.
    const BANNED_USER_SCOPE_NAMES: [&str; 17] = [
        "brainstorming",
        "grilling",
        "writing-plans",
        "test-driven-development",
        "systematic-debugging",
        "using-git-worktrees",
        "subagent-driven-development",
        "dispatching-parallel-agents",
        "verification-before-completion",
        "requesting-code-review",
        "receiving-code-review",
        "mutation-testing",
        "auto-memory",
        "codebase-design",
        "diagnosing-bugs",
        "unslop",
        "writing-for-agents",
    ];

    /// The user-scope skill references in `text` as `(the name, the token)`
    /// pairs. A `forge-` compound is the portfolio's own translated name,
    /// not a reference to one of these, so it is skipped before matching.
    fn banned_user_scope_references(text: &str) -> Vec<(&'static str, String)> {
        let mut references = Vec::new();
        for token in surface_tokens(text) {
            if token.starts_with("forge-") {
                continue;
            }
            let bare = token.trim_start_matches('/');
            for banned in BANNED_USER_SCOPE_NAMES {
                let bare_name = bare == banned
                    || bare
                        .strip_suffix(banned)
                        .is_some_and(|prefix| prefix.ends_with(':') || prefix.ends_with('/'));
                if bare_name {
                    references.push((banned, token.to_owned()));
                }
            }
        }
        references
    }

    /// **A new asset is a skill the model has to choose by its frontmatter
    /// and its neighbours.** The `name:` equals the directory, the
    /// description is non-empty and carries its own `Not for` clause, the
    /// body states a `Not for ` line and a `Board:` line, and it names no
    /// user-scope skill, plugin or URL.
    #[test]
    fn every_new_shipped_skill_has_a_description_and_neighbours() {
        let mut checked = 0;
        for skill in shipped_skills() {
            if PRE_EXISTING_SKILLS.contains(&skill.name) {
                continue;
            }
            checked += 1;
            let body = skill
                .files
                .iter()
                .find_map(|(file, contents)| (*file == "SKILL.md").then_some(*contents))
                .expect("every shipped skill carries SKILL.md");
            let frontmatter = body
                .strip_prefix("---\n")
                .and_then(|rest| rest.find("\n---").map(|end| &rest[..end]))
                .expect("a closed frontmatter block");
            let name = frontmatter
                .lines()
                .find_map(|line| line.strip_prefix("name: "))
                .expect("a frontmatter name");
            assert_eq!(name.trim(), skill.name, "{} names itself in the frontmatter", skill.name);
            let description = frontmatter
                .lines()
                .find_map(|line| line.strip_prefix("description: "))
                .expect("a frontmatter description");
            let description = description.trim().trim_matches('"').trim();
            assert!(!description.is_empty(), "{} carries a description", skill.name);
            assert!(
                description.contains("Not for "),
                "{}'s description carries its Not-for clause",
                skill.name,
            );
            assert!(
                body.lines().any(|line| line.starts_with("Not for ")),
                "{}'s body carries a plain 'Not for ' line",
                skill.name,
            );
            assert!(
                body.lines().any(|line| line.starts_with("Board:")),
                "{}'s body carries a Board: line",
                skill.name,
            );
            assert!(
                surface_tokens(body)
                    .iter()
                    .any(|token| token.starts_with("forge-") && token.len() > "forge-".len()),
                "{} names at least one forge neighbour",
                skill.name,
            );
            assert!(
                !body.contains("http://") && !body.contains("https://"),
                "{} carries no URL",
                skill.name,
            );
            let references = banned_user_scope_references(body);
            assert!(
                references.is_empty(),
                "{} names a user-scope skill: {references:?}",
                skill.name,
            );
        }
        assert_eq!(checked, 92, "the ninety-two registered assets are all checked");
    }

    /// The skill assets that ship in the source tree: the fourteen core
    /// assets this cut registers and the authored portfolio the next batch
    /// installs. A neighbour may name either.
    fn skill_asset_names() -> Vec<String> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/skills");
        std::fs::read_dir(&dir)
            .expect("the skill asset directory")
            .filter_map(|entry| {
                let entry = entry.ok()?;
                if !entry.file_type().ok()?.is_dir() {
                    return None;
                }
                entry.file_name().into_string().ok()
            })
            .collect()
    }

    /// The `forge-*` tokens in `text` that resolve to neither a skill nor an
    /// agent.
    fn unresolved_forge_tokens(text: &str, skills: &[String], agents: &[&str]) -> Vec<String> {
        surface_tokens(text)
            .into_iter()
            // A trailing colon introduces a clause; the name before it is
            // still the name.
            .map(|token| token.trim_end_matches(':'))
            .filter(|token| token.starts_with("forge-") && token.len() > "forge-".len())
            .filter(|token| {
                !skills.iter().any(|skill| skill.as_str() == *token) && !agents.contains(token)
            })
            .map(str::to_owned)
            .collect()
    }

    /// **A neighbour a shipped skill names must exist.** Across all
    /// ninety-five shipped assets, every `forge-*` token resolves to a
    /// shipped skill, a skill asset in the tree, or a shipped agent; a
    /// typo'd neighbour is otherwise invisible until a session reaches for
    /// it. The control proves the rule can fire.
    #[test]
    fn every_skill_neighbour_resolves() {
        let mut skills: Vec<String> =
            shipped_skills().iter().map(|skill| skill.name.to_owned()).collect();
        skills.extend(skill_asset_names());
        let agents: Vec<&str> =
            crate::agents::shipped_agents().iter().map(|agent| agent.name).collect();
        let mut dangling = Vec::new();
        for skill in shipped_skills() {
            for (file, contents) in skill.files {
                for token in unresolved_forge_tokens(contents, &skills, &agents) {
                    dangling.push(format!("{}/{} names '{token}'", skill.name, file));
                }
            }
        }
        assert!(
            dangling.is_empty(),
            "a shipped skill names a neighbour that does not resolve: {dangling:?}",
        );

        let control = format!("{SKILL}\nSee forge-not-a-skill.\n");
        assert_eq!(
            unresolved_forge_tokens(&control, &skills, &agents),
            vec!["forge-not-a-skill".to_owned()],
            "an unresolved neighbour is caught",
        );
    }

    /// **The workflow composition is checked statically, with no live
    /// dispatch and no CLI.** Every `forge-*` token the five composition
    /// assets name resolves to a shipped skill or agent; a directed graph
    /// from those five over every skill body reaches all ninety-five
    /// shipped skills; and no shipped asset names a user-scope skill. Both
    /// controls trip before the clean answer is believed: a name no asset
    /// defines fails resolution, and removing every mention of one leaf
    /// from the composed bodies leaves that leaf unreachable.
    #[test]
    fn every_workflow_named_skill_exists_and_every_shipped_skill_is_reachable() {
        use std::collections::{BTreeMap, BTreeSet, VecDeque};

        /// The skills reachable from the five composition assets: the
        /// composition assets point to every skill they name, and each
        /// reached skill points to every skill its own body names. Agents
        /// are leaves and end a walk.
        fn reachable_from_composition<S: AsRef<str>>(
            bodies: &BTreeMap<&str, S>,
            skills: &[String],
            roots: &[&str],
        ) -> BTreeSet<String> {
            let mut reached: BTreeSet<String> =
                roots.iter().map(|root| (*root).to_owned()).collect();
            let mut queue: VecDeque<String> = roots.iter().map(|root| (*root).to_owned()).collect();
            while let Some(name) = queue.pop_front() {
                let Some(body) = bodies.get(name.as_str()) else {
                    continue;
                };
                for token in surface_tokens(body.as_ref()) {
                    let token = token.trim_end_matches(':');
                    if skills.iter().any(|skill| skill.as_str() == token)
                        && reached.insert(token.to_owned())
                    {
                        queue.push_back(token.to_owned());
                    }
                }
            }
            reached
        }

        const COMPOSITION: [&str; 5] =
            ["forge-router", "forge-orchestrate", "forge-thread", "forge-build", "forge-review"];
        let skills: Vec<String> =
            shipped_skills().iter().map(|skill| skill.name.to_owned()).collect();
        let agents: Vec<&str> =
            crate::agents::shipped_agents().iter().map(|agent| agent.name).collect();
        let bodies: BTreeMap<&str, &str> = shipped_skills()
            .iter()
            .map(|skill| {
                let body = skill
                    .files
                    .iter()
                    .find_map(|(file, contents)| (*file == "SKILL.md").then_some(*contents))
                    .expect("every shipped skill carries SKILL.md");
                (skill.name, body)
            })
            .collect();

        for composition in COMPOSITION {
            let body = bodies.get(composition).copied().expect("a composition asset");
            let dangling = unresolved_forge_tokens(body, &skills, &agents);
            assert!(
                dangling.is_empty(),
                "{composition} names tokens that resolve to no skill or agent: {dangling:?}",
            );
        }

        let reached = reachable_from_composition(&bodies, &skills, &COMPOSITION);
        let unreached: Vec<&str> =
            skills.iter().map(String::as_str).filter(|skill| !reached.contains(*skill)).collect();
        assert!(
            unreached.is_empty(),
            "the workflow composition never reaches these shipped skills: {unreached:?}",
        );

        for skill in shipped_skills() {
            for (file, contents) in skill.files {
                let references = banned_user_scope_references(contents);
                assert!(
                    references.is_empty(),
                    "{}/{} names a user-scope skill: {references:?}",
                    skill.name,
                    file,
                );
            }
        }

        // Control one: a name no asset defines fails the resolver.
        let mut fake = bodies["forge-router"].to_owned();
        fake.push_str("\nSee forge-not-a-skill.\n");
        assert_eq!(
            unresolved_forge_tokens(&fake, &skills, &agents),
            vec!["forge-not-a-skill".to_owned()],
            "a token that resolves to no skill or agent is caught",
        );

        // Control two: removing every mention of one leaf from the composed
        // bodies leaves that leaf unreachable.
        let leaf = "forge-brand";
        let without: BTreeMap<&str, String> =
            bodies.iter().map(|(name, body)| (*name, body.replace(leaf, "the asset"))).collect();
        let reached = reachable_from_composition(&without, &skills, &COMPOSITION);
        assert!(!reached.contains(leaf), "removing every mention of {leaf} leaves it unreachable");
    }

    /// The review loop runs before the push: the reviewed head is a local
    /// commit, reviewers read it from the shared object database, and the
    /// push comes after convergence - exactly the reviewed SHA, under the
    /// project's push policy, with a change after it making the head
    /// unreviewed. Pinned so a revert to the pushed-branch order fails here.
    #[test]
    fn the_review_loop_skill_reviews_before_the_push() {
        for (clause, why) in [
            (
                "A thread runs this loop on its own cut before hand-over. The orchestrator runs \
                 only the anchor track",
                "the loop's moment is the thread's own cut before hand-over",
            ),
            (
                "Reviewers read the local head from the shared object database (`git show \
                 <sha>:<path>`)",
                "reviewers read the local head",
            ),
            (
                "read with `gh pr view <n> --json headRefOid,baseRefOid,headRefName` in the \
                 repo the PR lives in (`gh -R <repo>`), and both are fetched into that \
                 repository (`git -C <repo> fetch`)",
                "the gh read carries the head branch, in the repo the PR lives in",
            ),
            (
                "its base is `git merge-base <head> origin/HEAD`, else `git merge-base <head> \
                 @{upstream}`, else HEAD~1 - the thread records the verdict's rung, since \
                 HEAD~1 turns a multi-commit cut into a one-commit diff and the size gate reads \
                 that diff - and the reviewed diff is `git diff <base>...<head>`. `origin/HEAD` \
                 is the project's integration branch as the project states it; where it \
                 declares another, the orchestrator uses that branch, and a PR in hand names \
                 its `baseRefOid`. The commands run in the thread's worktree for a \
                 thread-authored cut, the orchestrator's own checkout for an orchestrator-authored \
                 one, and any checkout of the repo the PR lives in for a PR in hand",
                "the thread names the rung that fired; the commands' checkout is scoped",
            ),
            ("Nothing is pushed while the loop runs", "the universal order is stated"),
            (
                "where it carries a push-and-merge override - an explicit override the user \
                 recorded in the project's CLAUDE.md or its project memory that lets the \
                 orchestrator push and merge without a per-action ask - the reviewed SHA is \
                 pushed exactly",
                "the push-and-merge class is named, defined and carries the reviewed SHA",
            ),
            (
                "where it carries none, the cut stays local: the orchestrator puts the reviewed \
                 head and its evidence to the user - the cut's board row, or the look door where \
                 the cut has one - and the push waits on that answer",
                "the no-override class puts the reviewed head to the user",
            ),
            (
                "for a feature cut that answer is the one its `verify: user` look takes - the \
                 look is a gate, and one user answer clears it and the push together",
                "the look stays a gate, one user answer clearing it and the push",
            ),
            (
                "For a cut not yet pushed:",
                "the push-policy split is scoped to a cut not yet pushed",
            ),
            (
                "For a PR already in hand, the PR exists and the reviewed SHA is its head, \
                 either way; with an override the forge-anchor leaf pushes the reviewed head \
                 and the clean step updates its body, never opens one, and without one the \
                 user's word gates the merge, not a push; a refusal closes the cut",
                "the PR and its head hold either way, the forge-anchor leaf pushes under an \
                 override",
            ),
            (
                "CI at the reviewed head is the verify step, under the project's push policy",
                "the Verify section is written under the policy",
            ),
            (
                "then the forge-anchor leaf pushes exactly the reviewed SHA and opens the PR \
                 with its body from a file recording that SHA, and the checks are read at that \
                 SHA",
                "the override class pushes the reviewed SHA and reads CI at it",
            ),
            (
                "For a PR already in hand: the PR exists and the reviewed SHA is its head; \
                 with an override the forge-anchor leaf pushes the reviewed head - including \
                 fix commits - to the PR's head branch (`git -C <repo> push origin \
                 <sha>:refs/heads/<headRefName>`), the clean step updates its body, never opens \
                 one, and the checks are read at that SHA; without one the user's word gates \
                 the merge, not a push; a refusal closes the cut",
                "the Verify section carries the PR-in-hand split and its refusal",
            ),
            (
                "The orchestrator pushes exactly the reviewed SHA under the project's push \
                 policy, reads CI at that SHA, anchors the result, puts the deferred findings \
                 to the user and prepares the merge the user presses",
                "the fix owner hands over and the orchestrator pushes under the policy",
            ),
            (
                "For a cut not yet pushed, under the project's push policy, the forge-anchor \
                 leaf pushes exactly that SHA (`git -C <repo> push origin \
                 <sha>:refs/heads/<branch>`) and opens the PR (`gh -R` names the repo, or the \
                 cwd where the checkout is); for a PR already in hand, the forge-anchor leaf \
                 pushes the reviewed head - including fix commits - to its `headRefName` \
                 (`git -C <repo> push origin <sha>:refs/heads/<headRefName>`), updates the body, \
                 never opens one; a working-tree diff is never pushed, so its WIP commit stays \
                 local",
                "the Rounds close carries the three cut classes",
            ),
            (
                "where it carries none, the loop ends clean at the local head and the push, the \
                 PR and CI wait for the user's review or word - the orchestrator puts the \
                 reviewed head and its evidence to the user, the cut's board row or the look door \
                 where the cut has one, and for a feature cut that answer is the one its \
                 `verify: user` look takes - the look is a gate, and one user answer clears \
                 it and the push together",
                "the Verify section states the no-override class and its user round",
            ),
            (
                "The merge condition also carries the project's merge policy as its own docs \
                 state it (its CLAUDE.md, project memory, or README)",
                "the merge policy names project memory, where forge's override lives",
            ),
            (
                "the issue, a commit message or the draft PR body file asserts a verifiable \
                 claim",
                "the claims lens sources the pre-push inputs",
            ),
            (
                "Find the acceptance criteria from the issue or spec text, the draft PR body \
                 file's link, or the branch name",
                "the acceptance criteria are sourced pre-push",
            ),
            (
                "the verifiable claims of the issue, the spec, the commit messages and the \
                 draft PR body file",
                "the spec axis names the pre-push claim sources",
            ),
            (
                "the cap block goes on the cut's row now, and on the PR body when one exists",
                "the cap block lands on the row now, the PR body once it exists",
            ),
            (
                "no changed head is pushed without a new read",
                "a changed head needs a new read before it is pushed",
            ),
            (
                "a commit after the read makes that head unreviewed",
                "a commit after the read, not a push, makes the head unreviewed",
            ),
            (
                "Merge only on a head that has been reviewed and whose gates are green, and \
                 only after asserting the PR head equals the reviewed SHA with CI green at it",
                "the merge asserts the PR head equals the reviewed SHA",
            ),
            (
                "The push carries exactly the reviewed SHA, so the approval stays anchored to \
                 the commit it read",
                "the reviewed-SHA invariant is stated",
            ),
            (
                "Anything that changes after the push makes that head unreviewed, and the loop \
                 re-runs before merge",
                "a change after the push re-runs the loop",
            ),
            (
                "The thread lives until the PR that carries the reviewed head merges, or the \
                 cut closes",
                "one endpoint: the carrying PR's merge or the cut's close",
            ),
            (
                "The thread reproduces every finding its reviewers file, naming the file and \
                 line, the defect, the failure scenario and the fix direction, at every severity \
                 and nit",
                "the thread reproduces its reviewers' findings",
            ),
            (
                "For a thread-authored cut with no PR yet, the branch is the one the thread \
                 reported - by default its `worktree-<label>`, confirmed in the report; an \
                 orchestrator-authored branch is the orchestrator's own; for a PR already in \
                 hand, the branch is its `headRefName`",
                "the branch default is scoped by authorship and by a PR in hand",
            ),
            (
                "The ledger lives on the cut's task row - the board row the orchestrator mints \
                 for the cut",
                "the ledger's row is named, not defined by itself",
            ),
            (
                "The presentation is a short block written on the cut's row now, and in the PR \
                 body or draft body file when one exists",
                "the cap block lands on the row now, the PR body once it exists",
            ),
            (
                "the user's explicit acceptance is recorded in the cut's row now and in the PR \
                 body or draft body file when one exists",
                "an accepted risk lands on the row now, the PR body once it exists",
            ),
            (
                "(`git -C <repo> push origin <sha>:refs/heads/<branch>`)",
                "the push names its repo and its branch",
            ),
            (
                "(`gh -R` names the repo, or the cwd where the checkout is)",
                "the PR opens from the repo and cwd it names",
            ),
            (
                "contested with the anchor quoted; the judge rules it, and if the judge cannot \
                 rule, the orchestrator decides",
                "the thread fixes; the judge rules a dispute, the orchestrator an unrulable one",
            ),
        ] {
            assert!(
                REVIEW_LOOP_SKILL.contains(clause),
                "the forge-review-loop skill does not state the review-before-push order \
                 ({why}): {clause}",
            );
        }
        for retired in [
            "Reviewers read the pushed branch",
            "pushes to the PR head branch",
            "no push follows that read without a new read",
            "a push after the read makes that head unreviewed",
            "a public repo with outside maintainers is the clear case",
            "`git merge-base HEAD @{upstream}`",
        ] {
            assert!(
                !REVIEW_LOOP_SKILL.contains(retired),
                "the retired pushed-branch order must not come back: {retired}",
            );
        }
        assert!(
            !REVIEW_LOOP_SKILL.contains("(forge does)"),
            "the skill never asserts a project's override as present",
        );
        assert!(
            !REVIEW_LOOP_SKILL.contains("never the runner's HEAD"),
            "the base claim drops the contradiction with its own fallback",
        );
    }

    /// The 2026-12-05 sweep promoted the dispatch provenance rules: a
    /// subagent inherits the thread's cwd and its shell cwd resets between
    /// Bash calls, so every command must carry the repo itself; a report
    /// without its repo and head is not a review, and an empty return is
    /// UNRUN rather than clean.
    #[test]
    fn the_review_loop_skill_pins_each_dispatch_to_its_repo() {
        for (clause, why) in [
            (
                "every dispatch names the absolute repo path, and every command carries it - \
                 `git -C <repo>`, `gh -R <repo>`, absolute paths to Read and Grep",
                "the durable repo pin",
            ),
            (
                "a subagent inherits the thread's working directory and its shell cwd resets \
                 between Bash calls, so an opening `cd <absolute repo path>` is a convenience \
                 that pins only the first call",
                "why a one-time cd is not enough",
            ),
            (
                "A report counts only if it names the repo it read, the head SHA and the \
                 commands it ran",
                "the provenance line",
            ),
            (
                "a return that reports no findings without naming the repo is UNRUN, not a \
                 clean pass",
                "an empty or blind return is not a clean pass",
            ),
            ("an empty return is UNRUN, never \"no findings\"", "the UNRUN wording"),
            (
                "UNRUN is an axis that did not review - it returned nothing, timed out or \
                 errored - and is the state the rounds record as **not run**",
                "UNRUN is defined in the skill's own vocabulary",
            ),
        ] {
            assert!(
                REVIEW_LOOP_SKILL.contains(clause),
                "the review-loop skill drops '{clause}' ({why})",
            );
        }
    }

    /// **The loop's own prose is not an issue.** A finding about the draft PR
    /// body, the commit message or the close is settled by rewording that
    /// text; filing it would put the loop's own draft on the tracker as a
    /// defect in the cut.
    #[test]
    fn the_review_loop_skill_settles_its_own_prose() {
        for (clause, why) in [
            (
                "A finding about the draft PR body, the commit message or the close - text the \
                 loop itself authors - is settled by rewording that text",
                "the artifacts the rule covers and the settlement",
            ),
            ("it is never filed as an issue", "the disposition"),
            ("The body is not the cut", "why the out-of-scope bucket does not apply"),
        ] {
            assert!(
                REVIEW_LOOP_SKILL.contains(clause),
                "the review-loop skill drops '{clause}' ({why})",
            );
        }
    }

    /// **The review stage's axis table defers to the selection tables.** A
    /// review-only thread reads forge-review, so its Rust row must not
    /// restate the full family over forge-review-loop's under-50 shortcut.
    #[test]
    fn the_review_skill_defers_the_rust_axis_selection() {
        assert!(
            FORGE_REVIEW.contains("Rust crate: the family's selected axes"),
            "the review skill's Rust row overrides the selection tables",
        );
    }

    /// **An orchestrator-authored cut is fixed by a spawned thread.** The
    /// fix owner is the thread that built the cut, and with no such thread
    /// the orchestrator opens one; an Agent subagent is never the fix owner.
    #[test]
    fn the_review_loop_skill_names_the_orchestrator_fix_owner() {
        assert!(
            REVIEW_LOOP_SKILL.contains(
                "An orchestrator-authored cut's fix owner is a thread spawned with \
                 `agents__spawn`, never an `Agent` subagent",
            ),
            "the review-loop skill does not name the orchestrator's fix-owner thread",
        );
    }

    /// **The review loop dispatches the axes the selection named.** The
    /// Dispatch section must not restate the family as the set to run.
    #[test]
    fn the_review_loop_skill_dispatches_the_selected_axes() {
        assert!(
            REVIEW_LOOP_SKILL.contains("Dispatch the family's selected axes in parallel"),
            "the review-loop skill's dispatch no longer defers to the selection",
        );
    }

    /// **The anchor track is a bounded look, not a round.** It reads the
    /// reviewed SHA once, checks the ledger closed and the deferred list
    /// accounted for, and rules the merge ready - the orchestrator's half of
    /// the loop, which the thread never runs.
    #[test]
    fn the_review_skill_carries_the_anchor_track() {
        assert!(
            REVIEW_LOOP_SKILL.contains("## Anchor track"),
            "the anchor track has its own section",
        );
        for (clause, why) in [
            ("Read the diff once", "the look is one read of the reviewed SHA"),
            ("the deferred list", "the deferred list is part of the anchor"),
            (
                "The orchestrator runs only the anchor track, on the reviewed head the thread \
                 hands over",
                "the anchor track is the orchestrator's half",
            ),
        ] {
            assert!(
                REVIEW_LOOP_SKILL.contains(clause),
                "the forge-review-loop skill drops '{clause}' ({why})",
            );
        }
    }

    /// **A new head after a look does not start another round.** It gets the
    /// orchestrator's fresh bounded read in both surfaces, so an anchor that
    /// finds a fix does not quietly re-open the adversarial loop.
    #[test]
    fn the_anchor_finding_does_not_start_a_round() {
        assert!(
            REVIEW_LOOP_SKILL
                .contains("the new head gets the fresh bounded read, never another round"),
            "the review skill's anchor finding starts no round",
        );
        assert!(
            crate::spawn::DEFAULT_ORCHESTRATOR_CHARTER
                .contains("gets the orchestrator's fresh bounded read, not a new round"),
            "the charter's anchor finding starts no round",
        );
    }

    /// **A shipped skill body stays a procedure a session can hold.** The
    /// bound applies to every asset forge installs, so a skill that grows
    /// past it is split rather than shipped.
    #[test]
    fn every_shipped_skill_body_is_under_500_lines() {
        for skill in shipped_skills() {
            for (file, contents) in skill.files {
                assert!(
                    contents.lines().count() < 500,
                    "{}/{} is {} lines, past the 500-line bound",
                    skill.name,
                    file,
                    contents.lines().count(),
                );
            }
        }
    }

    /// A trailing colon ends a label or a namespace; the name before it is
    /// still the name.
    #[test]
    fn a_user_scope_name_with_a_trailing_colon_is_caught() {
        let caught = shipped_surface_violations("Load superpowers: then continue.");
        assert!(
            caught.iter().any(|violation| violation.contains("'superpowers'")),
            "a trailing colon does not launder the name: {caught:?}",
        );
    }

    /// **The narrowed matcher can be shown to fire, and the compound
    /// allowance to hold.** A rule whose positive case no test can reach is a
    /// rule a later edit deletes with every test still green.
    #[test]
    fn an_ordinary_word_skill_reference_is_caught_and_a_compound_is_not() {
        for text in ["see skills/logs", "the `observability` skill"] {
            let caught = shipped_surface_violations(text);
            assert!(
                !caught.is_empty(),
                "a skill reference made of an ordinary word is still a reference: {text:?}",
            );
        }
        for compound in ["forge-sdk", "forge-driven", "forge-reserved", "forge-specific"] {
            let caught = shipped_surface_violations(compound);
            assert!(
                caught.is_empty(),
                "an allowlisted forge compound is not a plugin: {compound:?} -> {caught:?}",
            );
        }
    }

    /// **The memory roots are wired into the brief's own build.** Passing `&[]`
    /// in `ground_truth` would leave every other test green; this seeds a
    /// real transcript and reads the set that build produces.
    #[tokio::test]
    async fn the_ground_truth_drops_memory_reads_from_the_read_set() {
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
                    "content": [{"type": "tool_use", "id": "t1", "name": "Read",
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
                    "content": [{"type": "tool_use", "id": "t2", "name": "Read",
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
            slot: &SessionSlot::thread("Busytools", "forge", "handoff-cut"),
            from: session,
            cwd: &cwd,
            transcript_path: &transcript,
            role: Role::Thread { charter_opening: None },
        };
        let ground = ground_truth(config, &seat).await;
        assert_eq!(
            ground.reads,
            vec!["src/lib.rs".to_owned()],
            "the project read is the set; the memory the handoff writes is not",
        );
    }

    /// **A headings-only shell is not the note.** A reply carrying nothing but
    /// its own labels is an empty shell; one with any body under them is the
    /// brief.
    #[test]
    fn a_headings_only_reply_is_not_a_note() {
        assert!(!parses_as_note("## Where things stand\n## Next"));
        assert!(parses_as_note("## Next\nfix the parser."));
    }

    /// **A note in the shape the contract asks for is not truncated.** A later
    /// lowering of the cap would cut a note that followed every slot.
    #[test]
    fn a_compliant_note_fits_under_the_cap() {
        // Realistic word lengths: at 7-8 letters a 400-word note is roughly
        // 3,200 characters, so a cap set at the note's own length proves
        // nothing about the headroom a shaped note has.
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

    /// **The memory the handoff writes is not a read the successor is measured
    /// against.** The handoff turn writes the memory itself, so counting its
    /// paths would measure the successor against the handoff's own cost.
    #[test]
    fn the_memory_the_handoff_writes_is_not_a_predecessor_read() {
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
        assert_eq!(
            read_set(&messages, &roots),
            vec!["src/lib.rs".to_owned()],
            "only the project read is in the predecessor's set",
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
