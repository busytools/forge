//! The board: one answer for every derived fact a reader of the task
//! list needs.
//!
//! Worked time, ages, and the five marks (ready, in review, overdue, stale,
//! to close) are derived here from the store, the history and session
//! liveness - never stored. The tools, the chase and the view surface all
//! read THIS answer, so a mark cannot disagree between two surfaces.

use std::collections::HashMap;
use std::time::SystemTime;

use forge_primitives::tasks::{
    LinkKind, Task, TaskId, TaskKind, TaskStatus, TaskTransition, WaitingKind,
};

use crate::SessionSlot;
use crate::workspace::Workspace;

/// The no-estimate no-movement window when `forge.toml` says nothing.
pub const DEFAULT_STALE_SECS: u64 = 4 * 3600;

/// How long a live thread's ended turn may leave a row it owns untouched
/// before the drive names it. A turn ends between steps, so a fresh
/// assignment must not look stalled; a false name costs one look, and the
/// missed one cost 99 minutes.
pub const STALLED_THREAD_SECS: u64 = 10 * 60;

/// A live thread whose turn has ended while a row it owns has not moved:
/// distinct from `unaccounted`'s "holds no row", because this thread does
/// hold one and would otherwise read as progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StalledThread {
    pub label: String,
    pub subject: String,
    pub untouched_secs: u64,
}

/// How many of a row's own transitions a board row carries.
///
/// The newest this many, at a measured ~250 bytes per transition - so a
/// capped row weighs ~5 KiB and a row has to move more than twenty times
/// before anything is withheld. The whole count rides beside the tail in
/// `history_total`, so what the cap withholds is stated rather than silent.
pub const HISTORY_CAP: usize = 20;

/// A duration as the board's words: `3h`, `12m`, `45s`.
pub(crate) fn fmt_secs(secs: u64) -> String {
    if secs >= 3_600 {
        format!("{}h", secs / 3_600)
    } else if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// The derived facts about one row, as the board draws them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct Marks {
    /// Pending with nothing waiting on it and not reserved for the user.
    pub ready: bool,
    /// Has a pull-request link not known to be merged.
    pub in_review: bool,
    /// Is the row past one of its own thresholds? Its worked time is past
    /// its estimate, or it has been waiting past the window. The overrun
    /// asks read the first half only while the row is in progress; the wait
    /// rungs read the mark as a whole.
    pub overdue: bool,
    /// Is anyone actually on this? No touch past the band, or an owner
    /// with no session behind it.
    pub stale: bool,
    /// Every child terminal, its retro run - an epic the orchestrator may close.
    pub to_close: bool,
}

/// One row as the board reads it: the record plus what is derived.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct BoardRow {
    pub task: Task,
    /// The sum of its in_progress intervals, from the history.
    pub worked_secs: u64,
    /// Time since any touch.
    pub updated_secs_ago: u64,
    /// Whether the owner has a session behind it. The `stale` mark folds
    /// this in with the no-movement window, but the chase's death rung
    /// names only the dead holder - a live owner who has not touched the
    /// row is stuck, not gone.
    pub owner_live: bool,
    /// How long the row's current wait has run, measured from the wait's
    /// OWN start (`waiting_on.since`), never from the row's last edit. A
    /// row re-stating the same wait keeps its start, and a row edited
    /// while waiting does not reset its age. `None` when it is not waiting.
    #[serde(default)]
    pub wait_secs: Option<u64>,
    pub marks: Marks,
    /// A parent's children: how many are completed, of how many.
    pub rollup: Option<(usize, usize)>,
    /// A child's parent subject.
    pub parent_subject: Option<String>,
    /// The ids of the live rows waiting on this row, directly (a waiting
    /// dependency row whose blocker set contains this id), sorted. Derived
    /// on read; closed and archived rows carry none.
    #[serde(default)]
    pub blocks: Vec<TaskId>,
    /// The row's own transitions, in time order - the newest
    /// [`HISTORY_CAP`] of them, which is what the detail drawer draws when
    /// it opens. The tail beyond the cap is stated by `history_total` rather
    /// than carried: the walk below already groups the transitions for the
    /// worked time, and carrying the whole trail costs every `board_rows`
    /// caller - every board read and every `tasks__list` - the record's full
    /// weight.
    ///
    /// `default` is backward compatibility with older records, and nothing
    /// more: no server-side pin decodes a `BoardRow`, so nothing in the tree
    /// depends on it - a capture written before the field can still be read
    /// wherever one is.
    #[serde(default)]
    pub history: Vec<TaskTransition>,
    /// How many transitions the row has in all - never fewer than
    /// `history.len()`. The drawer words its `showing the last N of M` from
    /// it, so a capped tail is stated rather than silent.
    #[serde(default)]
    pub history_total: usize,
}

/// What changed on a project's board since the person last looked, one
/// count per line of the window's digest strip.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct BoardDelta {
    /// Rows that changed state.
    pub moved: usize,
    /// Rows that ended.
    pub landed: usize,
    /// Asks whose deadline default ended them.
    pub expired: usize,
    /// Linked pull requests the connector saw merged.
    pub merged: usize,
    /// What `moved` counts, so the line opens onto its rows.
    #[serde(default)]
    pub moved_items: Vec<DeltaItem>,
    /// What `landed` counts.
    #[serde(default)]
    pub landed_items: Vec<DeltaItem>,
    /// What `expired` counts: the asks whose deadline ended them, with
    /// their records, so an expiry is drawn as itself rather than as a
    /// canceled row only.
    #[serde(default)]
    pub expired_items: Vec<DeltaItem>,
    /// What `merged` counts.
    #[serde(default)]
    pub merged_items: Vec<DeltaItem>,
    /// Why the digest's archive half is missing, when it is: **a count the
    /// store could not read is not a zero**, and the strip says so rather
    /// than drawing an absence that reads as fact.
    #[serde(default)]
    pub refused: Option<String>,
}

/// One row behind a digest count, so the line that counts it opens onto
/// what it counts.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct DeltaItem {
    /// The row the item names, when one still exists.
    pub id: Option<String>,
    pub subject: String,
    /// What happened to it, in the board's own words.
    pub word: String,
    pub at: SystemTime,
}

/// One named miss on a project's fleet row.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Miss {
    /// Ready rows and a free thread slot: dispatch is the orchestrator's job.
    StalledQueue,
    /// A live thread holding no row; message it or assign it a row, or despawn it only once the purpose it was spawned for is finished, unless the cut closes - refused or abandoned, which releases its thread even while a PR is open.
    UnaccountedThread(String),
}

/// One wait that is on the person, named for the surface that raises it.
///
/// **The board is the store; this is the read.** A wait on the person is
/// already a row with a `waiting_on` block, and the rail draws this beside the count so
/// the person can see what is being asked without opening the board page.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct AttentionItem {
    /// The task's id: the wait's identity beside `raised_at` (else `at`), so
    /// a re-raise stamps the same item again rather than adding a second
    /// one for the same ask.
    pub task: String,
    /// The seat that raised it, by its session label.
    pub owner: String,
    /// The row's subject, in the row's own words.
    pub subject: String,
    /// The ask's own words, verbatim.
    pub words: String,
    /// When the wait began, stamped as it is raised; a stored row without
    /// one falls back to its creation.
    pub at: SystemTime,
    /// When the orchestrator last re-raised the wait to the person: `None`
    /// (null on the wire) until re-raised. The wait's own age still runs
    /// from `at`.
    #[serde(default)]
    pub raised_at: Option<SystemTime>,
}

/// One project as the fleet page draws it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FleetRow {
    pub project: String,
    pub live_threads: usize,
    /// The project's thread cap, resolved (override or default).
    pub slots: Option<usize>,
    /// Ready unowned rows.
    pub queue: usize,
    /// Rows waiting on the user's decision.
    pub waiting_on_user: usize,
    /// The waits themselves, so the mark beside the count can say what is
    /// being asked without the board page.
    pub attention: Vec<AttentionItem>,
    /// Every row the project holds, which the home's header totals.
    pub rows: usize,
    pub misses: Vec<Miss>,
}

/// The sum of a row's in_progress intervals, from its transitions.
///
/// `mine` is that one row's transitions, in time order. They are grouped and
/// sorted once for the whole board rather than filtered per row: the log is
/// read on every board read and every task write, and scanning it once per row
/// makes each of those O(rows x history).
///
/// `running` is the row's current status. An open in_progress tail counts to
/// `now` only while the row IS in progress: a transition stamped on one clock
/// and applied on another can leave an open tail on a row that is waiting, and
/// counting that tail would charge the wait as worked time.
fn worked_secs(mine: &[&TaskTransition], now: SystemTime, running: bool) -> u64 {
    let mut total = 0u64;
    let mut working_since: Option<SystemTime> = None;
    for transition in mine {
        match (working_since, transition.to) {
            (None, TaskStatus::InProgress) => working_since = Some(transition.at),
            (Some(since), to) if to != TaskStatus::InProgress => {
                total += transition.at.duration_since(since).map_or(0, |d| d.as_secs());
                working_since = None;
            }
            _ => {}
        }
    }
    if let (Some(since), true) = (working_since, running) {
        total += now.duration_since(since).map_or(0, |d| d.as_secs());
    }
    total
}

/// One row's worked time, from the transitions `history` holds for it.
/// A writer that needs the figure without a whole board read (a task move
/// asking whether a restated estimate still covers the work) reads it here.
pub(crate) fn worked_secs_of(task: &Task, history: &[TaskTransition], now: SystemTime) -> u64 {
    let mut mine: Vec<&TaskTransition> =
        history.iter().filter(|step| step.task_id == task.id).collect();
    mine.sort_by_key(|step| step.at);
    worked_secs(&mine, now, task.status == TaskStatus::InProgress)
}

/// The tail of a row's transitions a board row carries: the newest
/// [`HISTORY_CAP`], in time order. `mine` is that one row's transitions,
/// already sorted.
fn capped_history(mine: &[&TaskTransition]) -> Vec<TaskTransition> {
    let start = mine.len().saturating_sub(HISTORY_CAP);
    mine.get(start..).unwrap_or(mine).iter().map(|t| (*t).clone()).collect()
}

fn secs_ago(at: SystemTime, now: SystemTime) -> u64 {
    now.duration_since(at).map_or(0, |d| d.as_secs())
}

/// How long `updated_at` is untouched as of `now`. A stamp ahead of `now`
/// reads as fresh unless the skew is larger than `threshold_secs`, which
/// is a clock step and must not silence the fact.
fn untouched_secs(updated_at: SystemTime, now: SystemTime, threshold_secs: u64) -> u64 {
    now.duration_since(updated_at).map_or_else(
        |err| {
            if err.duration() > std::time::Duration::from_secs(threshold_secs) {
                threshold_secs.saturating_add(1)
            } else {
                0
            }
        },
        |age| age.as_secs(),
    )
}

/// One row's own record, for a row the bulk board does not carry.
///
/// **A closed row's page is derived like a live row's**: its worked time and
/// its history come from the log already on disk, not from placeholders. A
/// terminal row carries no marks, by the board's own rule.
pub fn detail_row(
    task: Task,
    history: &[TaskTransition],
    now: SystemTime,
    owner_live: bool,
) -> BoardRow {
    let mut mine: Vec<&TaskTransition> =
        history.iter().filter(|step| step.task_id == task.id).collect();
    mine.sort_by_key(|step| step.at);
    let worked = worked_secs(&mine, now, task.status == TaskStatus::InProgress);
    let updated_secs_ago = secs_ago(task.updated_at, now);
    BoardRow {
        wait_secs: task.wait_age_secs(now),
        marks: Marks::default(),
        worked_secs: worked,
        updated_secs_ago,
        owner_live,
        rollup: None,
        parent_subject: None,
        blocks: Vec::new(),
        history: capped_history(&mine),
        history_total: mine.len(),
        task,
    }
}

/// The retro marker: a link labelled `retro` on the epic.
fn retro_ran(task: &Task) -> bool {
    task.links.iter().any(|l| l.label.as_deref() == Some("retro"))
}

/// The ask's own words, as the mark and its popover word it.
///
/// A look leads with the sentence the board's card carries, never the row's
/// detail (a gate on a finished cut carries a ledger where the ask is); an
/// ask leads with its request's question; a legacy wait with no request keeps
/// its detail, then the row's, then the subject, then the board's sentence.
fn attention_words(task: &Task) -> String {
    let wait = task.waiting_on.as_ref();
    if wait.is_some_and(|wait| wait.verification) {
        return look_ask(task);
    }
    if let Some(question) = task
        .request
        .as_ref()
        .map(|request| request.question.trim_matches(client_space))
        .filter(|question| !question.is_empty())
    {
        return question.to_owned();
    }
    let said = wait.and_then(|wait| wait.detail.as_deref());
    for words in [said, task.detail.as_deref()] {
        if let Some(words) =
            words.map(|words| words.trim_matches(client_space)).filter(|words| !words.is_empty())
        {
            return words.to_owned();
        }
    }
    let subject = task.subject.trim_matches(client_space);
    if subject.is_empty() {
        // Nothing requires a subject to be non-empty; the board words a
        // detail-less decision the same way rather than drawing a blank.
        "A decision is waiting on you.".to_owned()
    } else {
        subject.to_owned()
    }
}

/// The sentence a look leads with on every person-facing surface, the same
/// one the board's window card composes: approve the row's artifact, or say
/// what to change. The artifact is the first followable PR or path link.
fn look_ask(task: &Task) -> String {
    let looked = look_artifact_label(task).unwrap_or_else(|| {
        let subject = task.subject.trim_matches(client_space);
        if subject.is_empty() { "this row".to_owned() } else { subject.to_owned() }
    });
    format!("Approve {looked} or say what to change")
}

/// The first link the client's `artifactOf` would take as the artifact: kind
/// `pr` or `path`, target trimmed with no whitespace and an http(s) URL with
/// a non-empty host; its label, else its target's last path segment.
fn look_artifact_label(task: &Task) -> Option<String> {
    let link = task.links.iter().find(|link| {
        matches!(link.kind, LinkKind::Pr | LinkKind::Path) && followable(&link.target)
    })?;
    Some(link.label.clone().unwrap_or_else(|| short_target(link.target.as_str())))
}

/// Mirrors the ECMAScript `\s` set and `String.prototype.trim` that the
/// client's ask words and `followable` check use: Rust's
/// `char::is_whitespace` differs at exactly U+0085 (Rust whitespace, not
/// ECMAScript) and U+FEFF (ECMAScript, not Rust).
fn client_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{0085}') || c == '\u{feff}'
}

/// Mirrors `followable` in `client/src/home/view.ts`: trimmed, no
/// whitespace, an http(s) scheme with a non-empty host.
fn followable(target: &str) -> bool {
    let trimmed = target.trim_matches(client_space);
    if trimmed.chars().any(client_space) {
        return false;
    }
    let rest = trimmed
        .get(..8)
        .filter(|scheme| scheme.eq_ignore_ascii_case("https://"))
        .map(|_| &trimmed[8..])
        .or_else(|| {
            trimmed
                .get(..7)
                .filter(|scheme| scheme.eq_ignore_ascii_case("http://"))
                .map(|_| &trimmed[7..])
        });
    let Some(rest) = rest else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty()
}

/// Mirrors `shortTarget` in `client/src/board/view.ts`: the target with
/// trailing slashes stripped, then its last path segment.
fn short_target(target: &str) -> String {
    let trimmed = target.trim_end_matches('/');
    trimmed.rsplit('/').next().map_or_else(|| trimmed.to_owned(), str::to_owned)
}

impl Workspace {
    /// Every live row of `project`, with its derived facts.
    pub fn board_rows(&self, project: &str, now: SystemTime, stale_secs: u64) -> Vec<BoardRow> {
        let tasks = self.tasks_for_project(project);
        let history = {
            let guard = self.db.lock();
            match guard.as_ref() {
                Some(db) => {
                    crate::store::task_history::list_for_project(db, project).unwrap_or_default()
                }
                None => Vec::new(),
            }
        };
        // Every row's own transitions, in time order, from ONE walk of the
        // log: the read below is per row, and the log grows without bound.
        let mut by_task: HashMap<&TaskId, Vec<&TaskTransition>> = HashMap::new();
        for transition in &history {
            by_task.entry(&transition.task_id).or_default().push(transition);
        }
        for mine in by_task.values_mut() {
            mine.sort_by_key(|t| t.at);
        }
        // The hierarchy in one pass: a row's children and its parent's
        // subject are lookups below, not a walk of the whole set per row.
        let mut children_by_parent: HashMap<&TaskId, Vec<&Task>> = HashMap::new();
        let mut subjects_by_id: HashMap<&TaskId, &str> = HashMap::new();
        for task in &tasks {
            subjects_by_id.entry(&task.id).or_insert(task.subject.as_str());
            if let Some(parent) = &task.parent {
                children_by_parent.entry(parent).or_default().push(task);
            }
        }
        let mut blocks_by_blocker: HashMap<&TaskId, Vec<TaskId>> = HashMap::new();
        for task in &tasks {
            if task.status != TaskStatus::Waiting {
                continue;
            }
            let Some(wait) = task.waiting_on.as_ref() else { continue };
            if wait.kind != Some(WaitingKind::Dependency) {
                continue;
            }
            for blocker in &wait.on {
                if *blocker == task.id {
                    continue;
                }
                blocks_by_blocker.entry(blocker).or_default().push(task.id.clone());
            }
        }
        for waiters in blocks_by_blocker.values_mut() {
            waiters.sort();
            waiters.dedup();
        }
        // Liveness is read once per owner, not once per row: the lookup
        // resolves the project and the thread registry, so asking per row
        // made a sweep O(rows x projects) under the same locks.
        let mut liveness: HashMap<(String, String), bool> = HashMap::new();
        tasks
            .iter()
            .map(|task| {
                let mine = by_task.get(&task.id).map_or(&[][..], Vec::as_slice);
                let worked = worked_secs(mine, now, task.status == TaskStatus::InProgress);
                let updated_secs_ago = secs_ago(task.updated_at, now);
                // A wait parked by design is the user's own deferral: its age
                // is not a stall (#2472).
                let parked = task.waiting_on.as_ref().is_some_and(|wait| wait.parked);
                let children = children_by_parent.get(&task.id).map_or(&[][..], Vec::as_slice);
                let children_terminal =
                    !children.is_empty() && children.iter().all(|c| c.status.is_terminal());
                let owner_live = task.owner.as_ref().is_none_or(|owner| {
                    let key = (owner.project().to_owned(), owner.label().to_owned());
                    *liveness.entry(key).or_insert_with(|| self.seat_is_live(owner))
                });
                // Terminal rows carry no marks: they are history, and a mark
                // on one reads as work that still needs someone.
                let marks = if task.status.is_terminal() {
                    Marks::default()
                } else {
                    Marks {
                        ready: task.is_ready(),
                        in_review: task.links.iter().any(|l| {
                            l.kind == LinkKind::Pr && l.state.as_deref() != Some("merged")
                        }),
                        overdue: (task.kind == TaskKind::Finite
                            && task
                                .estimate
                                .as_ref()
                                .is_some_and(|e| e.secs > 0 && worked > e.secs))
                            || (task.status == TaskStatus::Waiting
                                && !parked
                                && task.wait_age_secs(now).is_some_and(|age| age > stale_secs)),
                        // The mark answers "is anyone actually on this?" - a
                        // held row nobody moves, or an owner with no session.
                        // An unowned ready row keeps it too: the chase's
                        // queue-stall signal reads it, and a window that
                        // draws every backlog row as an exception narrows
                        // that on its own side.
                        stale: !parked && (updated_secs_ago > stale_secs || !owner_live),
                        to_close: task.parent.is_none() && children_terminal && retro_ran(task),
                    }
                };
                BoardRow {
                    task: task.clone(),
                    worked_secs: worked,
                    updated_secs_ago,
                    owner_live,
                    wait_secs: task.wait_age_secs(now),
                    marks,
                    rollup: (!children.is_empty()).then(|| {
                        (
                            children.iter().filter(|c| c.status == TaskStatus::Completed).count(),
                            children.len(),
                        )
                    }),
                    parent_subject: task
                        .parent
                        .as_ref()
                        .and_then(|id| subjects_by_id.get(id).map(|subject| (*subject).to_owned())),
                    blocks: if task.status.is_terminal() {
                        Vec::new()
                    } else {
                        blocks_by_blocker.get(&task.id).cloned().unwrap_or_default()
                    },
                    history: capped_history(mine),
                    history_total: mine.len(),
                }
            })
            .collect()
    }

    /// One row per project, for the fleet page.
    pub fn fleet_rows(&self) -> Vec<FleetRow> {
        self.list_projects()
            .into_iter()
            .map(|view| {
                let name = view.name.clone();
                let tasks = self.tasks_for_project(&name);
                let live_threads = self.list_live_threads(&view.key).len();
                let slots = self
                    .config_arc()
                    .projects
                    .iter()
                    .find(|p| p.name == name)
                    .and_then(|p| p.max_threads)
                    .unwrap_or(crate::config::DEFAULT_MAX_THREADS_PER_PROJECT);
                // The queue is the dispatchable slice of the one ready
                // predicate: nothing in the row's way, and nobody holding it.
                let queue = tasks.iter().filter(|t| t.is_ready() && t.owner.is_none()).count();
                let waiting_on_user = tasks
                    .iter()
                    .filter(|t| t.status == TaskStatus::Waiting && crate::tasks::parked_on_user(t))
                    .count();
                // The wait's own start, stamped as the wait is raised:
                // `updated_at` moves on any edit of a waiting row, and a
                // notification keyed on it would fire again for an edit that
                // answered nothing. A row stored before the field existed
                // falls back to its creation, not to that edit.
                let attention = tasks
                    .iter()
                    .filter(|t| t.status == TaskStatus::Waiting && crate::tasks::parked_on_user(t))
                    .map(|t| AttentionItem {
                        task: t.id.as_str().to_owned(),
                        owner: t.owner.as_ref().map_or_else(
                            || "orchestrator".to_owned(),
                            |seat| seat.label().to_owned(),
                        ),
                        subject: t.subject.clone(),
                        words: attention_words(t),
                        at: t
                            .waiting_on
                            .as_ref()
                            .and_then(|wait| wait.since)
                            .unwrap_or(t.created_at),
                        raised_at: t.waiting_on.as_ref().and_then(|wait| wait.raised_at),
                    })
                    .collect();
                // **A failed boot names no task-derived miss.** Both kinds
                // below are read from the in-memory task set, which holds
                // none of the rows on disk when the boot could not read the
                // durable table - so a live thread would be named as holding
                // no row over a board that may be full, and the home would
                // tell a reader to feed or despawn it. The home carries the
                // refusal beside the row instead (#3118's flag; rule 25).
                let mut misses = Vec::new();
                if !self.durable_tasks_unavailable() {
                    if queue > 0 && live_threads < slots {
                        misses.push(Miss::StalledQueue);
                    }
                    misses.extend(self.unaccounted(&name).into_iter().map(Miss::UnaccountedThread));
                }
                FleetRow {
                    project: name,
                    live_threads,
                    slots: Some(slots),
                    queue,
                    waiting_on_user,
                    attention,
                    rows: tasks.len(),
                    misses,
                }
            })
            .collect()
    }

    /// Live threads of `project` holding no open row.
    pub fn unaccounted(&self, project: &str) -> Vec<String> {
        let key =
            self.list_projects().into_iter().find(|view| view.name == project).map(|view| view.key);
        let Some(key) = key else { return Vec::new() };
        let mut open: Vec<String> = self
            .tasks_for_project(project)
            .iter()
            .filter(|t| !t.status.is_terminal())
            .filter_map(|t| t.owner.as_ref().map(|o| o.label().to_owned()))
            .collect();
        open.sort();
        open.dedup();
        let mut labels: Vec<String> = self
            .list_live_threads(&key)
            .into_iter()
            .filter(|entry| !open.contains(&entry.label))
            .map(|entry| entry.label)
            .collect();
        labels.sort();
        labels
    }

    /// The slots of `project`'s threads that will run a row they hold:
    /// spawning, running or restarting. One registry read for a whole pass.
    pub(crate) fn thread_slots_will_run(&self, project: &str) -> Vec<SessionSlot> {
        let key =
            self.list_projects().into_iter().find(|view| view.name == project).map(|view| view.key);
        let Some(key) = key else { return Vec::new() };
        self.list_live_threads(&key)
            .into_iter()
            .filter(|entry| {
                matches!(
                    entry.status,
                    forge_primitives::ThreadLiveness::Spawning
                        | forge_primitives::ThreadLiveness::Running
                        | forge_primitives::ThreadLiveness::Restarting
                )
            })
            .map(|entry| entry.slot)
            .collect()
    }

    /// Live threads of `project` whose turn has ended with a Pending or
    /// InProgress row they own untouched past `threshold_secs`. The join
    /// sits here beside `unaccounted` so the thread-to-row facts share one
    /// home, and the two stay distinct: that one answers "holds no row",
    /// this one "idle with a row that has not moved".
    pub(crate) fn stalled_threads(
        &self,
        project: &str,
        now: SystemTime,
        threshold_secs: u64,
    ) -> Vec<StalledThread> {
        let key =
            self.list_projects().into_iter().find(|view| view.name == project).map(|view| view.key);
        let Some(key) = key else { return Vec::new() };
        let tasks = self.tasks_for_project(project);
        let mut stalled: Vec<StalledThread> = self
            .list_live_threads(&key)
            .into_iter()
            .filter(crate::ThreadEntry::is_live)
            .filter(|entry| {
                self.session_activity(&entry.slot) == forge_primitives::SessionLifecycleState::Idle
            })
            .filter_map(|entry| {
                // The longest-untouched row is the one the orchestrator hears
                // about: a thread with two unmoved rows is one stall, not
                // two facts.
                let (task, untouched) = tasks
                    .iter()
                    .filter(|task| task.owner.as_ref() == Some(&entry.slot))
                    .filter(|task| {
                        matches!(task.status, TaskStatus::Pending | TaskStatus::InProgress)
                    })
                    .filter_map(|task| {
                        let untouched = untouched_secs(task.updated_at, now, threshold_secs);
                        (untouched > threshold_secs).then_some((task, untouched))
                    })
                    .max_by_key(|(_, untouched)| *untouched)?;
                Some(StalledThread {
                    label: entry.label.clone(),
                    subject: task.subject.clone(),
                    untouched_secs: untouched,
                })
            })
            .collect();
        stalled.sort_by(|a, b| a.label.cmp(&b.label));
        stalled
    }

    /// Rows a project has in flight with nobody to move them: Pending or
    /// InProgress, owned by a thread that will not run it - a failed or
    /// absent registry entry - or, in progress, owned by nobody; untouched
    /// past `threshold_secs`, and not reserved for the user, whose pick the
    /// drive leaves. A `Restarting` thread's row stays out: the heal is
    /// resuming it. The board's stale mark draws them; the drive names them
    /// because no thread will move them.
    pub(crate) fn unmoved_rows(
        &self,
        project: &str,
        now: SystemTime,
        threshold_secs: u64,
    ) -> Vec<String> {
        let will_run = self.thread_slots_will_run(project);
        self.tasks_for_project(project)
            .into_iter()
            .filter(|task| matches!(task.status, TaskStatus::Pending | TaskStatus::InProgress))
            .filter(|task| task.reserved.is_none())
            .filter(|task| match task.owner.as_ref() {
                Some(owner) if owner.is_orchestrator() => false,
                Some(owner) => !will_run.contains(owner),
                None => task.status == TaskStatus::InProgress,
            })
            .filter(|task| untouched_secs(task.updated_at, now, threshold_secs) > threshold_secs)
            .map(|task| task.subject.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::SessionSlot;
    use forge_primitives::tasks::{
        Answer, AnswerValue, AskKind, By, Estimate, Evidence, LinkKind, Request, Task, TaskId,
        TaskKind, TaskLink, TaskStatus, TaskTransition, Verify, Waiting, WaitingKind,
    };
    use tempfile::tempdir;

    const PROJECT: &str = "proj";
    const WINDOW: u64 = 4 * 3600;

    fn epoch(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn fixture(dir: &std::path::Path) -> std::sync::Arc<Workspace> {
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.to_owned());
        ws.seed_test_project(PROJECT, "/tmp/tp-board");
        let db = crate::store::Db::open(&dir.join("db.redb")).expect("open db");
        ws.install_db_for_test(db);
        ws
    }

    fn task(id: &str, status: TaskStatus) -> Task {
        Task {
            id: TaskId::from(id),
            project_name: PROJECT.to_owned(),
            subject: format!("subject {id}"),
            active_form: None,
            detail: None,
            status,
            kind: TaskKind::Finite,
            owner: None,
            parent: None,
            waiting_on: None,
            request: None,
            estimate: None,
            cadence: None,
            rank: None,
            verify: None,
            attested: None,
            reserved: None,
            links: Vec::new(),
            evidence: Some(Evidence {
                commit: Some("test-commit".to_owned()),
                repo: None,
                path: None,
                orchestrator_verified: None,
                excerpt: None,
                verified_at: None,
                verified_repo: None,
                problem: None,
            }),
            version: 0,
            archived_at: None,
            created_at: epoch(0),
            updated_at: epoch(0),
        }
    }

    fn named(id: &str, subject: &str, project: &str) -> Task {
        Task {
            subject: subject.to_owned(),
            project_name: project.to_owned(),
            ..task(id, TaskStatus::Pending)
        }
    }

    fn link(kind: LinkKind, label: Option<&str>, target: &str) -> TaskLink {
        TaskLink {
            kind,
            label: label.map(str::to_owned),
            target: target.to_owned(),
            state: None,
            last_check: None,
            added_at: epoch(0),
        }
    }

    fn look_wait() -> Waiting {
        Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: true,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        }
    }

    fn user_wait(detail: Option<&str>) -> Waiting {
        Waiting {
            kind: Some(WaitingKind::User),
            detail: detail.map(str::to_owned),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        }
    }

    fn look_task(id: &str, subject: &str, links: Vec<TaskLink>) -> Task {
        Task {
            subject: subject.to_owned(),
            verify: Some(Verify::User),
            links,
            waiting_on: Some(look_wait()),
            ..task(id, TaskStatus::Waiting)
        }
    }

    fn words_of(ws: &Workspace, id: &str) -> String {
        ws.fleet_rows()
            .into_iter()
            .find(|r| r.project == PROJECT)
            .expect("the project's row")
            .attention
            .into_iter()
            .find(|item| item.task == id)
            .expect("the attention item")
            .words
    }

    fn transition(id: &str, from: TaskStatus, to: TaskStatus, at: u64) -> TaskTransition {
        TaskTransition {
            task_id: TaskId::from(id),
            project_name: PROJECT.to_owned(),
            from: Some(from),
            to,
            at: epoch(at),
            by: By::System,
        }
    }

    fn live_thread(ws: &Workspace, label: &str) {
        let key = ws
            .list_projects()
            .into_iter()
            .find(|view| view.name == PROJECT)
            .expect("seeded project")
            .key
            .clone();
        ws.insert_live_thread(
            &key,
            crate::ThreadEntry {
                label: label.to_owned(),
                charter: "charter".to_owned(),
                slot: SessionSlot::thread("TestOrg", PROJECT, label),
                session_id: None,
                status: forge_primitives::ThreadLiveness::Running,
                spawned_at: epoch(0),
                spawned_by: SessionSlot::orchestrator("TestOrg", PROJECT),
                needs_tag: false,
                is_git_repo_at_spawn: false,
                cwd: None,
                diagnostic: None,
                kick: None,
            },
        );
    }

    fn row<'a>(rows: &'a [BoardRow], id: &str) -> &'a BoardRow {
        rows.iter().find(|row| row.task.id == TaskId::from(id)).expect("the row is on the board")
    }

    /// Two in-progress intervals with a wait between them: only the
    /// intervals count, and the wait is what the estimate is spared.
    #[test]
    fn worked_time_is_the_sum_of_in_progress_intervals() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut running = task("t-1", TaskStatus::InProgress);
        running.estimate = Some(Estimate { words: "1m".to_owned(), secs: 60 });
        running.updated_at = epoch(45);
        ws.seed_test_task(running);
        {
            let db = ws.db.lock();
            crate::store::task_history::append(
                db.as_ref().expect("db"),
                &[
                    transition("t-1", TaskStatus::Pending, TaskStatus::InProgress, 10),
                    transition("t-1", TaskStatus::InProgress, TaskStatus::Waiting, 20),
                    transition("t-1", TaskStatus::Waiting, TaskStatus::InProgress, 30),
                ],
            )
            .expect("history");
        }

        // A second row, whose own intervals sit between the first's: the
        // transitions are grouped once for the whole board, so a grouping that
        // mixed two rows' logs would show up here and nowhere else.
        let mut other = task("t-2", TaskStatus::InProgress);
        other.updated_at = epoch(40);
        ws.seed_test_task(other);
        {
            let db = ws.db.lock();
            crate::store::task_history::append(
                db.as_ref().expect("db"),
                &[transition("t-2", TaskStatus::Pending, TaskStatus::InProgress, 35)],
            )
            .expect("history");
        }

        let rows = ws.board_rows(PROJECT, epoch(45), WINDOW);
        assert_eq!(
            row(&rows, "t-1").worked_secs,
            25,
            "10s in the first interval and 15s into the second; the wait is not worked time",
        );
        assert!(!row(&rows, "t-1").marks.overdue, "25s of a 60s estimate is not overdue");
        assert_eq!(
            row(&rows, "t-2").worked_secs,
            10,
            "the second row is measured from its own transitions, not its neighbour's",
        );
    }

    /// **An open in_progress tail on a row that is not in progress is not
    /// worked time.** A move and a park are stamped on different clocks, so
    /// an in-progress transition can sort last on a row that is waiting;
    /// counting its tail to now would charge the wait as work. The
    /// in-progress control keeps its tail, so the guard reads the status
    /// rather than dropping every tail.
    #[test]
    fn a_waiting_row_does_not_count_an_open_tail_as_worked_time() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(task("t-waiting", TaskStatus::Waiting));
        ws.seed_test_task(task("t-running", TaskStatus::InProgress));
        {
            let db = ws.db.lock();
            let history = db.as_ref().expect("db");
            let moves: Vec<TaskTransition> = ["t-waiting", "t-running"]
                .into_iter()
                .flat_map(|id| {
                    [
                        transition(id, TaskStatus::Pending, TaskStatus::InProgress, 10),
                        transition(id, TaskStatus::InProgress, TaskStatus::Waiting, 25),
                        // Applied after the wait, stamped before it: this is
                        // the inversion, and it sorts last.
                        transition(id, TaskStatus::Waiting, TaskStatus::InProgress, 30),
                    ]
                })
                .collect();
            crate::store::task_history::append(history, &moves).expect("history");
        }

        let rows = ws.board_rows(PROJECT, epoch(100), WINDOW);
        assert_eq!(
            row(&rows, "t-waiting").worked_secs,
            15,
            "the waiting row counts its closed interval only",
        );
        assert_eq!(
            row(&rows, "t-running").worked_secs,
            85,
            "the in-progress row counts the open tail too",
        );
    }

    /// **A closed row's detail counts no open tail on a waiting row.** The
    /// worked time is derived with the row's status on the detail path too,
    /// not only on the board's.
    #[test]
    fn a_detail_row_counts_no_open_tail_on_a_waiting_row() {
        let mut row = task("t-1", TaskStatus::Waiting);
        let moves = [
            transition("t-1", TaskStatus::Pending, TaskStatus::InProgress, 10),
            transition("t-1", TaskStatus::InProgress, TaskStatus::Waiting, 25),
            transition("t-1", TaskStatus::Waiting, TaskStatus::InProgress, 30),
        ];
        let detail = detail_row(row.clone(), &moves, epoch(100), true);
        assert_eq!(detail.worked_secs, 15, "the waiting row counts its closed interval only");
        row.status = TaskStatus::InProgress;
        let detail = detail_row(row, &moves, epoch(100), true);
        assert_eq!(detail.worked_secs, 85, "the in-progress control counts the tail");
    }

    /// A row past the cap carries its newest [`HISTORY_CAP`] transitions with
    /// its true count beside them - and what the row DERIVES still reads the
    /// whole trail: the worked time is measured before the cap bites, so a
    /// cap applied to the walk's own list would lose the earliest interval.
    #[test]
    fn a_row_past_the_cap_carries_its_newest_and_its_true_count() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut running = task("t-1", TaskStatus::Pending);
        running.updated_at = epoch(1_000);
        ws.seed_test_task(running);
        // Thirty moves at ten-second beats, in progress on the even ones and
        // settled on the odd: fifteen ten-second intervals, the first of them
        // outside the newest twenty.
        let moves: Vec<TaskTransition> = (0..30)
            .map(|i| {
                let (from, to) = if i % 2 == 0 {
                    (TaskStatus::Pending, TaskStatus::InProgress)
                } else {
                    (TaskStatus::InProgress, TaskStatus::Pending)
                };
                transition("t-1", from, to, (i + 1) * 10)
            })
            .collect();
        {
            let db = ws.db.lock();
            crate::store::task_history::append(db.as_ref().expect("db"), &moves).expect("history");
        }

        let rows = ws.board_rows(PROJECT, epoch(1_000), WINDOW);
        let row = row(&rows, "t-1");
        assert_eq!(row.history_total, 30, "the count is the row's whole trail");
        assert_eq!(row.history.len(), HISTORY_CAP, "the carry is the newest {HISTORY_CAP}");
        assert_eq!(
            row.history.first().map(|t| t.at),
            Some(epoch(110)),
            "the newest {HISTORY_CAP} start at the eleventh move, not the first",
        );
        assert_eq!(row.worked_secs, 150, "the cap does not change what the row derives");
    }

    /// A row under the cap is untouched: every transition rides, and the
    /// count is the list's own length.
    #[test]
    fn a_short_history_rides_whole() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(task("t-1", TaskStatus::Pending));
        {
            let db = ws.db.lock();
            crate::store::task_history::append(
                db.as_ref().expect("db"),
                &[
                    transition("t-1", TaskStatus::Pending, TaskStatus::InProgress, 10),
                    transition("t-1", TaskStatus::InProgress, TaskStatus::Completed, 20),
                ],
            )
            .expect("history");
        }

        let rows = ws.board_rows(PROJECT, epoch(100), WINDOW);
        let row = row(&rows, "t-1");
        assert_eq!(row.history.len(), 2, "a short trail rides whole");
        assert_eq!(row.history_total, 2, "and its count is the list's own length");
    }

    /// A fresh update does not clear an overrun: the clock is worked
    /// time, not time since the last touch.
    #[test]
    fn an_update_does_not_clear_an_overrun() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut running = task("t-1", TaskStatus::InProgress);
        running.estimate = Some(Estimate { words: "10s".to_owned(), secs: 10 });
        running.updated_at = epoch(100);
        ws.seed_test_task(running);
        {
            let db = ws.db.lock();
            crate::store::task_history::append(
                db.as_ref().expect("db"),
                &[transition("t-1", TaskStatus::Pending, TaskStatus::InProgress, 10)],
            )
            .expect("history");
        }

        let rows = ws.board_rows(PROJECT, epoch(100), WINDOW);
        assert!(
            row(&rows, "t-1").marks.overdue,
            "90s of worked time against a 10s estimate is overdue, however fresh the touch",
        );
    }

    /// A row without a touch for longer than the window reads stale - the
    /// `no_movement` mark folded into it - and staleness is not an
    /// overrun: the two marks answer different questions.
    #[test]
    fn a_row_with_no_movement_reads_stale() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        // Held work: a row nobody owns is backlog, and backlog is not
        // stale - the mark answers whether anyone is on the row.
        live_thread(&ws, "w-1");
        let mut stale_row = task("old", TaskStatus::InProgress);
        stale_row.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-1"));
        stale_row.updated_at = epoch(0);
        let mut fresh_row = task("new", TaskStatus::InProgress);
        fresh_row.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-1"));
        fresh_row.updated_at = epoch(100);
        fresh_row.id = TaskId::from("new");
        ws.seed_test_task(stale_row);
        ws.seed_test_task(fresh_row);

        let now = epoch(WINDOW + 1);
        let rows = ws.board_rows(PROJECT, now, WINDOW);
        assert!(row(&rows, "old").marks.stale, "a day without a touch is no one on it");
        assert!(!row(&rows, "old").marks.overdue, "and it is not called overdue");
        assert!(!row(&rows, "new").marks.stale, "a fresh touch is movement");
    }

    /// A row whose owner has no session behind it reads stale whether or
    /// not it was touched: the mark answers "is anyone actually on
    /// this?", and a dead holder is a no.
    #[test]
    fn a_dead_owner_reads_stale_however_fresh_the_touch() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut dead = task("t-dead", TaskStatus::InProgress);
        dead.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-gone"));
        dead.updated_at = epoch(1_000);
        ws.seed_test_task(dead);
        let mut live = task("t-live", TaskStatus::InProgress);
        live.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-1"));
        live.updated_at = epoch(1_000);
        ws.seed_test_task(live);
        live_thread(&ws, "w-1");

        let rows = ws.board_rows(PROJECT, epoch(1_001), WINDOW);
        assert!(row(&rows, "t-dead").marks.stale, "a dead holder is nobody on the row");
        assert!(!row(&rows, "t-live").marks.stale, "the live control keeps no mark");
    }

    /// The wait's own age is what makes a row overdue, not the row's last
    /// edit: a waiting row that gains a link or is dragged is no fresher a
    /// wait.
    #[test]
    fn a_waiting_row_past_the_window_reads_overdue() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut waiting = task("t-1", TaskStatus::Waiting);
        waiting.updated_at = epoch(WINDOW + 1);
        waiting.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: Some("which shape".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        ws.seed_test_task(waiting);

        let rows = ws.board_rows(PROJECT, epoch(WINDOW + 1), WINDOW);
        assert!(
            row(&rows, "t-1").marks.overdue,
            "the wait's own age is the signal, however fresh the edit",
        );
    }

    /// A wait parked by design is the user's own deferral, so the row
    /// carries neither stalled mark however old it is; un-parking restores
    /// both from its real age (#2472).
    #[test]
    fn a_parked_wait_carries_neither_stalled_mark() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let wait = |parked: bool| Waiting {
            kind: Some(WaitingKind::Resource),
            detail: Some("needs the owner's dashboard".to_owned()),
            on: Vec::new(),
            verification: false,
            parked,
            replan: false,
            question: None,
            since: Some(epoch(0)),
            raised_at: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
        };
        live_thread(&ws, "w-1");
        let mut parked = task("t-parked", TaskStatus::Waiting);
        parked.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-1"));
        parked.waiting_on = Some(wait(true));
        parked.updated_at = epoch(0);
        ws.seed_test_task(parked);
        let mut unsettled = task("t-unparked", TaskStatus::Waiting);
        unsettled.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-1"));
        unsettled.waiting_on = Some(wait(false));
        unsettled.updated_at = epoch(0);
        ws.seed_test_task(unsettled);

        let rows = ws.board_rows(PROJECT, epoch(WINDOW + 1), WINDOW);
        assert!(
            !row(&rows, "t-parked").marks.stale,
            "a parked wait is a deferral, not a row nobody has moved",
        );
        assert!(
            !row(&rows, "t-parked").marks.overdue,
            "and its age is no overrun while it is parked"
        );
        assert!(row(&rows, "t-unparked").marks.stale, "the un-parked control keeps the stale mark");
        assert!(row(&rows, "t-unparked").marks.overdue, "and keeps the overdue mark");

        ws.update_task(PROJECT, &TaskId::from("t-parked"), By::System, |task| {
            if let Some(wait) = task.waiting_on.as_mut() {
                wait.parked = false;
            }
        })
        .expect("no refusal")
        .expect("the row is there");
        let updated_at = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-parked"))
            .expect("the row survived")
            .updated_at;
        let later = updated_at + Duration::from_secs(WINDOW + 1);
        let rows = ws.board_rows(PROJECT, later, WINDOW);
        let marks = row(&rows, "t-parked").marks;
        assert!(marks.stale, "un-parked, its real age is the mark again");
        assert!(marks.overdue, "both marks come back with the park gone");
    }

    /// A terminal row carries no marks at all: completed, failed and
    /// canceled rows are history, and an attention mark on one is what
    /// kept 37 finished October rows looking like work in play.
    #[test]
    fn a_terminal_row_carries_no_marks() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        for (id, status) in [
            ("t-done", TaskStatus::Completed),
            ("t-failed", TaskStatus::Failed),
            ("t-canceled", TaskStatus::Canceled),
        ] {
            let mut ended = task(id, status);
            // Every condition that raises a mark on a live row, set at
            // once: the terminal row still carries none.
            ended.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-gone"));
            ended.estimate = Some(Estimate { words: "1s".to_owned(), secs: 1 });
            ended.links.push(TaskLink {
                kind: LinkKind::Pr,
                label: None,
                target: "https://example.invalid/pull/1".to_owned(),
                state: Some("open".to_owned()),
                last_check: None,
                added_at: epoch(0),
            });
            ended.updated_at = epoch(0);
            ws.seed_test_task(ended);
        }

        let rows = ws.board_rows(PROJECT, epoch(WINDOW + 1), WINDOW);
        for id in ["t-done", "t-failed", "t-canceled"] {
            let marks = row(&rows, id).marks;
            assert_eq!(marks, Marks::default(), "{id} is over; it owes no attention mark");
        }
    }

    /// A standing row is checked on its cadence, never chased for
    /// overrun: worked time past an estimate is not a mistake it can make.
    #[test]
    fn a_standing_row_is_not_overdue_for_worked_time() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut standing = task("t-standing", TaskStatus::InProgress);
        standing.kind = TaskKind::Standing;
        standing.cadence = Estimate::parse("1d");
        standing.estimate = Some(Estimate { words: "1s".to_owned(), secs: 1 });
        standing.updated_at = epoch(1_000);
        ws.seed_test_task(standing);
        {
            let db = ws.db.lock();
            crate::store::task_history::append(
                db.as_ref().expect("db"),
                &[transition("t-standing", TaskStatus::Pending, TaskStatus::InProgress, 10)],
            )
            .expect("history");
        }

        let rows = ws.board_rows(PROJECT, epoch(1_000), WINDOW);
        let row = row(&rows, "t-standing");
        assert!(row.worked_secs > 1, "precondition: the worked time is past the estimate");
        assert!(!row.marks.overdue, "a standing row is never chased for overrun");
    }

    /// The board reads parents and children in one pass and still fills
    /// both facts a row draws: a grandchild's `parent_subject`, and the
    /// epic's rollup over its direct children only.
    #[test]
    fn the_board_fills_the_hierarchy_in_one_read() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(named("epic", "the epic", PROJECT));
        let mut child = named("sub-a", "the child", PROJECT);
        child.parent = Some(TaskId::from("epic"));
        child.status = TaskStatus::Completed;
        ws.seed_test_task(child);
        let mut grandchild = named("sub-a-1", "the grandchild", PROJECT);
        grandchild.parent = Some(TaskId::from("sub-a"));
        ws.seed_test_task(grandchild);

        let rows = ws.board_rows(PROJECT, epoch(10), WINDOW);
        assert_eq!(
            row(&rows, "sub-a-1").parent_subject.as_deref(),
            Some("the child"),
            "a grandchild names its own parent, not the epic above it",
        );
        assert_eq!(row(&rows, "epic").rollup, Some((1, 1)), "the rollup counts direct children");
        assert_eq!(row(&rows, "sub-a-1").rollup, None, "a leaf has no rollup");
    }

    /// A row can be Pending and still not ready. The wait outlives the status
    /// a mover left on it - a `tasks__update` to `pending` does not clear
    /// `waiting_on` - and `claim_task` refuses exactly that row, so a mark
    /// that read the status alone would say ready where the claim says no.
    #[test]
    fn a_pending_row_holding_a_wait_is_not_ready() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut held = task("t-held", TaskStatus::Pending);
        held.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: None,
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(held);
        ws.seed_test_task(task("t-plain", TaskStatus::Pending));

        let rows = ws.board_rows(PROJECT, epoch(10), WINDOW);
        assert!(
            !row(&rows, "t-held").marks.ready,
            "a wait the status does not show still blocks a claim",
        );
        // The control: the mark can say ready, so the assertion above is
        // reading the conjunct rather than a mark that never fires.
        assert!(row(&rows, "t-plain").marks.ready, "the plain row is the one a seeker can take");
    }

    /// A pick reserved for the user is not ready and not in the queue the
    /// fleet counts (#2423/C): no seat can take it, so it is no work the
    /// project is failing to dispatch.
    #[test]
    fn a_reserved_pick_is_not_ready_and_not_in_the_queue() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(Task {
            reserved: Some(forge_primitives::tasks::ReservedBy::User),
            ..task("t-kept", TaskStatus::Pending)
        });
        ws.seed_test_task(task("t-plain", TaskStatus::Pending));

        let rows = ws.board_rows(PROJECT, epoch(10), WINDOW);
        assert!(!row(&rows, "t-kept").marks.ready, "a reserved pick never reads ready");
        assert!(row(&rows, "t-plain").marks.ready, "the plain row is the control");
        let fleet = ws.fleet_rows().into_iter().find(|r| r.project == PROJECT).expect("the row");
        assert_eq!(fleet.queue, 1, "only the plain row is dispatchable, so no stall is owed");
    }

    /// A withdrawn park leaves the waiting-on-you presentation (#2340):
    /// the fleet's count drops and the row reads canceled, its reason on
    /// the record.
    #[test]
    fn a_withdrawn_park_leaves_the_waiting_presentation() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut row = task("t-1", TaskStatus::Pending);
        row.verify = Some(Verify::User);
        ws.seed_test_task(row);
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |t| {
            t.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the row is there");

        let on_you = |ws: &Workspace| {
            ws.fleet_rows()
                .into_iter()
                .find(|r| r.project == PROJECT)
                .expect("the project's row")
                .waiting_on_user
        };
        assert_eq!(on_you(&ws), 1, "precondition: the park presents as waiting on the user");

        let withdrawn = ws
            .update_task(
                PROJECT,
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::orchestrator("TestOrg", PROJECT)),
                |t| {
                    t.status = TaskStatus::Canceled;
                    t.detail = Some("moot".to_owned());
                },
            )
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(withdrawn.status, TaskStatus::Canceled, "the row shows canceled");
        assert_eq!(on_you(&ws), 0, "and it leaves the waiting-on-you presentation");
        assert_eq!(withdrawn.detail.as_deref(), Some("moot"), "its reason travels on the record");
    }

    /// The fleet's count is the same set the chase digests (#2423): a
    /// verification park belongs to the row's own gate, so the shape an
    /// inherited gate left behind is not counted as waiting on the user.
    #[test]
    fn a_verification_park_without_an_own_gate_is_not_counted() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let parked = |id: &str, verify: Option<Verify>| {
            let mut row = task(id, TaskStatus::Waiting);
            row.verify = verify;
            row.waiting_on = Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: None,
                on: Vec::new(),
                verification: true,
                parked: false,
                replan: false,
                question: None,
                due: None,
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
                since: None,
                raised_at: None,
            });
            row
        };
        ws.seed_test_task(parked("t-own", Some(Verify::User)));
        ws.seed_test_task(parked("t-inherited", None));

        let on_you = ws
            .fleet_rows()
            .into_iter()
            .find(|r| r.project == PROJECT)
            .expect("the project's row")
            .waiting_on_user;
        assert_eq!(on_you, 1, "the own-gate park counts; the inherited shape does not");
    }

    /// A project's fleet row carries the waits it counts, named for the
    /// surface that raises them (#2756): the row, its seat, its subject, the
    /// ask's own words, and when it began. A resource wait is counted by
    /// neither.
    #[test]
    fn a_fleet_row_carries_the_waits_it_counts() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut decision = task("t-decision", TaskStatus::Waiting);
        decision.subject = "ship the parser".to_owned();
        decision.updated_at = epoch(1_700_000_500);
        decision.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-1"));
        decision.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: Some("sign this off".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(1_700_000_000)),
            raised_at: None,
        });
        ws.seed_test_task(decision);
        let mut resource = task("t-resource", TaskStatus::Waiting);
        resource.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Resource),
            detail: Some("a CI run".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(resource);

        let row =
            ws.fleet_rows().into_iter().find(|r| r.project == PROJECT).expect("the project's row");
        assert_eq!(row.waiting_on_user, 1, "only the decision wait is on the user");
        assert_eq!(row.attention.len(), 1, "and only it is carried");
        let item = &row.attention[0];
        assert_eq!(item.task, "t-decision", "the row's own id");
        assert_eq!(item.owner, "w-1", "the seat that raised it");
        assert_eq!(item.subject, "ship the parser", "the row's subject");
        assert_eq!(item.words, "sign this off", "the ask's own words");
        assert_eq!(item.at, epoch(1_700_000_000), "the moment the wait began");
    }

    /// **The wait is dated from its own start, not the row's last edit.** A
    /// waiting row that gains a link, is parked or is dragged moves
    /// `updated_at`, and a notification keyed on that fires again for an edit
    /// that answered nothing.
    #[test]
    fn a_wait_is_dated_from_its_own_start_not_its_last_edit() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut decision = task("t-decision", TaskStatus::Waiting);
        decision.updated_at = epoch(1_700_000_500);
        decision.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: Some("sign this off".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(1_700_000_000)),
            raised_at: None,
        });
        ws.seed_test_task(decision);

        let row =
            ws.fleet_rows().into_iter().find(|r| r.project == PROJECT).expect("the project's row");
        assert_eq!(
            row.attention[0].at,
            epoch(1_700_000_000),
            "the wait's own start, not the edit that moved the row",
        );
    }

    /// **A wait stored before the field existed reads as its creation.** The
    /// fallback is `created_at`, never `updated_at`: a row edited after it
    /// began must not re-notify.
    #[test]
    fn a_wait_with_no_stamp_falls_back_to_its_creation() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut decision = task("t-decision", TaskStatus::Waiting);
        decision.created_at = epoch(1_700_000_000);
        decision.updated_at = epoch(1_700_000_500);
        decision.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: Some("sign this off".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(decision);

        let row =
            ws.fleet_rows().into_iter().find(|r| r.project == PROJECT).expect("the project's row");
        assert_eq!(row.attention[0].at, epoch(1_700_000_000), "the row's creation, not its edit");
    }

    /// **A re-raise rides the attention item beside the wait's start.** The
    /// wait began once and may be raised again many times: `at` stays the
    /// start (`wait.since`), `raised_at` carries the orchestrator's last
    /// raise, and both are absent as `None` until raised.
    #[test]
    fn a_wait_carries_its_raised_stamp_beside_its_start() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());

        let mut raised = task("t-raised", TaskStatus::Waiting);
        raised.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: Some("sign this off".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(1_700_000_000)),
            raised_at: Some(epoch(1_700_000_700)),
        });
        ws.seed_test_task(raised);

        let mut fresh = task("t-fresh", TaskStatus::Waiting);
        fresh.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: Some("never raised".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(1_700_000_000)),
            raised_at: None,
        });
        ws.seed_test_task(fresh);

        let row =
            ws.fleet_rows().into_iter().find(|r| r.project == PROJECT).expect("the project's row");
        let item =
            |id: &str| row.attention.iter().find(|item| item.task == id).expect("the item").clone();
        let trimmed = item("t-raised");
        assert_eq!(trimmed.at, epoch(1_700_000_000), "the wait's start stays `at`");
        assert_eq!(
            trimmed.raised_at,
            Some(epoch(1_700_000_700)),
            "the last raise rides beside it as `raised_at`",
        );
        assert_eq!(item("t-fresh").raised_at, None, "a wait never raised carries no stamp");
    }

    /// **A wait with no words still says something.** A verification park and
    /// a detail-less decision wait would otherwise draw a blank line and
    /// notify with an empty body; the row's detail, the look's approve
    /// sentence and the subject are each a truer answer than nothing.
    #[test]
    fn a_wait_without_words_falls_back_to_the_row() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());

        let mut blank = task("t-blank", TaskStatus::Waiting);
        blank.detail = Some("the plan is in the row".to_owned());
        blank.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: Some("   ".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(blank);

        let mut look = task("t-look", TaskStatus::Waiting);
        look.verify = Some(Verify::User);
        look.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: true,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(look);

        let mut bare = task("t-bare", TaskStatus::Waiting);
        bare.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(bare);

        // Nothing requires a subject to be non-empty: a blank one still has
        // words rather than an empty notification body.
        let mut nameless = task("t-nameless", TaskStatus::Waiting);
        nameless.subject = "   ".to_owned();
        nameless.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(nameless);

        let row =
            ws.fleet_rows().into_iter().find(|r| r.project == PROJECT).expect("the project's row");
        let words = |task: &str| {
            row.attention.iter().find(|item| item.task == task).expect("the item").words.clone()
        };
        assert_eq!(words("t-blank"), "the plan is in the row", "a blank detail takes the row's");
        assert_eq!(
            words("t-look"),
            "Approve subject t-look or say what to change",
            "a verification park leads with the look's approve sentence",
        );
        assert_eq!(
            words("t-nameless"),
            "A decision is waiting on you.",
            "a blank subject still words the ask"
        );
        assert_eq!(words("t-bare"), "subject t-bare", "nothing anywhere takes the subject");
    }

    /// The look's ask names the first followable PR or path link's label:
    /// the artifact the reader can reach in one press, never the row detail
    /// (a gate on a finished cut carries a ledger there).
    #[test]
    fn a_look_words_name_the_first_followable_link_label() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut look = look_task(
            "t-look",
            "task board waits",
            vec![
                link(LinkKind::Issue, Some("issue #7"), "https://example.test/issues/7"),
                link(
                    LinkKind::Pr,
                    Some("PR #3475"),
                    "https://github.com/busytools/forge/pull/3475",
                ),
            ],
        );
        look.detail = Some("the whole ledger".to_owned());
        ws.seed_test_task(look);
        let words = words_of(&ws, "t-look");
        assert_eq!(words, "Approve PR #3475 or say what to change");
        assert!(!words.contains("ledger"), "the look never words with the row detail");
    }

    #[test]
    fn a_look_words_use_the_targets_last_segment_when_unlabelled() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(look_task(
            "t-url",
            "board mock",
            vec![link(LinkKind::Path, None, "https://example.test/mocks/board.html")],
        ));
        ws.seed_test_task(look_task(
            "t-trailing",
            "board mock",
            vec![link(LinkKind::Path, None, "https://example.test/mocks/board.html/")],
        ));
        assert_eq!(
            words_of(&ws, "t-url"),
            "Approve board.html or say what to change",
            "an unlabelled path link words with its last segment",
        );
        assert_eq!(
            words_of(&ws, "t-trailing"),
            "Approve board.html or say what to change",
            "trailing slashes are stripped before the last segment is taken",
        );
    }

    #[test]
    fn a_look_words_skip_unfollowable_links_and_fall_back_to_the_subject() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(look_task(
            "t-file",
            "board mock",
            vec![link(LinkKind::Path, Some("mock"), "file:///tmp/mock.html")],
        ));
        ws.seed_test_task(look_task(
            "t-empty-host",
            "board mock",
            vec![link(LinkKind::Path, Some("bare"), "https://")],
        ));
        ws.seed_test_task(look_task(
            "t-spaced",
            "board mock",
            vec![link(LinkKind::Path, Some("spaced"), "https://example.test/a b.html")],
        ));
        for id in ["t-file", "t-empty-host", "t-spaced"] {
            assert_eq!(
                words_of(&ws, id),
                "Approve board mock or say what to change",
                "{id} is not followable, so the look words with the subject",
            );
        }
    }

    #[test]
    fn a_look_never_words_with_the_row_detail() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut look = look_task("t-look", "vault cache", Vec::new());
        look.detail = Some("the whole ledger".to_owned());
        ws.seed_test_task(look);
        let words = words_of(&ws, "t-look");
        assert_eq!(words, "Approve vault cache or say what to change");
        assert!(!words.contains("ledger"), "the row detail is never the look's ask");
    }

    #[test]
    fn an_ask_words_the_request_question_before_any_detail() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut ask = task("t-ask", TaskStatus::Waiting);
        ask.detail = Some("row detail".to_owned());
        ask.waiting_on = Some(user_wait(Some("why it needs you")));
        ask.request = Some(Request {
            kind: AskKind::Decision,
            question: "Open them?".to_owned(),
            options: vec!["Open them".to_owned(), "Not now".to_owned()],
            class: None,
            answer: None,
        });
        ws.seed_test_task(ask);
        assert_eq!(
            words_of(&ws, "t-ask"),
            "Open them?",
            "an ask leads with its request's question, not the wait's why or the row detail",
        );
    }

    #[test]
    fn a_wait_with_no_request_keeps_detail_then_subject() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());

        let mut legacy = task("t-legacy", TaskStatus::Waiting);
        legacy.waiting_on = Some(user_wait(Some("sign this off")));
        ws.seed_test_task(legacy);

        let mut row_detail = task("t-row-detail", TaskStatus::Waiting);
        row_detail.waiting_on = Some(user_wait(None));
        row_detail.detail = Some("row detail".to_owned());
        ws.seed_test_task(row_detail);

        let mut blank = task("t-blank", TaskStatus::Waiting);
        blank.subject = String::new();
        blank.waiting_on = Some(user_wait(None));
        ws.seed_test_task(blank);

        assert_eq!(
            words_of(&ws, "t-legacy"),
            "sign this off",
            "a legacy wait keeps its own detail first",
        );
        assert_eq!(
            words_of(&ws, "t-row-detail"),
            "row detail",
            "a wait with no detail takes the row's",
        );
        assert_eq!(
            words_of(&ws, "t-blank"),
            "A decision is waiting on you.",
            "and a blank subject still words the ask",
        );
    }

    /// **The ask words match the client's shared fixture table.** The client
    /// (`waitAsk` in `client/src/board/view.ts`) asserts the identical rows;
    /// the look sentence and word order cannot drift between the home mark
    /// and the board strip.
    #[test]
    fn attention_words_agree_with_the_client_fixture_table() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());

        let mut look_pr = look_task(
            "look-pr",
            "task board waits",
            vec![link(
                LinkKind::Pr,
                Some("PR #3475"),
                "https://github.com/busytools/forge/pull/3475",
            )],
        );
        look_pr.detail = Some("the whole ledger".to_owned());
        ws.seed_test_task(look_pr);

        ws.seed_test_task(look_task(
            "look-url",
            "board mock",
            vec![link(LinkKind::Path, None, "https://example.test/mocks/board.html")],
        ));
        ws.seed_test_task(look_task(
            "look-unfollowable",
            "board mock",
            vec![link(LinkKind::Path, Some("mock"), "file:///tmp/mock.html")],
        ));
        let mut look_feff = look_task(
            "look-feff-target",
            "board mock",
            vec![link(LinkKind::Path, None, "https://example.test/a\u{feff}.md")],
        );
        look_feff.detail = Some("ledger".to_owned());
        ws.seed_test_task(look_feff);
        let mut look_nel = look_task(
            "look-nel-target",
            "board mock",
            vec![link(LinkKind::Path, None, "https://example.test/a\u{0085}.md")],
        );
        look_nel.detail = Some("ledger".to_owned());
        ws.seed_test_task(look_nel);
        let mut look_padded = look_task("look-padded-subject", "  board mock  ", Vec::new());
        look_padded.detail = Some("ledger".to_owned());
        ws.seed_test_task(look_padded);
        let mut look_blank = look_task("look-blank-subject", "", Vec::new());
        look_blank.detail = Some("ledger".to_owned());
        ws.seed_test_task(look_blank);
        ws.seed_test_task(look_task(
            "look-https-upper",
            "board mock",
            vec![link(LinkKind::Path, None, "HTTPS://example.test/mocks/case.html")],
        ));
        ws.seed_test_task(look_task(
            "look-first-wins",
            "board mock",
            vec![
                link(LinkKind::Pr, Some("first"), "https://a.test/one.html"),
                link(LinkKind::Path, Some("second"), "https://b.test/two.html"),
            ],
        ));
        let mut look_no_links = look_task("look-no-links", "vault cache", Vec::new());
        look_no_links.detail = Some("the whole ledger".to_owned());
        ws.seed_test_task(look_no_links);

        let mut ask_question = task("ask-question", TaskStatus::Waiting);
        ask_question.subject = "the row subject".to_owned();
        ask_question.detail = Some("row detail".to_owned());
        ask_question.waiting_on = Some(user_wait(Some("why it needs you")));
        ask_question.request = Some(Request {
            kind: AskKind::Decision,
            question: "Open them?".to_owned(),
            options: vec!["Open them".to_owned(), "Not now".to_owned()],
            class: None,
            answer: None,
        });
        ws.seed_test_task(ask_question);

        let mut legacy_detail = task("legacy-detail", TaskStatus::Waiting);
        legacy_detail.subject = "the row subject".to_owned();
        legacy_detail.waiting_on = Some(user_wait(Some("sign this off")));
        ws.seed_test_task(legacy_detail);

        let mut legacy_row_detail = task("legacy-row-detail", TaskStatus::Waiting);
        legacy_row_detail.subject = "the row subject".to_owned();
        legacy_row_detail.detail = Some("row detail".to_owned());
        legacy_row_detail.waiting_on = Some(user_wait(None));
        ws.seed_test_task(legacy_row_detail);

        let mut blank_subject = task("blank-subject", TaskStatus::Waiting);
        blank_subject.subject = String::new();
        blank_subject.waiting_on = Some(user_wait(None));
        ws.seed_test_task(blank_subject);

        let mut subject_only = task("subject-only", TaskStatus::Waiting);
        subject_only.subject = "the parser".to_owned();
        subject_only.waiting_on = Some(user_wait(None));
        ws.seed_test_task(subject_only);

        let mut subject_only_feff = task("subject-only-feff", TaskStatus::Waiting);
        subject_only_feff.subject = "\u{feff}the parser\u{feff}".to_owned();
        subject_only_feff.waiting_on = Some(user_wait(None));
        ws.seed_test_task(subject_only_feff);

        let mut subject_only_nel = task("subject-only-nel", TaskStatus::Waiting);
        subject_only_nel.subject = "\u{0085}the parser\u{0085}".to_owned();
        subject_only_nel.waiting_on = Some(user_wait(None));
        ws.seed_test_task(subject_only_nel);

        let mut look_feff_subject =
            look_task("look-feff-subject", "\u{feff}board mock\u{feff}", Vec::new());
        look_feff_subject.detail = Some("ledger".to_owned());
        ws.seed_test_task(look_feff_subject);
        let mut look_nel_subject =
            look_task("look-nel-subject", "\u{0085}board mock\u{0085}", Vec::new());
        look_nel_subject.detail = Some("ledger".to_owned());
        ws.seed_test_task(look_nel_subject);

        let mut ask_feff_question = task("ask-feff-question", TaskStatus::Waiting);
        ask_feff_question.subject = "the row subject".to_owned();
        ask_feff_question.detail = Some("row detail".to_owned());
        ask_feff_question.waiting_on = Some(user_wait(Some("why it needs you")));
        ask_feff_question.request = Some(Request {
            kind: AskKind::Decision,
            question: "\u{feff}Open them?\u{feff}".to_owned(),
            options: Vec::new(),
            class: None,
            answer: None,
        });
        ws.seed_test_task(ask_feff_question);

        let mut ask_nel_question = task("ask-nel-question", TaskStatus::Waiting);
        ask_nel_question.subject = "the row subject".to_owned();
        ask_nel_question.detail = Some("row detail".to_owned());
        ask_nel_question.waiting_on = Some(user_wait(Some("why it needs you")));
        ask_nel_question.request = Some(Request {
            kind: AskKind::Decision,
            question: "\u{0085}Open them?\u{0085}".to_owned(),
            options: Vec::new(),
            class: None,
            answer: None,
        });
        ws.seed_test_task(ask_nel_question);

        let mut legacy_detail_feff = task("legacy-detail-feff", TaskStatus::Waiting);
        legacy_detail_feff.subject = "the row subject".to_owned();
        legacy_detail_feff.waiting_on = Some(user_wait(Some("\u{feff}sign this off\u{feff}")));
        ws.seed_test_task(legacy_detail_feff);

        let mut legacy_detail_nel = task("legacy-detail-nel", TaskStatus::Waiting);
        legacy_detail_nel.subject = "the row subject".to_owned();
        legacy_detail_nel.waiting_on = Some(user_wait(Some("\u{0085}sign this off\u{0085}")));
        ws.seed_test_task(legacy_detail_nel);

        let mut legacy_row_detail_feff = task("legacy-row-detail-feff", TaskStatus::Waiting);
        legacy_row_detail_feff.subject = "the row subject".to_owned();
        legacy_row_detail_feff.detail = Some("\u{feff}row detail\u{feff}".to_owned());
        legacy_row_detail_feff.waiting_on = Some(user_wait(None));
        ws.seed_test_task(legacy_row_detail_feff);

        let mut legacy_row_detail_nel = task("legacy-row-detail-nel", TaskStatus::Waiting);
        legacy_row_detail_nel.subject = "the row subject".to_owned();
        legacy_row_detail_nel.detail = Some("\u{0085}row detail\u{0085}".to_owned());
        legacy_row_detail_nel.waiting_on = Some(user_wait(None));
        ws.seed_test_task(legacy_row_detail_nel);

        let mut look_retained_request = look_task(
            "look-retained-request",
            "board mock",
            vec![link(
                LinkKind::Pr,
                Some("PR #3475"),
                "https://github.com/busytools/forge/pull/3475",
            )],
        );
        look_retained_request.detail = Some("ledger".to_owned());
        look_retained_request.request = Some(Request {
            kind: AskKind::Decision,
            question: "Ship the mock?".to_owned(),
            options: Vec::new(),
            class: None,
            answer: Some(Answer {
                value: AnswerValue::Choice("Ship it".to_owned()),
                note: None,
                lesson: None,
                at: epoch(0),
            }),
        });
        ws.seed_test_task(look_retained_request);

        let mut ask_padded_question = task("ask-padded-question", TaskStatus::Waiting);
        ask_padded_question.subject = "the row subject".to_owned();
        ask_padded_question.detail = Some("row detail".to_owned());
        ask_padded_question.waiting_on = Some(user_wait(Some("why it needs you")));
        ask_padded_question.request = Some(Request {
            kind: AskKind::Decision,
            question: "  Open them?  ".to_owned(),
            options: Vec::new(),
            class: None,
            answer: None,
        });
        ws.seed_test_task(ask_padded_question);

        let mut ask_blank_question = task("ask-blank-question", TaskStatus::Waiting);
        ask_blank_question.subject = "the row subject".to_owned();
        ask_blank_question.waiting_on = Some(user_wait(Some("sign this off")));
        ask_blank_question.request = Some(Request {
            kind: AskKind::Decision,
            question: "   ".to_owned(),
            options: Vec::new(),
            class: None,
            answer: None,
        });
        ws.seed_test_task(ask_blank_question);

        ws.seed_test_task(look_task(
            "look-trailing",
            "board mock",
            vec![link(LinkKind::Path, None, "https://example.test/mocks/board.html/")],
        ));

        for (id, expected) in [
            ("look-pr", "Approve PR #3475 or say what to change"),
            ("look-url", "Approve board.html or say what to change"),
            ("look-unfollowable", "Approve board mock or say what to change"),
            ("look-feff-target", "Approve board mock or say what to change"),
            ("look-nel-target", "Approve a\u{0085}.md or say what to change"),
            ("look-padded-subject", "Approve board mock or say what to change"),
            ("look-blank-subject", "Approve this row or say what to change"),
            ("look-https-upper", "Approve case.html or say what to change"),
            ("look-first-wins", "Approve first or say what to change"),
            ("look-no-links", "Approve vault cache or say what to change"),
            ("ask-question", "Open them?"),
            ("legacy-detail", "sign this off"),
            ("legacy-row-detail", "row detail"),
            ("blank-subject", "A decision is waiting on you."),
            ("subject-only", "the parser"),
            ("look-feff-subject", "Approve board mock or say what to change"),
            ("look-nel-subject", "Approve \u{0085}board mock\u{0085} or say what to change"),
            ("ask-feff-question", "Open them?"),
            ("ask-nel-question", "\u{0085}Open them?\u{0085}"),
            ("legacy-detail-feff", "sign this off"),
            ("legacy-detail-nel", "\u{0085}sign this off\u{0085}"),
            ("legacy-row-detail-feff", "row detail"),
            ("legacy-row-detail-nel", "\u{0085}row detail\u{0085}"),
            ("look-retained-request", "Approve PR #3475 or say what to change"),
            ("ask-padded-question", "Open them?"),
            ("ask-blank-question", "sign this off"),
            ("look-trailing", "Approve board.html or say what to change"),
            ("subject-only-feff", "the parser"),
            ("subject-only-nel", "\u{0085}the parser\u{0085}"),
        ] {
            assert_eq!(words_of(&ws, id), expected, "the words for {id} follow the shared table");
        }
    }

    #[test]
    fn a_thread_live_with_no_open_row_is_unaccounted() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        live_thread(&ws, "w-1");
        assert_eq!(
            ws.unaccounted(PROJECT),
            vec!["w-1".to_owned()],
            "a live thread holding no row is unaccounted",
        );

        let mut held = task("t-1", TaskStatus::Pending);
        held.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-1"));
        ws.seed_test_task(held);
        assert!(ws.unaccounted(PROJECT).is_empty(), "a held row accounts for its thread");
    }

    /// **A live thread whose turn ended while its row has not moved is
    /// stalled.** `unaccounted` deliberately says nothing here - the thread
    /// holds a row - and this is the fact the 99-minute wait left missing.
    #[test]
    fn a_live_idle_thread_on_an_unmoved_row_is_stalled() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _rx = ws.install_testing_stub(&thread);
        live_thread(&ws, "w-1");
        let mut held = task("t-1", TaskStatus::Pending);
        held.owner = Some(thread.clone());
        held.updated_at = epoch(1_000);
        ws.seed_test_task(held);

        let stalled_at = epoch(1_000 + STALLED_THREAD_SECS + 1);
        assert_eq!(
            ws.stalled_threads(PROJECT, stalled_at, STALLED_THREAD_SECS),
            vec![StalledThread {
                label: "w-1".to_owned(),
                subject: "subject t-1".to_owned(),
                untouched_secs: STALLED_THREAD_SECS + 1,
            }],
            "an idle thread on a row untouched past the window is named with it",
        );
        assert!(
            ws.stalled_threads(PROJECT, epoch(1_000 + STALLED_THREAD_SECS), STALLED_THREAD_SECS)
                .is_empty(),
            "a row inside the window is not a stall",
        );
        assert!(
            ws.unaccounted(PROJECT).is_empty(),
            "the thread holds a row; the unaccounted fact is a different one",
        );

        // A turn in flight is the thread working, not stalled.
        let running = SessionSlot::thread("TestOrg", PROJECT, "w-2");
        let _rx2 = ws.install_testing_stub(&running);
        live_thread(&ws, "w-2");
        let mut held_by_runner = task("t-2", TaskStatus::Pending);
        held_by_runner.owner = Some(running.clone());
        held_by_runner.updated_at = epoch(1_000);
        ws.seed_test_task(held_by_runner);
        ws.domain_session_for(&running).expect("domain").lock().commit_turn();
        let stalled = ws.stalled_threads(PROJECT, stalled_at, STALLED_THREAD_SECS);
        assert!(
            stalled.iter().all(|entry| entry.label != "w-2"),
            "a running thread is not stalled: {stalled:?}",
        );
        assert!(
            stalled.iter().any(|entry| entry.label == "w-1"),
            "the idle one is still named: {stalled:?}",
        );
    }

    /// Fresh work is not a stall: an idle thread whose row moved inside the
    /// window is between steps, and naming it would cost a look per step.
    #[test]
    fn a_moved_row_is_not_a_stall() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _rx = ws.install_testing_stub(&thread);
        live_thread(&ws, "w-1");
        let mut held = task("t-1", TaskStatus::InProgress);
        held.owner = Some(thread);
        held.updated_at = epoch(1_000 + STALLED_THREAD_SECS);
        ws.seed_test_task(held);
        assert!(
            ws.stalled_threads(PROJECT, epoch(1_000 + STALLED_THREAD_SECS), STALLED_THREAD_SECS)
                .is_empty(),
            "a row the thread moved inside the window is not stalled",
        );
    }

    /// **An in-progress row stalls like a pending one**: a thread that
    /// started the row and then went quiet is the same 99-minute hole, and
    /// the filter accepts both statuses.
    #[test]
    fn an_in_progress_row_stalls_like_a_pending_one() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _rx = ws.install_testing_stub(&thread);
        live_thread(&ws, "w-1");
        let mut held = task("t-1", TaskStatus::InProgress);
        held.owner = Some(thread);
        held.updated_at = epoch(1_000);
        ws.seed_test_task(held);
        assert_eq!(
            ws.stalled_threads(
                PROJECT,
                epoch(1_000 + STALLED_THREAD_SECS + 1),
                STALLED_THREAD_SECS,
            ),
            vec![StalledThread {
                label: "w-1".to_owned(),
                subject: "subject t-1".to_owned(),
                untouched_secs: STALLED_THREAD_SECS + 1,
            }],
            "a started row that stopped moving names its thread",
        );
    }

    /// **A parked row is not a stall.** A thread legitimately waiting on the
    /// user holds an old, unmoved row by design; a terminal row is ended,
    /// not stalled. Neither is named, so the claim does not double-name a
    /// thread the wait facts already account for.
    #[test]
    fn a_waiting_or_terminal_row_is_not_a_stall() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _rx = ws.install_testing_stub(&thread);
        live_thread(&ws, "w-1");
        let mut held = task("t-1", TaskStatus::Waiting);
        held.owner = Some(thread.clone());
        held.updated_at = epoch(1_000);
        held.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: Some("a question only the person can answer".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(held);
        let at = epoch(1_000 + STALLED_THREAD_SECS + 1);
        assert!(
            ws.stalled_threads(PROJECT, at, STALLED_THREAD_SECS).is_empty(),
            "a row parked on the user is a wait, not a stall",
        );

        let mut ended = task("t-2", TaskStatus::Completed);
        ended.owner = Some(thread);
        ended.updated_at = epoch(1_000);
        ws.seed_test_task(ended);
        assert!(
            ws.stalled_threads(PROJECT, at, STALLED_THREAD_SECS).is_empty(),
            "an ended row is not a stall",
        );
    }

    /// **A registered thread with no session behind it has no turn that
    /// ended.** The claim is an `Idle` session only; a thread between spawn
    /// and connect reads `Sleeping` and stays out.
    #[test]
    fn a_thread_with_no_session_is_not_named_as_stalled() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        live_thread(&ws, "w-1");
        let mut held = task("t-1", TaskStatus::Pending);
        held.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-1"));
        held.updated_at = epoch(1_000);
        ws.seed_test_task(held);
        assert!(
            ws.stalled_threads(
                PROJECT,
                epoch(1_000 + STALLED_THREAD_SECS + 1),
                STALLED_THREAD_SECS,
            )
            .is_empty(),
            "a seat with no domain has no ended turn to name",
        );
    }

    /// **A stamp in the future is a skewed clock, not freshness**: it reads
    /// as just past the threshold, the trade the chase's own age takes, so
    /// a backwards step never silences the stall.
    #[test]
    fn a_future_stamp_is_not_freshness() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _rx = ws.install_testing_stub(&thread);
        live_thread(&ws, "w-1");
        let now = epoch(1_000 + STALLED_THREAD_SECS + 1);
        // A clock skewed by more than the window is a stall, not freshness.
        let mut skewed = task("t-1", TaskStatus::Pending);
        skewed.owner = Some(thread.clone());
        skewed.updated_at = epoch(1_000 + 2 * STALLED_THREAD_SECS + 2);
        ws.seed_test_task(skewed);
        assert_eq!(
            ws.stalled_threads(PROJECT, now, STALLED_THREAD_SECS),
            vec![StalledThread {
                label: "w-1".to_owned(),
                subject: "subject t-1".to_owned(),
                untouched_secs: STALLED_THREAD_SECS + 1,
            }],
            "a stamp farther ahead than the window is a skew, not freshness",
        );

        // A write that lands inside the pass's own window is fresh: the
        // stamp is milliseconds ahead of `now`, not a stalled row.
        let mut fresh = task("t-2", TaskStatus::Pending);
        fresh.owner = Some(thread);
        fresh.updated_at = epoch(1_000 + STALLED_THREAD_SECS + 2);
        ws.seed_test_task(fresh);
        assert!(
            ws.stalled_threads(PROJECT, now, STALLED_THREAD_SECS)
                .iter()
                .all(|entry| entry.subject != "subject t-2"),
            "a stamp just ahead of the pass is a write that just landed",
        );
    }

    /// **The join is per thread and takes its oldest row.** Two idle threads
    /// are each named against their own row, never the other's; the older of
    /// a thread's rows is the one named; and a registry entry that is not
    /// live is not named at all.
    #[test]
    fn each_stalled_thread_is_named_against_its_own_oldest_row() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let key = ws
            .list_projects()
            .into_iter()
            .find(|view| view.name == PROJECT)
            .expect("seeded project")
            .key
            .clone();
        for label in ["w-1", "w-2"] {
            let thread = SessionSlot::thread("TestOrg", PROJECT, label);
            let _rx = ws.install_testing_stub(&thread);
            live_thread(&ws, label);
        }
        let mut old = task("t-old", TaskStatus::Pending);
        old.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-1"));
        old.updated_at = epoch(1_000);
        ws.seed_test_task(old);
        let mut older = task("t-older", TaskStatus::InProgress);
        older.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-1"));
        older.updated_at = epoch(500);
        ws.seed_test_task(older);
        let mut two = task("t-two", TaskStatus::Pending);
        two.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-2"));
        two.updated_at = epoch(700);
        ws.seed_test_task(two);

        // A dead thread's old row is not a stall: there is no live seat to
        // name.
        ws.insert_live_thread(
            &key,
            crate::ThreadEntry {
                label: "w-dead".to_owned(),
                charter: "charter".to_owned(),
                slot: SessionSlot::thread("TestOrg", PROJECT, "w-dead"),
                session_id: None,
                status: forge_primitives::ThreadLiveness::Failed,
                spawned_at: epoch(0),
                spawned_by: SessionSlot::orchestrator("TestOrg", PROJECT),
                needs_tag: false,
                is_git_repo_at_spawn: false,
                cwd: None,
                diagnostic: None,
                kick: None,
            },
        );
        let mut dead = task("t-dead", TaskStatus::Pending);
        dead.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-dead"));
        dead.updated_at = epoch(0);
        ws.seed_test_task(dead);

        assert_eq!(
            ws.stalled_threads(PROJECT, epoch(2_000), STALLED_THREAD_SECS),
            vec![
                StalledThread {
                    label: "w-1".to_owned(),
                    subject: "subject t-older".to_owned(),
                    untouched_secs: 1_500,
                },
                StalledThread {
                    label: "w-2".to_owned(),
                    subject: "subject t-two".to_owned(),
                    untouched_secs: 1_300,
                },
            ],
            "each idle thread is named against its own oldest row",
        );
    }

    /// An epic whose children have all stopped - completed and canceled
    /// alike - with its retro run reads to close; the rollup counts the
    /// completed ones only.
    #[test]
    fn an_epic_whose_children_are_all_terminal_reads_to_close() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut epic = task("epic", TaskStatus::InProgress);
        epic.links.push(TaskLink {
            kind: LinkKind::Path,
            label: Some("retro".to_owned()),
            target: "docs/retro.md".to_owned(),
            state: None,
            last_check: None,
            added_at: epoch(0),
        });
        ws.seed_test_task(epic);
        let mut done = task("sub-a", TaskStatus::Completed);
        done.parent = Some(TaskId::from("epic"));
        let mut dropped = task("sub-b", TaskStatus::Canceled);
        dropped.parent = Some(TaskId::from("epic"));
        ws.seed_test_task(done);
        ws.seed_test_task(dropped);

        let rows = ws.board_rows(PROJECT, epoch(10), WINDOW);
        let epic_row = row(&rows, "epic");
        assert!(epic_row.marks.to_close, "every child is terminal and the retro ran");
        assert_eq!(
            epic_row.rollup,
            Some((1, 2)),
            "canceled is terminal for closing but never counted done",
        );
        assert_eq!(row(&rows, "sub-a").parent_subject.as_deref(), Some("subject epic"));
    }

    /// A completed child keeps an open sibling from closing the epic, and
    /// the missing retro keeps it open too.
    #[test]
    fn an_epic_with_an_open_child_or_no_retro_does_not_read_to_close() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(task("epic", TaskStatus::InProgress));
        let mut done = task("sub-a", TaskStatus::Completed);
        done.parent = Some(TaskId::from("epic"));
        ws.seed_test_task(done);
        let mut open = task("sub-b", TaskStatus::Pending);
        open.parent = Some(TaskId::from("epic"));
        ws.seed_test_task(open);

        let rows = ws.board_rows(PROJECT, epoch(10), WINDOW);
        assert!(!row(&rows, "epic").marks.to_close, "an open child holds the epic open");

        // The other half: same epic, every child terminal, no retro yet.
        ws.update_task(PROJECT, &TaskId::from("sub-b"), By::System, |t| {
            t.status = TaskStatus::Canceled;
        })
        .expect("no refusal")
        .expect("the child is there");
        let rows = ws.board_rows(PROJECT, epoch(10), WINDOW);
        assert!(
            !row(&rows, "epic").marks.to_close,
            "terminal children without a retro still hold the epic open",
        );
    }

    /// Free slots beside a non-empty queue is the miss the board names.
    #[test]
    fn a_stalled_queue_is_a_miss_on_the_fleet() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        live_thread(&ws, "w-1");
        ws.seed_test_task(task("queued", TaskStatus::Pending));

        let fleet = ws.fleet_rows();
        let row = fleet.iter().find(|row| row.project == PROJECT).expect("the project's row");
        assert_eq!(row.queue, 1, "one ready unowned row is the queue");
        assert_eq!(row.slots, Some(2), "the default thread cap");
        assert!(
            row.misses.contains(&Miss::StalledQueue),
            "a free slot beside a queue is a miss: {row:?}",
        );
        assert!(
            row.misses.contains(&Miss::UnaccountedThread("w-1".to_owned())),
            "and the thread holding nothing is named",
        );
    }

    /// **A boot that could not read the board names no task-derived miss.**
    /// The live-thread registry is in memory and outlives the failed store
    /// read, so a thread spawned after such a boot is live while the task set
    /// is empty - and an unguarded `fleet_rows` would tell the home to feed or
    /// despawn a thread that holds a row on disk (#3118's flag; rule 25).
    #[test]
    fn a_refused_boot_names_no_live_thread_as_holding_no_row() {
        let dir = tempdir().expect("tempdir");
        let forge = dir.path().join("forge");
        std::fs::create_dir_all(&forge).expect("forge/");
        std::fs::write(
            forge.join("forge.toml"),
            r#"
[[orgs]]
name = "TestOrg"
accounts = ["acct-a"]

[[orgs.projects]]
name = "proj"
path = "/tmp/tp-board"

[[accounts]]
display_name = "acct-a"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
        )
        .expect("write forge.toml");
        // A file where the app-support base must be a directory, so the boot
        // opens no DB and the task table is never read.
        std::fs::write(dir.path().join("app-support"), b"not a directory")
            .expect("block the app-support base");
        let ws = Workspace::new_for_test(dir.path().to_owned()).expect("workspace boots");
        assert!(ws.durable_tasks_unavailable(), "a boot with no store has not read the board");
        live_thread(&ws, "w1");

        let fleet = ws.fleet_rows();
        let row = fleet.iter().find(|row| row.project == PROJECT).expect("the project's row");
        assert!(
            row.misses.is_empty(),
            "a refused boot named a miss against an unreadable task set: {row:?}",
        );
        assert_eq!(row.live_threads, 1, "the seat facts still ride the row");

        // The clearing control is `a_stalled_queue_is_a_miss_on_the_fleet`: a
        // board that WAS read still names the same thread, so this guard means
        // "unknown", not "never a miss".
    }

    fn dependency_wait(on: &[&str], parked: bool) -> Waiting {
        Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: None,
            question: None,
            on: on.iter().map(|id| TaskId::from(*id)).collect(),
            verification: false,
            parked,
            replan: false,
            since: None,
            raised_at: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
        }
    }

    #[test]
    fn board_rows_derives_direct_blockers_only() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(task("b-1", TaskStatus::Pending));
        ws.seed_test_task(task("b-2", TaskStatus::Pending));
        let mut w2 = task("w-2", TaskStatus::Waiting);
        w2.waiting_on = Some(dependency_wait(&["b-1"], true));
        ws.seed_test_task(w2);
        let mut w1 = task("w-1", TaskStatus::Waiting);
        w1.waiting_on = Some(dependency_wait(&["b-1"], false));
        ws.seed_test_task(w1);
        let mut mid = task("mid", TaskStatus::Waiting);
        mid.waiting_on = Some(dependency_wait(&["b-1", "b-2"], false));
        ws.seed_test_task(mid);
        let mut downstream = task("downstream", TaskStatus::Waiting);
        downstream.waiting_on = Some(dependency_wait(&["mid"], false));
        ws.seed_test_task(downstream);

        let rows = ws.board_rows(PROJECT, epoch(10), WINDOW);
        assert_eq!(
            row(&rows, "b-1").blocks,
            vec![TaskId::from("mid"), TaskId::from("w-1"), TaskId::from("w-2")],
            "direct waiters, sorted, parked included",
        );
        assert_eq!(
            row(&rows, "b-2").blocks,
            vec![TaskId::from("mid")],
            "one blocker of a set blocks the waiter as directly as the other",
        );
        assert_eq!(
            row(&rows, "mid").blocks,
            vec![TaskId::from("downstream")],
            "the waiter's own waiters are its blocks",
        );
        assert!(row(&rows, "downstream").blocks.is_empty(), "a row nobody waits on blocks nobody");
        assert!(
            !row(&rows, "b-1").blocks.contains(&TaskId::from("downstream")),
            "no transitive expansion: downstream waits on mid, not on b-1",
        );
    }

    #[test]
    fn detail_row_carries_empty_blocks() {
        let mut held = task("t-1", TaskStatus::Waiting);
        held.waiting_on = Some(dependency_wait(&["t-2"], false));
        let row = detail_row(held, &[], epoch(10), true);
        assert!(row.blocks.is_empty(), "a detail row derives no blocks");
        let json = serde_json::to_value(&row).expect("serialize");
        assert_eq!(json["blocks"], serde_json::json!([]), "and serializes an empty array");
    }

    #[test]
    fn a_waiter_is_not_its_own_blocker() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut self_waiter = task("t-self", TaskStatus::Waiting);
        self_waiter.waiting_on = Some(dependency_wait(&["t-self"], false));
        ws.seed_test_task(self_waiter);
        let mut other = task("t-other", TaskStatus::Waiting);
        other.waiting_on = Some(dependency_wait(&["t-self"], false));
        ws.seed_test_task(other);

        let rows = ws.board_rows(PROJECT, epoch(10), WINDOW);
        assert_eq!(
            row(&rows, "t-self").blocks,
            vec![TaskId::from("t-other")],
            "the row is nobody's own blocker",
        );
    }

    #[test]
    fn a_terminal_row_carries_no_blocks_even_on_a_legacy_edge() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(task("done", TaskStatus::Completed));
        let mut waiter = task("w-legacy", TaskStatus::Waiting);
        waiter.waiting_on = Some(dependency_wait(&["done"], false));
        ws.seed_test_task(waiter);

        let rows = ws.board_rows(PROJECT, epoch(10), WINDOW);
        assert!(
            row(&rows, "done").blocks.is_empty(),
            "a closed row carries no blocks even when a legacy edge points at it",
        );
        assert_eq!(row(&rows, "w-legacy").blocks, Vec::new(), "and the waiter blocks nobody");
    }

    /// A legacy non-dependency wait that stored blockers in `on` derives no
    /// `blocks`: the reverse edge is dependency-only.
    #[test]
    fn blocks_ignore_a_legacy_non_dependency_wait_with_on() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(task("b-1", TaskStatus::Pending));
        let mut legacy = task("w-legacy", TaskStatus::Waiting);
        legacy.waiting_on =
            Some(Waiting { kind: Some(WaitingKind::Resource), ..dependency_wait(&["b-1"], false) });
        ws.seed_test_task(legacy);

        let rows = ws.board_rows(PROJECT, epoch(10), WINDOW);
        assert!(
            row(&rows, "b-1").blocks.is_empty(),
            "a legacy non-dependency wait with `on` does not block the row: {:?}",
            row(&rows, "b-1").blocks,
        );
    }

    /// A legacy stored `on` set naming one blocker twice lists the waiter
    /// once in `blocks`, and a terminal row still carrying a legacy
    /// `waiting_on` is not a live waiter and is excluded.
    #[test]
    fn blocks_dedupes_a_legacy_repeated_blocker_and_skips_a_terminal_waiter() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(task("b-1", TaskStatus::Pending));
        let mut dup = task("w-dup", TaskStatus::Waiting);
        dup.waiting_on = Some(dependency_wait(&["b-1", "b-1"], false));
        ws.seed_test_task(dup);
        let mut done = task("w-done", TaskStatus::Completed);
        done.waiting_on = Some(dependency_wait(&["b-1"], false));
        ws.seed_test_task(done);

        let rows = ws.board_rows(PROJECT, epoch(10), WINDOW);
        assert_eq!(
            row(&rows, "b-1").blocks,
            vec![TaskId::from("w-dup")],
            "the repeated blocker lists the waiter once and skips the terminal waiter",
        );
    }
}
