//! The chase sweep: the pass that makes the board ask instead of report.
//!
//! Every pass derives crossings from the board's own state and the chase
//! log, on four signals together: the row's KIND (finite work owes a
//! re-plan on overrun; standing work is checked on its cadence), MOVEMENT
//! (no touch past the band with a live owner is stuck), NEW INPUT (a
//! connector saw something after the last touch) and the WAIT's kind (an
//! ask on the user is never chased, a resource wait is checked, an orchestrator
//! wait goes to the orchestrator, and a dependency chase goes to the blocker's
//! owner).
//!
//! **One cadence, not three.** An in-progress finite overrun asks once -
//! parking the row - and the orchestrator hears the escalation once per estimate,
//! following the ask to the row still being worked and to the one still
//! sitting in the park the ask wrote. The nudge arms only while the row is
//! being worked; the escalation, while it is being worked or still in that
//! park. Any other waiting or pending row arms neither overrun signal, and
//! its wait's own rung is what applies - except to the chase's park, where
//! the escalation follows its ask. The stall, death, close, retro and
//! unaccounted rungs repeat at `CHASE_CADENCE_SECS` while their state
//! holds, and the movement and new-input namings fire once per touch or
//! check. **The chase log is the whole slate**: every naming is deduped by
//! it, so a restart re-reads it rather than re-firing, and a state that
//! clears has its naming forgotten - off the log, where a fresh process
//! reads - so a recurrence is named at once, whatever happened in between.
//!
//! Delivery degrades, never wakes: a live owner is asked; with a dead
//! owner the orchestrator is; with every seat asleep the mark alone stands. A
//! chase NEVER spawns a session - the board already shows the state, and
//! waking a project is a cost the chase does not get to spend.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use forge_primitives::tasks::{
    By, ChaseRung, Task, TaskChase, TaskId, TaskStatus, TaskTransition, Waiting, WaitingKind,
};
use tracing::Instrument;

use crate::SessionSlot;
use crate::board::BoardRow;
use crate::workspace::Workspace;

/// How long between sweeps. The same number bounds how stale a
/// time-derived mark can be in a held client snapshot.
pub const CHASE_INTERVAL_SECS: u64 = 30;

/// How long after a wait resolves its message is still worth sending.
const WAIT_RESOLVED_WINDOW_SECS: u64 = 600;

/// The one cadence every repeated rung waits: a held state is named again
/// this long after its last naming, and no rung has a cadence of its own.
/// A re-plan ask is one-shot per estimate, its escalation once, and the
/// rest repeat here until the state clears.
const CHASE_CADENCE_SECS: u64 = 30 * 60;

/// The skill a board prompt sends its reader to: the sweep that settles the board.
pub(crate) const BOARD_SKILL_SUFFIX: &str = " Run forge-board-sweep to settle it.";

/// Appends [`BOARD_SKILL_SUFFIX`] to a board prompt's text.
pub(crate) fn with_board_skill(text: impl AsRef<str>) -> String {
    format!("{}{BOARD_SKILL_SUFFIX}", text.as_ref())
}

/// What a delivery attempt found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    Delivered,
    /// The seat was replacing its occupant and the prompt was held for the
    /// successor: accepted, not run yet. A rung counts it as reached and
    /// logs it like any other landing, but it is not a delivery that ran.
    Held,
    /// The dispatch failed, carrying the error it returned: a caller that
    /// names why a delivery did not land reads it from here.
    NoSession(String),
}

impl Delivery {
    /// Whether the seat accepted the words: it runs them now, or it holds
    /// them for the successor that runs them.
    ///
    /// **One predicate for every caller.** A held prompt is accepted for the
    /// lead's successor exactly as a delivered one is, so the clock, the
    /// named default and the acknowledgement marks all move on it, and no
    /// tick re-sends. A caller that spelled the test as `== Delivered` would
    /// read a held nudge as failed and repeat it every tick.
    pub(crate) fn accepted(&self) -> bool {
        matches!(self, Self::Delivered | Self::Held)
    }
}

/// Where a chase message goes. A trait so tests can watch the ladder
/// without a live session; the production impl injects a prompt.
pub trait Deliver: Send + Sync {
    fn to_seat(&self, slot: &SessionSlot, text: &str) -> Delivery;

    /// Deliver `text` as the prompt `uuid`, for a caller that must recognise
    /// the prompt later (the board clock). The default ignores the id.
    fn to_seat_with_id(&self, slot: &SessionSlot, text: &str, uuid: &str) -> Delivery {
        let _ = uuid;
        self.to_seat(slot, text)
    }
}

/// One message the sweep decided to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crossing {
    pub rung: ChaseRung,
    pub task_id: Option<TaskId>,
    /// The rung's own subject where a row id does not identify it: the
    /// thread a seat-level rung names, or the estimate a nudge fired
    /// against.
    pub subject: Option<String>,
    /// The seat the message prefers: the row's owner for a nudge, the
    /// orchestrator for everything else. The ladder falls back to the orchestrator.
    pub seat: Option<SessionSlot>,
    pub text: String,
}

/// The log's most recent naming of `label` by the seat-level rung.
fn durable_last_named(fired: &[TaskChase], label: &str) -> Option<SystemTime> {
    fired
        .iter()
        .filter(|chase| {
            chase.rung == ChaseRung::Unaccounted && chase.subject.as_deref() == Some(label)
        })
        .map(|chase| chase.at)
        .max()
}

/// How long `now` is after `at`, saturating: an `at` in the future reads
/// as the longest age, so a skewed stamp never silences a rung.
fn since_secs(at: SystemTime, now: SystemTime) -> u64 {
    now.duration_since(at).map_or(u64::MAX, |d| d.as_secs())
}

/// How long `now` is after `at`, as a message words it: a stamp in the
/// future - a backwards clock step - reads as 0s rather than the
/// saturating age the gate counts with, so no message prints an absurd
/// number.
fn age_words(at: SystemTime, now: SystemTime) -> String {
    fmt_secs(now.duration_since(at).map_or(0, |d| d.as_secs()))
}

/// Whether `rung` already fired for `id` and this subject - an estimate
/// restated to a different duration changes the subject, which arms the
/// nudge again.
fn fired_already(fired: &[TaskChase], rung: ChaseRung, id: &TaskId, subject: Option<&str>) -> bool {
    fired.iter().any(|chase| {
        chase.rung == rung
            && chase.task_id.as_ref() == Some(id)
            && chase.subject.as_deref() == subject
    })
}

/// Whether `rung` already fired for `id` at or after `at` - the shape a
/// rung recurring with a new occurrence needs.
fn fired_since(fired: &[TaskChase], rung: ChaseRung, id: &TaskId, at: SystemTime) -> bool {
    fired
        .iter()
        .any(|chase| chase.rung == rung && chase.task_id.as_ref() == Some(id) && chase.at >= at)
}

/// Whether a recurring rung has waited out its cadence: it is due when
/// nothing fired since `since` (the instant its state appeared, where
/// the history says), or when the newest firing since then is at least
/// `cadence` seconds old.
fn due(
    fired: &[TaskChase],
    rung: ChaseRung,
    id: &TaskId,
    since: Option<SystemTime>,
    cadence: u64,
    now: SystemTime,
) -> bool {
    let last = fired
        .iter()
        .filter(|chase| {
            chase.rung == rung
                && chase.task_id.as_ref() == Some(id)
                && since.is_none_or(|at| chase.at >= at)
        })
        .map(|chase| chase.at)
        .max();
    last.is_none_or(|at| since_secs(at, now) >= cadence)
}

/// The newest firing per (task, rung, subject), indexed once per sweep.
type FiredIndex<'a> = HashMap<(&'a TaskId, ChaseRung, Option<&'a str>), SystemTime>;

/// Build the newest-firing index in one pass over the chase log.
fn index_fired(fired: &[TaskChase]) -> FiredIndex<'_> {
    let mut latest = FiredIndex::new();
    for chase in fired {
        let Some(id) = chase.task_id.as_ref() else { continue };
        let slot = latest.entry((id, chase.rung, chase.subject.as_deref())).or_insert(chase.at);
        if chase.at > *slot {
            *slot = chase.at;
        }
    }
    latest
}

/// Whether a recurring rung has waited out its cadence for one subject:
/// the same as `due`, with the rung's subject part of its key so each
/// blocker of a dependency wait fires on its own clock. A pre-upgrade
/// dependency nudge logged no subject; it still counts for this row's
/// cadence when it is at or after the wait's own start (`since`), so an
/// upgrade does not re-fire once while a subject-less firing from an
/// earlier wait kind (whose restate moved `since` past it) cannot suppress
/// the new wait's first nudge.
fn due_on(
    latest: &FiredIndex<'_>,
    rung: ChaseRung,
    id: &TaskId,
    subject: &str,
    since: Option<SystemTime>,
    cadence: u64,
    now: SystemTime,
) -> bool {
    let within_floor = |at: &SystemTime| since.is_none_or(|floor| *at >= floor);
    let last = [
        latest.get(&(id, rung, Some(subject))).copied().filter(within_floor),
        latest.get(&(id, rung, None)).copied().filter(within_floor),
    ]
    .into_iter()
    .flatten()
    .max();
    last.is_none_or(|at| since_secs(at, now) >= cadence)
}

/// When a row last died, if the history says: a row that moved and died
/// again is a new occurrence.
fn failed_at(history: &[TaskTransition], id: &TaskId) -> Option<SystemTime> {
    history
        .iter()
        .filter(|transition| transition.task_id == *id && transition.to == TaskStatus::Failed)
        .map(|transition| transition.at)
        .max()
}

/// When a released wait landed, if one did: a transition out of waiting
/// into pending that the core drove.
fn released_at(history: &[TaskTransition], id: &TaskId) -> Option<SystemTime> {
    history
        .iter()
        .filter(|transition| {
            transition.task_id == *id
                && transition.from == Some(TaskStatus::Waiting)
                && transition.to == TaskStatus::Pending
                && transition.by == By::System
        })
        .map(|transition| transition.at)
        .max()
}

pub(crate) fn fmt_secs(secs: u64) -> String {
    crate::board::fmt_secs(secs)
}

/// Whether an overrun row is one the escalation can name: it is being
/// worked, or still sitting in the chase's own park, and it is open.
/// `over` is its worked time past the estimate. The park is the chase's
/// only when its marker stands and the owner has not parked it themselves.
fn escalation_armed(task: &Task, over: bool) -> bool {
    if task.status.is_terminal() || !over {
        return false;
    }
    let wait = task.waiting_on.as_ref();
    let parked = wait.is_some_and(|wait| wait.parked);
    let chase_park = wait.is_some_and(|wait| wait.replan) && !parked;
    task.status == TaskStatus::InProgress || chase_park
}

/// The crossings one project's board implies, given what already fired.
///
/// **Four signals, together rather than blindly.** A row's KIND decides
/// what an overrun means (finite work owes a re-plan; standing work is
/// checked on its cadence), MOVEMENT says whether the owner is working or
/// stuck, NEW INPUT - a connector's look at a link after the last touch -
/// may make the row obsolete or urgent, and the WAIT's kind decides who
/// hears: an ask on the user is never chased, a resource wait is checked, a
/// orchestrator wait goes to the orchestrator, and a dependency chase goes to the blocker's
/// owner.
///
/// An in-progress finite overrun asks once, parking the row (the sweep
/// does the write); the orchestrator hears the escalation once per estimate once
/// the ask has had its cadence, whether the row is still being worked or
/// still sits in the park the ask wrote, and then the chase stops for that
/// estimate. The nudge never fires on a waiting or pending row, and no
/// wait the chase did not write is ever escalated.
pub(crate) fn crossings(
    orchestrator: &SessionSlot,
    rows: &[BoardRow],
    history: &[TaskTransition],
    unaccounted: &[String],
    fired: &[TaskChase],
    now: SystemTime,
) -> Vec<Crossing> {
    let stamp = |at: SystemTime| {
        at.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs()).to_string()
    };
    // One id index serves every blocker lookup and chain walk below, so no
    // per-blocker row scan or per-node walk over the whole row set.
    let by_id: HashMap<&TaskId, &Task> = rows.iter().map(|row| (&row.task.id, &row.task)).collect();
    let latest = index_fired(fired);
    let mut out = Vec::new();
    for row in rows {
        let id = &row.task.id;
        let estimate = row.task.estimate.as_ref().filter(|e| e.secs > 0);
        let running = row.task.status == TaskStatus::InProgress;
        // Worked time past the estimate. The nudge fires only on a running
        // row - a waiting or pending row is not being worked, so its clock
        // is history rather than an ongoing overrun - but the fact is read
        // status-independent here: the escalation follows its ask into the
        // park the chase wrote, which is a waiting row.
        let over = row.task.kind == forge_primitives::tasks::TaskKind::Finite
            && estimate.is_some_and(|estimate| row.worked_secs > estimate.secs);
        let wait = row.task.waiting_on.as_ref();
        let parked = wait.is_some_and(|wait| wait.parked);
        // The chase's own park, where the escalation follows its ask - and
        // only while the owner has not parked that wait itself.
        let chase_park = wait.is_some_and(|wait| wait.replan) && !parked;

        // Signal 1a: in-progress finite work past its estimate owes a
        // re-plan. A waiting, pending or terminal row is not being worked,
        // so its numbers are history rather than an overrun. The ask is one
        // per estimate and parks the row; the sweep writes the park.
        if running
            && let Some(estimate) = estimate.filter(|_| over)
            && !fired_already(fired, ChaseRung::EstimateNudge, id, Some(&estimate.secs.to_string()))
        {
            out.push(Crossing {
                rung: ChaseRung::EstimateNudge,
                task_id: Some(id.clone()),
                subject: Some(estimate.secs.to_string()),
                seat: row.task.owner.clone(),
                // No part of these words names an addressee: the ladder
                // sends them to the orchestrator when the owner is not live, so a
                // second-person state claim or question about the owner's
                // intent would be false there. The park itself is what the
                // sweep wrote and checked.
                text: format!(
                    "task board: \"{}\" has worked {} against an estimate of {}. It is parked: \
                     rescope it, split it, or close it with the reason - or move it back in \
                     progress if the row is still wanted.",
                    row.task.subject,
                    fmt_secs(row.worked_secs),
                    estimate.words,
                ),
            });
        }
        // The escalation: once per estimate, once the ask has had its
        // cadence. It follows the ask to a row still being worked and to one
        // still sitting in the park the ask wrote; a wait raised by anyone
        // else - the user's, a dependency, an owner's park - is never
        // escalated. An estimate restated upward while the row sits in that
        // park is the re-plan the ask wanted: `over` goes false and the
        // escalation stops. Then this estimate is done being chased.
        if escalation_armed(&row.task, over)
            && let Some(estimate) = estimate
            && !fired_already(fired, ChaseRung::Escalate, id, Some(&estimate.secs.to_string()))
            && let Some(asked) =
                last_fired(fired, ChaseRung::EstimateNudge, id, Some(&estimate.secs.to_string()))
            && since_secs(asked, now) >= CHASE_CADENCE_SECS
        {
            out.push(Crossing {
                rung: ChaseRung::Escalate,
                task_id: Some(id.clone()),
                subject: Some(estimate.secs.to_string()),
                seat: Some(orchestrator.clone()),
                text: format!(
                    "task board: \"{}\" passed its estimate of {} - it is at {} and the \
                     re-plan ask was raised {} ago. Rescope it, reassign it, or close it with \
                     the reason.",
                    row.task.subject,
                    estimate.words,
                    fmt_secs(row.worked_secs),
                    age_words(asked, now),
                ),
            });
        }
        // Signal 1b: standing work is checked when its cadence comes due,
        // counted from the row's last touch - a check IS a touch.
        if row.task.kind == forge_primitives::tasks::TaskKind::Standing
            && !row.task.status.is_terminal()
            && let Some(cadence) = row.task.cadence.as_ref().filter(|cadence| cadence.secs > 0)
            && row.updated_secs_ago >= cadence.secs
            && !fired_already(fired, ChaseRung::Cadence, id, Some(&stamp(row.task.updated_at)))
        {
            out.push(Crossing {
                rung: ChaseRung::Cadence,
                task_id: Some(id.clone()),
                subject: Some(stamp(row.task.updated_at)),
                seat: row.task.owner.clone(),
                text: format!(
                    "task board: \"{}\" is due for its check (every {}). Is it still doing its \
                     job? Change its shape, or end it.",
                    row.task.subject, cadence.words,
                ),
            });
        }
        // Signal 2: a row that has not moved past its band with a LIVE
        // owner is stuck, not gone - the owner is asked, not the orchestrator.
        if running
            && !over
            && row.owner_live
            && row.marks.stale
            && !parked
            && !fired_already(fired, ChaseRung::Stuck, id, Some(&stamp(row.task.updated_at)))
        {
            out.push(Crossing {
                rung: ChaseRung::Stuck,
                task_id: Some(id.clone()),
                subject: Some(stamp(row.task.updated_at)),
                seat: row.task.owner.clone(),
                text: format!(
                    "task board: \"{}\" has not changed in {}. What is it waiting on? Park it \
                     with the reason, hand it on, or say it is still moving.",
                    row.task.subject,
                    fmt_secs(row.updated_secs_ago),
                ),
            });
        }
        // Signal 3: a connector saw something after the row's last touch -
        // a merged pull request, a CI verdict, a state change - and the row
        // may now be obsolete or urgent.
        // A read that reported the same head again saw nothing new: the
        // input is measured from `changed_at`, not from the five-minute
        // refresh, so a steady connector does not re-fire the chase.
        let newest_check = row
            .task
            .links
            .iter()
            .filter(|link| link.kind == forge_primitives::tasks::LinkKind::Pr)
            .filter_map(|link| link.last_check.as_ref().map(|check| (link, check)))
            .filter_map(|(link, check)| check.changed_at.map(|at| (link, check, at)))
            .filter(|(_, _, at)| *at > row.task.updated_at)
            .max_by_key(|(_, _, at)| *at);
        if !row.task.status.is_terminal()
            && let Some((link, check, changed_at)) = newest_check
            && !fired_already(fired, ChaseRung::NewInput, id, Some(&stamp(changed_at)))
        {
            out.push(Crossing {
                rung: ChaseRung::NewInput,
                task_id: Some(id.clone()),
                subject: Some(stamp(check.at)),
                seat: row.task.owner.clone(),
                text: format!(
                    "task board: {} changed after \"{}\" was last touched ({}; CI {}). Does the \
                     row need to move?",
                    link.target,
                    row.task.subject,
                    check.state.as_deref().unwrap_or("state unknown"),
                    check.ci.as_deref().unwrap_or("unknown"),
                ),
            });
        }
        // Signal 4, resource: a wait on something outside the board is
        // checked at the cadence. The chase's own park is exempt while its
        // ask still names the current estimate (the escalation follows that
        // ask) and while the restate has covered the worked time (the row is
        // no longer over). A park left over by a restate has no ask to
        // escalate, so the stall is the rung that surfaces it.
        let asked_this_estimate = estimate.is_some_and(|estimate| {
            last_fired(fired, ChaseRung::EstimateNudge, id, Some(&estimate.secs.to_string()))
                .is_some()
        });
        let park_is_quiet = chase_park && (!over || asked_this_estimate);
        if row.marks.overdue
            && !park_is_quiet
            && wait.and_then(|wait| wait.kind) == Some(WaitingKind::Resource)
            && !parked
            && due(
                fired,
                ChaseRung::WaitStall,
                id,
                wait.and_then(|wait| wait.since),
                CHASE_CADENCE_SECS,
                now,
            )
        {
            out.push(Crossing {
                rung: ChaseRung::WaitStall,
                task_id: Some(id.clone()),
                subject: None,
                seat: Some(orchestrator.clone()),
                text: format!(
                    "task board: \"{}\" has waited {} on a resource - unblock it or change its \
                     plan.",
                    row.task.subject,
                    fmt_secs(row.task.wait_age_secs(now).unwrap_or(row.updated_secs_ago)),
                ),
            });
        }
        // Signal 4, orchestrator: the row waits on the orchestrator, so the
        // orchestrator hears it - a stated question to answer, or a
        // questionless hand-over held to its cut's merge or close. The drive
        // covers a stopped orchestrator's not-yet-overdue wait; this covers
        // the row once it is overdue, whether or not the orchestrator is
        // stopped. The two shapes are the whole orchestrator-wait set, so the
        // answer text is the else of the custody check.
        if row.marks.overdue
            && crate::tasks::parked_on_orchestrator(&row.task)
            && !parked
            && due(
                fired,
                ChaseRung::WaitStall,
                id,
                wait.and_then(|wait| wait.since),
                CHASE_CADENCE_SECS,
                now,
            )
        {
            let text = if crate::tasks::orchestrator_hand_over_wait(&row.task) {
                format!(
                    "task board: \"{}\" has been handed over and waits on the landing - anchor \
                     it with forge-anchor and land it with forge-land, or say why it has to \
                     stay open.",
                    row.task.subject,
                )
            } else {
                format!(
                    "task board: \"{}\" has waited {} on your answer (\"{}\") - answer it, or \
                     say why it has to stay open.",
                    row.task.subject,
                    fmt_secs(row.task.wait_age_secs(now).unwrap_or(row.updated_secs_ago)),
                    wait.map_or_else(
                        || "no question stated".to_owned(),
                        crate::tasks::orchestrator_question
                    ),
                )
            };
            out.push(Crossing {
                rung: ChaseRung::WaitStall,
                task_id: Some(id.clone()),
                subject: None,
                seat: Some(orchestrator.clone()),
                text,
            });
        }
        // Signal 4, dependency: the chase goes to each open blocker's owner,
        // who is the one who can end it; one rung per blocker, keyed by the
        // blocker's id so each fires at its own cadence.
        if row.marks.overdue
            && wait.and_then(|wait| wait.kind) == Some(WaitingKind::Dependency)
            && !parked
            && let Some(wait) = wait
        {
            let find = |id: &TaskId| by_id.get(id).copied();
            for blocker_id in &wait.on {
                let Some(blocker) = by_id.get(blocker_id).copied() else {
                    continue;
                };
                if blocker.status.is_terminal()
                    || crate::tasks::chain_waits_on_user(blocker, find)
                    || crate::tasks::chain_waits_on_orchestrator(blocker, find)
                    || !due_on(
                        &latest,
                        ChaseRung::WaitStall,
                        id,
                        blocker_id.as_str(),
                        wait.since,
                        CHASE_CADENCE_SECS,
                        now,
                    )
                {
                    continue;
                }
                out.push(Crossing {
                    rung: ChaseRung::WaitStall,
                    task_id: Some(id.clone()),
                    subject: Some(blocker_id.as_str().to_owned()),
                    seat: blocker.owner.clone(),
                    text: format!(
                        "task board: \"{}\" has waited {} on \"{}\" - end it, unblock it, or \
                         say why it has to stay open.",
                        row.task.subject,
                        fmt_secs(row.task.wait_age_secs(now).unwrap_or(row.updated_secs_ago)),
                        blocker.subject,
                    ),
                });
            }
        }
        if row.marks.ready
            && row.task.owner.is_none()
            && row.marks.stale
            && due(fired, ChaseRung::QueueStall, id, None, CHASE_CADENCE_SECS, now)
        {
            out.push(Crossing {
                rung: ChaseRung::QueueStall,
                task_id: Some(id.clone()),
                subject: None,
                seat: Some(orchestrator.clone()),
                text: format!(
                    "task board: \"{}\" has been ready and unowned for {} - the queue is \
                     stalling; dispatch it or rank it.",
                    row.task.subject,
                    fmt_secs(row.updated_secs_ago),
                ),
            });
        }
        let died = row.task.status == TaskStatus::Failed;
        let stranded = running && !row.owner_live;
        // The death repeats at the cadence, counted from the death
        // itself: a row that moved and died again is a new occurrence.
        if (died || stranded)
            && due(fired, ChaseRung::Death, id, failed_at(history, id), CHASE_CADENCE_SECS, now)
        {
            out.push(Crossing {
                rung: ChaseRung::Death,
                task_id: Some(id.clone()),
                subject: None,
                seat: Some(orchestrator.clone()),
                text: format!(
                    "task board: \"{}\" {} - re-dispatch it or cancel it.",
                    row.task.subject,
                    if died { "failed" } else { "has no live owner" },
                ),
            });
        }
        if let Some(at) = released_at(history, id)
            && since_secs(at, now) <= WAIT_RESOLVED_WINDOW_SECS
            && !fired_since(fired, ChaseRung::WaitResolved, id, at)
        {
            out.push(Crossing {
                rung: ChaseRung::WaitResolved,
                task_id: Some(id.clone()),
                subject: None,
                seat: row.task.owner.clone(),
                text: format!(
                    "task board: \"{}\" was waiting and the thing it waited on has ended - \
                     resume it, re-plan it, or wait again.",
                    row.task.subject,
                ),
            });
        }
        if row.marks.to_close && due(fired, ChaseRung::EpicClose, id, None, CHASE_CADENCE_SECS, now)
        {
            out.push(Crossing {
                rung: ChaseRung::EpicClose,
                task_id: Some(id.clone()),
                subject: None,
                seat: Some(orchestrator.clone()),
                text: format!(
                    "task board: \"{}\" has every child terminal and its retro run - close it \
                     when you agree: completing the root row archives the tree.",
                    row.task.subject,
                ),
            });
        }
    }

    // The retro: an epic whose children have all stopped and which has no
    // retro yet asks its owner for one.
    for row in rows {
        if row.task.parent.is_none()
            && row.rollup.is_some()
            && !row.task.links.iter().any(|l| l.label.as_deref() == Some("retro"))
            && due(fired, ChaseRung::Retro, &row.task.id, None, CHASE_CADENCE_SECS, now)
            && rows.iter().any(|child| child.task.parent.as_ref() == Some(&row.task.id))
            && rows
                .iter()
                .filter(|child| child.task.parent.as_ref() == Some(&row.task.id))
                .all(|child| child.task.status.is_terminal())
        {
            out.push(Crossing {
                rung: ChaseRung::Retro,
                task_id: Some(row.task.id.clone()),
                subject: None,
                seat: Some(orchestrator.clone()),
                text: retro_prompt(row, rows, history),
            });
        }
    }

    // **The chase never chases a wait on the user.** The board shows it, the
    // drive names it to a stopped orchestrator, and no rung names it: a
    // decision, and a look, are the user's to give when they come back.

    for label in unaccounted {
        // **The log is the whole slate**, this rung's included: the newest
        // naming for the thread, and the cadence is what a repeat waits. A
        // thread whose state cleared had its naming forgotten - the sweep
        // does that, durably - so its next drift is named at once, across a
        // restart too.
        if durable_last_named(fired, label)
            .is_none_or(|at| since_secs(at, now) >= CHASE_CADENCE_SECS)
        {
            out.push(Crossing {
                rung: ChaseRung::Unaccounted,
                task_id: None,
                subject: Some(label.clone()),
                seat: Some(orchestrator.clone()),
                text: format!(
                    "task board: thread {label} holds no row - message it or assign it a row, \
                     or despawn it only once the purpose it was spawned for is finished; a \
                     thread waiting on an open PR from its cut (an upstream or third-party PR \
                     it opened or submitted included) stays live, holding a row it owns on a \
                     resource wait naming that PR in `detail` or without a row, unless the \
                     cut closes - refused or abandoned."
                ),
            });
        }
    }
    for crossing in &mut out {
        crossing.text = with_board_skill(std::mem::take(&mut crossing.text));
    }
    out
}

/// The newest firing of one rung for one row and subject, if any: the
/// escalation counts its cadence from the re-plan ask's own firing.
fn last_fired(
    fired: &[TaskChase],
    rung: ChaseRung,
    id: &TaskId,
    subject: Option<&str>,
) -> Option<SystemTime> {
    fired
        .iter()
        .filter(|chase| {
            chase.rung == rung
                && chase.task_id.as_ref() == Some(id)
                && chase.subject.as_deref() == subject
        })
        .map(|chase| chase.at)
        .max()
}

/// What an epic's owner is asked when its children have all stopped: the
/// numbers, computed here and authoritative, and the ask.
fn retro_prompt(epic: &BoardRow, rows: &[BoardRow], history: &[TaskTransition]) -> String {
    let children: Vec<&BoardRow> =
        rows.iter().filter(|row| row.task.parent.as_ref() == Some(&epic.task.id)).collect();
    let worked: u64 = children.iter().map(|child| child.worked_secs).sum();
    let estimated: u64 = children
        .iter()
        .filter_map(|child| child.task.estimate.as_ref())
        .map(|estimate| estimate.secs)
        .sum();
    // Rework is read from the history rather than counted on the row: a
    // child sent back after a wait is the reopened one.
    let reopened = children
        .iter()
        .filter(|child| {
            history.iter().any(|transition| {
                transition.task_id == child.task.id
                    && transition.from == Some(TaskStatus::Waiting)
                    && transition.to == TaskStatus::InProgress
            })
        })
        .count();
    let mut failed = 0usize;
    for child in &children {
        if child.task.status == TaskStatus::Failed {
            failed += 1;
        }
    }
    format!(
        "task board: epic \"{}\" has every child terminal. Numbers (authoritative - do not \
         recompute): {} tasks, worked {} against {} estimated, {reopened} reopened, {failed} \
         failed. Narrate two to four findings and at most three recommendations, each one a \
         task under this epic with tasks__create; record it as a link labelled `retro` on the \
         epic.",
        epic.task.subject,
        children.len(),
        fmt_secs(worked),
        fmt_secs(estimated),
    )
}

/// The delivery ladder: the seat the crossing prefers when it is live,
/// else the orchestrator when it is, else nobody - and nobody means the mark
/// alone stands.
fn ladder(
    crossing: &Crossing,
    orchestrator: &SessionSlot,
    live: impl Fn(&SessionSlot) -> bool,
) -> Option<SessionSlot> {
    if let Some(seat) = &crossing.seat
        && live(seat)
    {
        return Some(seat.clone());
    }
    live(orchestrator).then(|| orchestrator.clone())
}

impl Workspace {
    /// Every chase already fired for `project`.
    fn chases_for_project(&self, project: &str) -> Vec<TaskChase> {
        let guard = self.db.lock();
        match guard.as_ref() {
            Some(db) => {
                crate::store::task_chases::list_for_project(db, project).unwrap_or_default()
            }
            None => Vec::new(),
        }
    }

    /// `project`'s transitions, for the rung that reads when a wait
    /// resolved.
    fn history_for_project(&self, project: &str) -> Vec<TaskTransition> {
        let guard = self.db.lock();
        match guard.as_ref() {
            Some(db) => {
                crate::store::task_history::list_for_project(db, project).unwrap_or_default()
            }
            None => Vec::new(),
        }
    }

    /// Park an overrun row and log the ask that names it, in one critical
    /// section and one transaction.
    ///
    /// The row, its status transition and the chase entry land together:
    /// a failed or killed write leaves none of them, so no park ever stands
    /// with no ask to follow it, and no writer can move the row between the
    /// park and its record. `subject` is the estimate the crossing names; a
    /// row whose estimate moved on is not the row it can park. Returns
    /// whether the park and its record both landed - when they did not, the
    /// next sweep derives the same ask again.
    ///
    /// The park is stamped with the instant it is written, taken here after
    /// the re-checks, not with the sweep's earlier clock: a move stamped
    /// after the pass began but applied before this write must sort before
    /// the park, or the history reads an interval that never closed.
    fn park_overrun(
        &self,
        project: &str,
        id: &TaskId,
        subject: Option<&str>,
        chase: &TaskChase,
    ) -> bool {
        let mut tasks = self.tasks.lock();
        let Some(index) =
            tasks.iter().position(|task| task.project_name == project && task.id == *id)
        else {
            return false;
        };
        let held = &tasks[index];
        if held.status != TaskStatus::InProgress {
            return false;
        }
        if let Some(subject) = subject {
            let current = held
                .estimate
                .as_ref()
                .filter(|estimate| estimate.secs > 0)
                .map(|estimate| estimate.secs.to_string());
            if current.as_deref() != Some(subject) {
                return false;
            }
        }
        // The park's own instant, taken under the row lock after the checks:
        // one stamp for the row, its wait, its transition and its ask.
        let at = self.wall_now();
        let mut parked = held.clone();
        parked.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Resource),
            detail: Some(
                "over its estimate: re-plan it - rescope, split, or close it with the reason"
                    .to_owned(),
            ),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: true,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(at),
            raised_at: None,
        });
        parked.status = TaskStatus::Waiting;
        parked.version = parked.version.saturating_add(1);
        parked.updated_at = at;
        // The park stops the clock: worked_secs is the sum of in_progress
        // intervals, and a park with no transition would keep accruing for
        // as long as the row waited.
        let transition = TaskTransition {
            task_id: parked.id.clone(),
            project_name: project.to_owned(),
            from: Some(TaskStatus::InProgress),
            to: TaskStatus::Waiting,
            at,
            by: By::System,
        };
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else { return false };
        // The ask carries the same instant as the park it names.
        let mut chase = chase.clone();
        chase.at = at;
        if let Err(error) = crate::store::task_chases::append_park(db, &parked, &transition, &chase)
        {
            tracing::error!(
                target: "forge_workspace::chase",
                event_name = "chase_park_write_failed",
                %project,
                task_id = %id.as_str(),
                %error,
                "parking an overrun row with its ask failed; neither is written and the \
                 next sweep asks again",
            );
            return false;
        }
        tasks[index] = parked;
        drop(guard);
        drop(tasks);
        self.announce_tasks_changed(project);
        true
    }

    /// Whether the row still holds what an escalation crossing names, and
    /// its log entry, in one critical section.
    ///
    /// The task lock is held from the row read through the append, and it
    /// is the lock every task move takes: a completion between the check
    /// and the write cannot forget the row's asks and then receive an
    /// escalation for them. The worked time comes from the row's own
    /// transitions, not a whole-board read; the crossing came from a board
    /// read, so the row may have moved since.
    fn escalate_and_log(
        &self,
        project: &str,
        id: &TaskId,
        subject: Option<&str>,
        chase: &TaskChase,
        now: SystemTime,
    ) -> bool {
        let Some(subject) = subject else { return false };
        let tasks = self.tasks.lock();
        let Some(task) = tasks.iter().find(|task| task.project_name == project && task.id == *id)
        else {
            return false;
        };
        if task.status.is_terminal() {
            return false;
        }
        let Some(estimate) = task.estimate.as_ref().filter(|estimate| estimate.secs > 0) else {
            return false;
        };
        if estimate.secs.to_string() != subject {
            return false;
        }
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else { return false };
        let history =
            crate::store::task_history::list_for_task(db, project, id).unwrap_or_default();
        let worked = crate::board::worked_secs_of(task, &history, now);
        let over = task.kind == forge_primitives::tasks::TaskKind::Finite && worked > estimate.secs;
        if !escalation_armed(task, over) {
            return false;
        }
        if let Err(error) = crate::store::task_chases::append(db, std::slice::from_ref(chase)) {
            tracing::error!(
                target: "forge_workspace::chase",
                %error,
                "persisting an escalation failed; it may fire again next pass",
            );
            return false;
        }
        true
    }

    /// Record one fired chase, durably, so the rung never repeats. Returns
    /// whether the log holds it: the caller must not send an ask whose
    /// record was lost, and a park whose ask was lost must not stand.
    fn record_chase(&self, chase: &TaskChase) -> bool {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else { return false };
        match crate::store::task_chases::append(db, std::slice::from_ref(chase)) {
            Ok(()) => true,
            Err(error) => {
                tracing::error!(
                    target: "forge_workspace::chase",
                    %error,
                    "persisting a fired chase failed; the rung may fire again next pass",
                );
                false
            }
        }
    }

    /// Deliver one crossing, after writing the state its ask names and the
    /// record that keeps its rung from firing again.
    ///
    /// The crossings came from a board read, and the row may have moved
    /// since: the estimate nudge is a park before it is a message, and the
    /// escalation is true only while its row still holds the ask. A
    /// crossing whose state no longer holds is not sent: the nudge's park
    /// and record stand together and the send re-checks the park, and the
    /// escalation logs only while its row still holds the ask. Both overrun
    /// asks write their state and their log entry in one critical section,
    /// so neither can be split from the other by a failure or a concurrent
    /// move. A `WaitStall` crossing is logged only while the wait it names
    /// still stands, checked in that same critical section. Returns whether
    /// a seat was reached.
    fn deliver_crossing(
        &self,
        deliver: &dyn Deliver,
        orchestrator: &SessionSlot,
        project: &str,
        crossing: &Crossing,
        now: SystemTime,
    ) -> bool {
        let chase = TaskChase {
            task_id: crossing.task_id.clone(),
            subject: crossing.subject.clone(),
            project_name: project.to_owned(),
            rung: crossing.rung,
            at: now,
        };
        let ready = match crossing.rung {
            ChaseRung::EstimateNudge => crossing.task_id.as_ref().is_some_and(|id| {
                self.park_overrun(project, id, crossing.subject.as_deref(), &chase)
            }),
            ChaseRung::Escalate => crossing.task_id.as_ref().is_some_and(|id| {
                self.escalate_and_log(project, id, crossing.subject.as_deref(), &chase, now)
            }),
            ChaseRung::WaitStall => crossing.task_id.as_ref().is_some_and(|id| {
                self.wait_stall_and_log(project, id, crossing.subject.as_deref(), &chase)
            }),
            _ => self.record_chase(&chase),
        };
        if !ready {
            return false;
        }
        // Test-only: another seat's move can land here, between the park
        // write and the send's re-check; the sweep holds no lock then. The
        // hook is taken before it runs, so the slot's guard is released
        // rather than held across the closure.
        #[cfg(any(test, feature = "testing"))]
        {
            let hook = self.chase_interleave.lock().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        // A seat can move the row after the park lands and before the words
        // leave, so the send is worth only while the park the message names
        // still stands. The check sits here rather than under the lock
        // across `to_seat`: a delivery dispatches into a session queue and
        // must not hold the task lock. A move after this instant is the
        // board's newest truth; the log entry stands, and the escalation
        // follows it only while the row still holds the ask - in progress,
        // or in this chase's own park.
        if crossing.rung == ChaseRung::EstimateNudge
            && !crossing.task_id.as_ref().is_some_and(|id| self.chase_park_stands(project, id))
        {
            return false;
        }
        let target = ladder(crossing, orchestrator, |seat| self.seat_is_live(seat));
        // A held prompt is accepted for the seat's successor: the seat was
        // reached, and the words run there.
        target.as_ref().is_some_and(|target| deliver.to_seat(target, &crossing.text).accepted())
    }

    /// Whether a `WaitStall` crossing still names a wait that stands, and
    /// its log entry, in one critical section.
    ///
    /// The task lock is held from the row read through the append, the lock
    /// every task move takes: a blocker ending or a wait restated between
    /// the sweep's board read and this write cannot have forgotten its
    /// `WaitStall` rows and then receive a stale firing for them. A
    /// dependency crossing stands while the waiter is Waiting on it and the
    /// named blocker is still in its `on` set and non-terminal; a
    /// legacy/resource/orchestrator crossing (`subject` None) stands while
    /// the waiter still holds that kind of wait.
    fn wait_stall_and_log(
        &self,
        project: &str,
        id: &TaskId,
        subject: Option<&str>,
        chase: &TaskChase,
    ) -> bool {
        let tasks = self.tasks.lock();
        let Some(task) = tasks.iter().find(|task| task.project_name == project && task.id == *id)
        else {
            return false;
        };
        if task.status != TaskStatus::Waiting {
            return false;
        }
        let Some(wait) = task.waiting_on.as_ref() else { return false };
        // A wait restated after the sweep pass began carries a fresh `since`
        // past the pass instant: the crossing was computed for the old wait.
        let wait_precedes_pass = wait.since.is_none_or(|since| since <= chase.at);
        let stands = wait_precedes_pass
            && match subject {
                Some(blocker_id) => {
                    let blocker_id = TaskId::from(blocker_id);
                    wait.kind == Some(WaitingKind::Dependency)
                        && wait.on.contains(&blocker_id)
                        && tasks
                            .iter()
                            .find(|held| held.project_name == project && held.id == blocker_id)
                            .is_some_and(|blocker| !blocker.status.is_terminal())
                }
                None => {
                    wait.kind == Some(WaitingKind::Resource)
                        || crate::tasks::parked_on_orchestrator(task)
                }
            };
        if !stands {
            return false;
        }
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else { return false };
        match crate::store::task_chases::append(db, std::slice::from_ref(chase)) {
            Ok(()) => true,
            Err(error) => {
                tracing::error!(
                    target: "forge_workspace::chase",
                    event_name = "chase_wait_stall_write_failed",
                    %project,
                    task_id = %id.as_str(),
                    subject = subject.unwrap_or("-"),
                    %error,
                    "persisting a wait-stall chase failed; the rung may fire again next pass",
                );
                false
            }
        }
    }

    /// Whether the row still holds the park a nudge wrote: the chase's
    /// marker on a waiting row, with the owner not having parked it.
    fn chase_park_stands(&self, project: &str, id: &TaskId) -> bool {
        self.tasks
            .lock()
            .iter()
            .find(|task| task.project_name == project && task.id == *id)
            .is_some_and(|task| {
                task.status == TaskStatus::Waiting
                    && task.waiting_on.as_ref().is_some_and(|wait| wait.replan && !wait.parked)
            })
    }

    /// Forget one thread's naming: its slate cleared, so the record goes
    /// with the state and the next drift is named at once.
    fn forget_drift(&self, project: &str, label: &str) {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else { return };
        if let Err(error) = crate::store::task_chases::forget(
            db,
            project,
            ChaseRung::Unaccounted,
            None,
            Some(label),
        ) {
            tracing::error!(
                target: "forge_workspace::chase",
                event_name = "chase_slate_forget_failed",
                %project,
                %label,
                %error,
                "forgetting a cleared thread's naming failed; its next drift may wait out \
                 the cadence",
            );
        }
    }

    /// One pass of the chase over every project: derive the crossings,
    /// walk the ladder for each, deliver, and record what fired. Returns
    /// how many messages reached a session.
    pub fn chase_sweep(&self, deliver: &dyn Deliver, now: SystemTime) -> usize {
        let mut delivered = 0;
        for view in self.list_projects() {
            let project = view.name.clone();
            let orchestrator = SessionSlot::orchestrator(&view.org, &project);
            let rows = self.board_rows(&project, now, crate::board::DEFAULT_STALE_SECS);
            let history = self.history_for_project(&project);
            let unaccounted = self.unaccounted(&project);
            let fired = self.chases_for_project(&project);
            // A thread that accounted clears its slate here and not in some
            // process's memory: the naming goes durably, so a recurrence
            // after a restart is named at once rather than waiting out the
            // cadence.
            for chase in &fired {
                if chase.rung == ChaseRung::Unaccounted
                    && let Some(label) = chase.subject.as_deref()
                    && !unaccounted.iter().any(|held| held == label)
                {
                    self.forget_drift(&project, label);
                }
            }
            let crossings = crossings(&orchestrator, &rows, &history, &unaccounted, &fired, now);
            for crossing in crossings {
                if self.deliver_crossing(deliver, &orchestrator, &project, &crossing, now) {
                    delivered += 1;
                }
            }
        }
        delivered
    }

    /// The instant a sweep pass runs at: the wall clock, unless a test has
    /// queued instants to drive the loop's two captures apart.
    fn sweep_now(&self) -> SystemTime {
        #[cfg(any(test, feature = "testing"))]
        if let Some(at) = self.sweep_clock.lock().pop_front() {
            return at;
        }
        SystemTime::now()
    }

    /// The wall-clock instant a write stamps with: the real clock, unless a
    /// test has fixed a synthetic one, which the sweep helper does so a
    /// synthetic pass still stamps its writes at the pass's instant.
    fn wall_now(&self) -> SystemTime {
        #[cfg(any(test, feature = "testing"))]
        if let Some(at) = *self.wall_clock.lock() {
            return at;
        }
        SystemTime::now()
    }

    /// Test-only: fix the wall clock writes stamp with.
    #[cfg(test)]
    pub(crate) fn set_test_wall_clock(&self, at: Option<SystemTime>) {
        *self.wall_clock.lock() = at;
    }

    /// Spawn the chase sweep: a background pass every
    /// [`CHASE_INTERVAL_SECS`] that delivers the crossings. The registry
    /// makes a second call a no-op; started once at boot. Mirrors
    /// [`Workspace::start_cron_scheduler`].
    pub fn start_chase_sweep(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let span = tracing::info_span!("chase_sweep");
        self.supervisor.spawn("chase_sweep", forge_supervise::Policy::backoff(), move || {
            let weak = weak.clone();
            let span = span.clone();
            async move {
                let period = std::time::Duration::from_secs(CHASE_INTERVAL_SECS);
                let mut interval =
                    tokio::time::interval_at(tokio::time::Instant::now() + period, period);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    let Some(workspace) = weak.upgrade() else {
                        return;
                    };
                    let now = workspace.sweep_now();
                    // The retention rides the same beat: a terminal tree
                    // leaves the live set once its window has passed,
                    // without anyone asking it to.
                    let retained = workspace.retain_terminal_rows(now);
                    if !retained.is_empty() {
                        tracing::debug!(
                            target: "forge_workspace::tasks",
                            retained = retained.len(),
                            "terminal task trees archived by retention",
                        );
                    }
                    // A project that opted into a connector refreshes its
                    // pull-request links on the same beat; a project with
                    // none does nothing here.
                    workspace.refresh_connectors(now).await;
                    // The sweep's own clock is captured after the refresh:
                    // a chase stamped from an earlier instant would predate
                    // the state it records by however long the refresh ran.
                    let now = workspace.sweep_now();
                    let delivered = workspace
                        .chase_sweep(&PromptDeliver { workspace: Arc::clone(&workspace) }, now);
                    if delivered > 0 {
                        tracing::debug!(
                            target: "forge_workspace::chase",
                            delivered,
                            "chase sweep delivered",
                        );
                    }
                }
            }
            .instrument(span)
        });
    }
}

/// The production delivery: a prompt into a live session, and the turn
/// its words draw as.
///
/// **A board delivery is queue-first like every other.** The prompt is
/// recorded in the core's queue and its row draws at the CLI's `started`, so
/// it enters the chat only when it is sent - not forged at dispatch, retracted
/// into the pile, and redrawn at the start, which is the bounce this cut
/// removes.
///
/// **The id keeps the machinery's prefix.** A reloaded transcript row is read
/// back by that prefix alone (`forge_nudge_`), so a board row read from disk
/// still draws as forge's own words rather than as the reader's.
///
/// The seat is already known live by the ladder, so a failed dispatch here is
/// a race, not a reason to spawn; the route's own refusal draws the words.
pub(crate) struct PromptDeliver {
    pub(crate) workspace: Arc<Workspace>,
}

impl Deliver for PromptDeliver {
    fn to_seat(&self, slot: &SessionSlot, text: &str) -> Delivery {
        let uuid = forge_sdk::request_id::next_forged_prompt_id();
        self.to_seat_with_id(slot, text, &uuid)
    }

    fn to_seat_with_id(&self, slot: &SessionSlot, text: &str, uuid: &str) -> Delivery {
        match self.workspace.dispatch_workspace_prompt_under(
            slot,
            text.to_owned(),
            crate::protocol::PromptSource::Board,
            uuid,
        ) {
            Ok(crate::workspace::PromptDisposition::Routed) => Delivery::Delivered,
            Ok(crate::workspace::PromptDisposition::Held) => Delivery::Held,
            Err(error) => Delivery::NoSession(error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use parking_lot::Mutex;
    use std::time::Duration;

    use super::*;
    use crate::protocol::SessionUpdate;
    use forge_primitives::tasks::{
        By, Estimate, LinkKind, Task, TaskId, TaskLink, TaskStatus, TaskTransition, Verify, Waiting,
    };
    use tempfile::tempdir;

    const PROJECT: &str = "proj";
    const WINDOW: u64 = 4 * 3600;

    fn epoch(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn fixture(dir: &std::path::Path) -> Arc<Workspace> {
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.to_owned());
        ws.seed_test_project(PROJECT, "/tmp/tp-chase");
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
            kind: forge_primitives::tasks::TaskKind::Finite,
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
            evidence: None,
            version: 0,
            archived_at: None,
            created_at: epoch(0),
            updated_at: epoch(0),
        }
    }

    /// One chase entry, as the sweep stamps it.
    fn chase(rung: ChaseRung, id: &str, subject: Option<&str>, at: u64) -> TaskChase {
        TaskChase {
            task_id: Some(TaskId::from(id)),
            subject: subject.map(str::to_owned),
            project_name: PROJECT.to_owned(),
            rung,
            at: epoch(at),
        }
    }

    fn running_over_estimate(ws: &Workspace, id: &str, owner: Option<&str>) {
        let mut row = task(id, TaskStatus::InProgress);
        row.estimate = Some(Estimate { words: "10s".to_owned(), secs: 10 });
        row.owner = owner.map(|label| SessionSlot::thread("TestOrg", PROJECT, label));
        row.updated_at = epoch(100);
        ws.seed_test_task(row);
        let guard = ws.db.lock();
        crate::store::task_history::append(
            guard.as_ref().expect("db"),
            &[TaskTransition {
                task_id: TaskId::from(id),
                project_name: PROJECT.to_owned(),
                from: Some(TaskStatus::Pending),
                to: TaskStatus::InProgress,
                at: epoch(10),
                by: By::System,
            }],
        )
        .expect("history");
    }

    #[derive(Default)]
    struct Recording {
        seen: Mutex<Vec<(SessionSlot, String)>>,
    }

    impl Deliver for Recording {
        fn to_seat(&self, slot: &SessionSlot, text: &str) -> Delivery {
            self.seen.lock().push((slot.clone(), text.to_owned()));
            Delivery::Delivered
        }
    }

    fn sweep(ws: &Arc<Workspace>, deliver: &dyn Deliver, now: u64) -> usize {
        // A write made during the pass stamps with the pass's synthetic
        // instant, so the timeline the test asserts stays one clock.
        ws.set_test_wall_clock(Some(epoch(now)));
        ws.chase_sweep(deliver, epoch(now))
    }

    /// An orchestrator seat behind a live session, so orchestrator-addressed rungs have
    /// somewhere to land. The returned receiver must be held for the
    /// stub to stay.
    fn live_orchestrator(
        ws: &Workspace,
    ) -> tokio::sync::mpsc::UnboundedReceiver<forge_primitives::AgentCommand> {
        ws.install_testing_stub(&SessionSlot::orchestrator("TestOrg", PROJECT))
    }

    /// A live thread in `project` holding no row: the shape the
    /// unaccounted rung names.
    fn thread_holding_no_row(ws: &Workspace, project: &str, label: &str) {
        let key = project_key(ws, project);
        ws.insert_live_thread(
            &key,
            crate::ThreadEntry {
                label: label.to_owned(),
                charter: "charter".to_owned(),
                slot: SessionSlot::thread("TestOrg", project, label),
                session_id: None,
                status: forge_primitives::ThreadLiveness::Running,
                spawned_at: epoch(0),
                spawned_by: SessionSlot::orchestrator("TestOrg", project),
                needs_tag: false,
                is_git_repo_at_spawn: false,
                cwd: None,
                diagnostic: None,
                kick: None,
            },
        );
    }

    fn project_key(ws: &Workspace, project: &str) -> crate::ProjectKey {
        ws.list_projects().into_iter().find(|v| v.name == project).expect("view").key.clone()
    }

    /// One status transition, durably logged, at a synthetic instant.
    fn append_transition(ws: &Workspace, id: &str, from: TaskStatus, to: TaskStatus, at: u64) {
        let guard = ws.db.lock();
        crate::store::task_history::append(
            guard.as_ref().expect("db"),
            &[TaskTransition {
                task_id: TaskId::from(id),
                project_name: PROJECT.to_owned(),
                from: Some(from),
                to,
                at: epoch(at),
                by: By::System,
            }],
        )
        .expect("history");
    }

    /// A delivery record a test can read its messages back from.
    trait Says {
        fn seen(&self) -> &Mutex<Vec<(SessionSlot, String)>>;
    }

    impl Says for Recording {
        fn seen(&self) -> &Mutex<Vec<(SessionSlot, String)>> {
            &self.seen
        }
    }

    /// A delivery that reads the workspace at the instant `to_seat` is
    /// called: the park a nudge names is asserted at the send, not after
    /// the sweep returns.
    #[derive(Default)]
    struct AtSend {
        ws: Option<Arc<Workspace>>,
        seen: Mutex<Vec<(SessionSlot, String)>>,
        parked_at_send: Mutex<Vec<bool>>,
    }

    impl AtSend {
        fn for_workspace(ws: &Arc<Workspace>) -> Self {
            Self { ws: Some(Arc::clone(ws)), ..Self::default() }
        }
    }

    impl Says for AtSend {
        fn seen(&self) -> &Mutex<Vec<(SessionSlot, String)>> {
            &self.seen
        }
    }

    impl Deliver for AtSend {
        fn to_seat(&self, slot: &SessionSlot, text: &str) -> Delivery {
            let parked = self.ws.as_ref().is_some_and(|ws| {
                ws.tasks_for_project(PROJECT).iter().any(|task| {
                    task.status == TaskStatus::Waiting
                        && task.waiting_on.as_ref().is_some_and(|wait| wait.replan && !wait.parked)
                })
            });
            self.parked_at_send.lock().push(parked);
            self.seen.lock().push((slot.clone(), text.to_owned()));
            Delivery::Delivered
        }
    }

    /// How many delivered messages carry `needle`.
    fn says(deliver: &impl Says, needle: &str) -> usize {
        deliver.seen().lock().iter().filter(|(_, text)| text.contains(needle)).count()
    }

    /// The fixture is over its estimate at `now`, so a rung that declines
    /// is declining on its own condition rather than on a missing fact.
    fn assert_over_at(ws: &Workspace, id: &str, now: u64) {
        let rows = ws.board_rows(PROJECT, epoch(now), WINDOW);
        let held = rows.iter().find(|held| held.task.id == TaskId::from(id)).expect("row");
        assert!(
            held.worked_secs > held.task.estimate.as_ref().expect("estimate").secs,
            "{id}: the fixture is over its estimate at {now}",
        );
    }

    /// The unaccounted rung is per project: one project's pass never
    /// makes another's namings fresh again. Regression for the sweep
    /// that re-fired every thread of every project on every pass.
    #[test]
    fn two_projects_through_one_sweep_are_named_once_each() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_project("other", "/tmp/tp-chase-other");
        let _orchestrator_rx = live_orchestrator(&ws);
        let _other_rx = ws.install_testing_stub(&SessionSlot::orchestrator("TestOrg", "other"));
        thread_holding_no_row(&ws, PROJECT, "w-1");
        thread_holding_no_row(&ws, "other", "w-2");
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, 100), 2, "one nudge per project");
        let seen = deliver.seen.lock();
        assert!(
            seen.iter().any(|(_, text)| text.contains("thread w-1 holds no row")),
            "proj's thread is named: {seen:?}",
        );
        assert!(
            seen.iter().any(|(_, text)| text.contains("thread w-2 holds no row")),
            "other's thread is named: {seen:?}",
        );
        drop(seen);

        assert_eq!(sweep(&ws, &deliver, 140), 0, "and neither repeats");
        assert_eq!(deliver.seen.lock().len(), 2, "still exactly the two namings");
    }

    /// An empty project - one holding no unaccounted thread - leaves
    /// the other projects' namings standing. Regression for the pass
    /// that wiped the whole memory whenever any project was empty.
    #[test]
    fn an_empty_project_does_not_wipe_another_projects_namings() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_project("empty", "/tmp/tp-chase-empty");
        let _orchestrator_rx = live_orchestrator(&ws);
        thread_holding_no_row(&ws, PROJECT, "w-1");
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, 100), 1, "the thread is named");
        assert_eq!(sweep(&ws, &deliver, 140), 0, "the empty pass says nothing");
        assert_eq!(deliver.seen.lock().len(), 1, "and the naming stands");
    }

    /// The drifted thread's naming repeats at the 30-minute cadence while
    /// it stays drifted.
    #[test]
    fn the_unaccounted_naming_repeats_at_its_cadence() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        thread_holding_no_row(&ws, PROJECT, "w-1");
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, 100), 1, "named on appearance");
        assert_eq!(sweep(&ws, &deliver, 100 + CHASE_CADENCE_SECS - 1), 0, "quiet inside it");
        assert_eq!(sweep(&ws, &deliver, 100 + CHASE_CADENCE_SECS), 1, "named again at it");
        assert_eq!(sweep(&ws, &deliver, 200 + CHASE_CADENCE_SECS), 0, "quiet again");
        assert_eq!(sweep(&ws, &deliver, 100 + 2 * CHASE_CADENCE_SECS), 1, "and at the next one");
    }

    /// The unaccounted naming states the purpose condition: message the
    /// thread or assign it a row, or despawn it only once the purpose it was
    /// spawned for is finished; a thread waiting on an open PR stays live,
    /// holding a row it owns on a resource wait naming that PR in `detail`
    /// or without a row.
    #[test]
    fn the_unaccounted_naming_states_the_purpose_condition() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        thread_holding_no_row(&ws, PROJECT, "w-1");
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, 100), 1, "the thread is named");
        let seen = deliver.seen.lock();
        let expected = format!(
            "task board: thread w-1 holds no row - message it or assign it a row, or despawn \
             it only once the purpose it was spawned for is finished; a thread waiting on an \
             open PR from its cut (an upstream or third-party PR it opened or submitted \
             included) stays live, holding a row it owns on a resource wait naming that PR \
             in `detail` or without a row, unless the cut closes - refused or abandoned.\
             {BOARD_SKILL_SUFFIX}"
        );
        assert_eq!(seen[0].1, expected, "the unaccounted naming states the full purpose condition",);
    }

    /// A thread that accounts resets its slate, durably: the naming goes
    /// off the log with the state, so a recurrence inside the old cadence
    /// is named at once - after a restart included, since the log is the
    /// only slate there is.
    #[test]
    fn a_cleared_unaccounted_thread_is_named_at_once_on_its_next_drift() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        thread_holding_no_row(&ws, PROJECT, "w-1");
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, 100), 1, "named on appearance");
        // The thread despawns: the state cleared, and the clearing pass
        // takes its naming off the log rather than off a process's memory.
        ws.remove_latest_thread(&project_key(&ws, PROJECT), "w-1");
        assert_eq!(sweep(&ws, &deliver, 150), 0, "nothing drifted");
        assert!(
            !ws.chases_for_project(PROJECT)
                .iter()
                .any(|chase| chase.rung == ChaseRung::Unaccounted),
            "the cleared thread's naming is gone from the log",
        );
        // It drifts again, inside the old cadence.
        thread_holding_no_row(&ws, PROJECT, "w-1");
        assert_eq!(sweep(&ws, &deliver, 200), 1, "the clear reset the slate");
    }

    /// The naming is durable: it lives on the log alone, so any pass - a
    /// fresh process's first included - reads it rather than re-firing
    /// inside the cadence.
    #[test]
    fn a_restart_inside_the_cadence_does_not_rename_the_thread() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        thread_holding_no_row(&ws, PROJECT, "w-1");
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, 100), 1, "named");
        assert!(
            ws.chases_for_project(PROJECT).iter().any(|chase| chase.rung == ChaseRung::Unaccounted
                && chase.subject.as_deref() == Some("w-1")),
            "and the naming is on the log, where a fresh process would read it",
        );
        assert_eq!(sweep(&ws, &deliver, 200), 0, "no pass re-names it inside the cadence");
        assert_eq!(
            sweep(&ws, &deliver, 100 + CHASE_CADENCE_SECS + 1),
            1,
            "the cadence runs off the logged naming",
        );
    }

    /// The 30-minute class on a rung with no floor: a stalled queue
    /// repeats at the cadence while it stays stalled.
    #[test]
    fn the_queue_stall_repeats_every_thirty_minutes() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Pending);
        row.updated_at = epoch(0);
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, WINDOW + 1), 1, "stalled: named");
        assert_eq!(sweep(&ws, &deliver, WINDOW + 1001), 0, "quiet inside the cadence");
        assert_eq!(sweep(&ws, &deliver, WINDOW + 1801), 1, "named again at it");
    }

    /// A failed row is named at the cadence while it stays failed, and a
    /// re-dispatch that fails again is a new occurrence - named at once,
    /// not held back by the window.
    #[test]
    fn a_failed_row_is_named_at_its_cadence_and_a_refail_is_a_new_occurrence() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Failed);
        row.updated_at = epoch(0);
        ws.seed_test_task(row);
        append_transition(&ws, "t-1", TaskStatus::Pending, TaskStatus::Failed, 100);
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, 100), 1, "the death is named");
        assert_eq!(sweep(&ws, &deliver, 1000), 0, "quiet inside the cadence");
        assert_eq!(sweep(&ws, &deliver, 1901), 1, "named again at it");
        // Re-dispatched and failed again: a new occurrence.
        append_transition(&ws, "t-1", TaskStatus::Pending, TaskStatus::InProgress, 5000);
        append_transition(&ws, "t-1", TaskStatus::InProgress, TaskStatus::Failed, 5000);
        assert_eq!(sweep(&ws, &deliver, 5010), 1, "the new failure is named at once");
    }

    /// The overrun nudge is once per estimate: a row moved back in progress
    /// with a restated estimate of a different duration arms it again.
    #[test]
    fn a_restated_estimate_arms_the_overrun_nudge_again() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        running_over_estimate(&ws, "t-1", None);
        let deliver = Recording::default();

        sweep(&ws, &deliver, 200);
        assert_eq!(says(&deliver, "has worked"), 1, "named once: {:?}", deliver.seen.lock());
        sweep(&ws, &deliver, 400);
        assert_eq!(says(&deliver, "has worked"), 1, "never twice for one estimate");
        // The owner moves it back in progress with a restated estimate; the
        // row is still being worked and still over the new one.
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            task.status = TaskStatus::InProgress;
            task.estimate = Some(Estimate { words: "1m".to_owned(), secs: 60 });
        })
        .expect("no refusal")
        .expect("the row is there");
        sweep(&ws, &deliver, 500);
        assert_eq!(
            says(&deliver, "has worked"),
            2,
            "the restated estimate is a new occurrence: {:?}",
            deliver.seen.lock(),
        );
        sweep(&ws, &deliver, 700);
        assert_eq!(says(&deliver, "has worked"), 2, "once per estimate, not per sweep");
    }

    /// The escalation fires once per estimate, a cadence after the ask,
    /// while the row is still being worked.
    #[test]
    fn the_escalation_fires_once_after_the_ask_waits_out_the_cadence() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        running_over_estimate(&ws, "t-1", Some("w-1"));
        let deliver = Recording::default();

        // The ask lands at once; the escalation waits the cadence from it.
        sweep(&ws, &deliver, 200);
        assert_eq!(says(&deliver, "It is parked:"), 1, "{:?}", deliver.seen.lock());
        assert_eq!(says(&deliver, "the re-plan ask was raised"), 0, "not yet");
        assert!(
            ws.chases_for_project(PROJECT)
                .iter()
                .any(|chase| chase.rung == ChaseRung::EstimateNudge),
            "the ask is logged, not only delivered: {:?}",
            ws.chases_for_project(PROJECT),
        );
        // The ask parked it, and the owner moves it back in progress without
        // re-planning: the row is being worked and still over.
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            task.status = TaskStatus::InProgress;
        })
        .expect("no refusal")
        .expect("the row is there");
        // One second inside the cadence is still too soon.
        sweep(&ws, &deliver, 200 + CHASE_CADENCE_SECS - 1);
        assert_eq!(
            says(&deliver, "the re-plan ask was raised"),
            0,
            "inside the cadence: {:?}",
            deliver.seen.lock(),
        );
        assert!(
            ws.chases_for_project(PROJECT).iter().all(|chase| chase.rung != ChaseRung::Escalate),
            "no escalation is logged inside the cadence: {:?}",
            ws.chases_for_project(PROJECT),
        );
        sweep(&ws, &deliver, 200 + CHASE_CADENCE_SECS);
        assert_eq!(
            says(&deliver, "the re-plan ask was raised"),
            1,
            "the orchestrator hears once the ask waited: {:?}",
            deliver.seen.lock(),
        );
        // The owner has answered by moving it back in progress, so the
        // words must not call them silent: they name the row's state and
        // the ask's age, the two facts the gate reads. The age and the
        // worked figure are the real ones, not a constant: the ask fired at
        // 200 and the sweep is one cadence later, and the parse closed the
        // worked interval at the park.
        let seen = deliver.seen.lock();
        assert!(
            seen.iter()
                .filter(|(_, text)| text.contains("the re-plan ask was raised"))
                .all(|(_, text)| !text.contains("unanswered")),
            "the escalation claims no answer the gate never read: {seen:?}",
        );
        assert!(
            seen.iter().any(|(_, text)| text.contains("the re-plan ask was raised 30m ago")),
            "the age is the ask's own: {seen:?}",
        );
        assert!(
            seen.iter().any(|(_, text)| text.contains("it is at 3m")),
            "and the worked figure is the row's: {seen:?}",
        );
        drop(seen);
        sweep(&ws, &deliver, 200 + 4 * CHASE_CADENCE_SECS);
        assert_eq!(
            says(&deliver, "the re-plan ask was raised"),
            1,
            "and the chase stops after that, however long the overrun holds",
        );
    }

    /// A backwards clock step never prints an absurd age: an ask stamped
    /// after the sweep's own clock still fires the gate - the saturation is
    /// what keeps a skew from silencing a rung - but its words say 0s.
    #[test]
    fn the_escalation_words_clamp_a_future_ask_to_zero() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        running_over_estimate(&ws, "t-1", None);
        ws.record_chase(&chase(ChaseRung::EstimateNudge, "t-1", Some("10"), 1_000));
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, 500), 1, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        assert!(
            seen.iter().any(|(_, text)| text.contains("the re-plan ask was raised 0s ago")),
            "the words clamp the future stamp: {seen:?}",
        );
        assert!(
            seen.iter().all(|(_, text)| !text.contains("5124095576030431h")),
            "and never print the saturating age: {seen:?}",
        );
        // A second worked figure on a different fixture: the value is the
        // row's own, not a constant shared with the 3m cadence case.
        assert!(
            seen.iter().any(|(_, text)| text.contains("it is at 8m")),
            "the worked figure is the row's own: {seen:?}",
        );
    }

    /// The chase's own park is not an answer: the nudge parks an overrun row
    /// waiting on its owner, and if nobody picks it up the orchestrator hears the
    /// escalation at the cadence, once per estimate. The park is not chased
    /// as a resource stall - the chase does not chase its own park.
    #[test]
    fn an_unanswered_auto_park_escalates_to_the_orchestrator_once() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        running_over_estimate(&ws, "t-1", Some("w-1"));
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, 200), 1, "the owner is asked");
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        assert_eq!(held.status, TaskStatus::Waiting, "the ask parked it");
        let wait = held.waiting_on.as_ref().expect("a wait holds");
        assert!(wait.replan, "the park is the chase's own");
        assert!(!wait.parked, "not the owner's deferral");
        assert_eq!(says(&deliver, "the re-plan ask was raised"), 0, "not yet");
        // The park closed the row's in-progress interval, so the row is
        // still over when the escalation's cadence comes due.
        assert_over_at(&ws, "t-1", 200 + CHASE_CADENCE_SECS);
        assert!(
            ws.chases_for_project(PROJECT)
                .iter()
                .any(|chase| chase.rung == ChaseRung::EstimateNudge),
            "the ask is logged, not only delivered: {:?}",
            ws.chases_for_project(PROJECT),
        );

        // Inside the cadence the ask is still fresh: nothing escalates.
        assert_eq!(sweep(&ws, &deliver, 200 + CHASE_CADENCE_SECS - 1), 0, "not yet");
        assert!(
            ws.chases_for_project(PROJECT).iter().all(|chase| chase.rung != ChaseRung::Escalate),
            "no escalation is logged inside the cadence: {:?}",
            ws.chases_for_project(PROJECT),
        );
        assert_eq!(
            sweep(&ws, &deliver, 200 + CHASE_CADENCE_SECS),
            1,
            "the ask went unanswered: the orchestrator hears once",
        );
        let seen = deliver.seen.lock();
        assert!(
            seen.iter().any(|(seat, text)| seat == &SessionSlot::orchestrator("TestOrg", PROJECT)
                && text.contains("the re-plan ask was raised")),
            "the escalation reaches the orchestrator: {seen:?}",
        );
        assert!(
            !seen.iter().any(|(_, text)| text.contains("unanswered")),
            "the message claims no answer the gate never read: {seen:?}",
        );
        assert!(
            !seen.iter().any(|(_, text)| text.contains("has waited")),
            "the chase does not chase its own park as a resource stall: {seen:?}",
        );
        drop(seen);
        assert_eq!(
            sweep(&ws, &deliver, 200 + 4 * CHASE_CADENCE_SECS),
            0,
            "once per estimate, however long the park holds",
        );
    }

    /// A restate that leaves a chase park still over has no ask to
    /// escalate: the resource rung surfaces it at its cadence, once.
    #[test]
    fn a_restated_chase_park_still_over_surfaces_on_the_resource_rung() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        running_over_estimate(&ws, "t-1", Some("w-1"));
        let deliver = Recording::default();

        sweep(&ws, &deliver, 200);
        assert_eq!(says(&deliver, "It is parked:"), 1, "{:?}", deliver.seen.lock());
        // The owner restates the estimate below the frozen worked time and
        // leaves the row in the park: still over, but the ask names the old
        // estimate, so neither the nudge nor the escalation can fire.
        let now = 200 + WINDOW + 1;
        let rows = ws.board_rows(PROJECT, epoch(now), WINDOW);
        let held = rows.iter().find(|held| held.task.id == TaskId::from("t-1")).expect("row");
        let restated = held.worked_secs - 1;
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            task.estimate = Some(Estimate { words: "most of it".to_owned(), secs: restated });
        })
        .expect("no refusal")
        .expect("the row is there");
        assert_over_at(&ws, "t-1", now);
        assert!(
            ws.chases_for_project(PROJECT)
                .iter()
                .any(|chase| chase.rung == ChaseRung::EstimateNudge),
            "the old ask is logged",
        );

        assert_eq!(
            sweep(&ws, &deliver, now),
            1,
            "the stall surfaces the stranded park: {:?}",
            deliver.seen.lock(),
        );
        let seen = deliver.seen.lock();
        assert!(
            seen.iter().any(|(seat, text)| seat == &SessionSlot::orchestrator("TestOrg", PROJECT)
                && text.contains("on a resource")),
            "the resource rung reaches the orchestrator: {seen:?}",
        );
        drop(seen);
        assert_eq!(
            says(&deliver, "the re-plan ask was raised"),
            0,
            "the old ask cannot escalate the new estimate",
        );
        assert!(
            ws.chases_for_project(PROJECT).iter().all(|chase| chase.rung != ChaseRung::Escalate),
            "no escalation is logged: {:?}",
            ws.chases_for_project(PROJECT),
        );
        // Inside the stall's cadence it does not repeat.
        assert_eq!(sweep(&ws, &deliver, now + CHASE_CADENCE_SECS - 1), 0, "once per cadence");
    }

    /// A chase park the restate has covered is quiet: the wait's age alone
    /// must not draw the stall the marker exists to prevent.
    #[test]
    fn a_chase_park_that_is_no_longer_over_draws_no_stall() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Waiting);
        row.estimate = Some(Estimate { words: "1m".to_owned(), secs: 60 });
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Resource),
            detail: Some(
                "over its estimate: re-plan it - rescope, split, or close it with the reason"
                    .to_owned(),
            ),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: true,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        row.updated_at = epoch(30);
        ws.seed_test_task(row);
        append_transition(&ws, "t-1", TaskStatus::Pending, TaskStatus::InProgress, 10);
        append_transition(&ws, "t-1", TaskStatus::InProgress, TaskStatus::Waiting, 30);
        // Worked 20s against a 60s estimate: not over, but the wait is past
        // the window, so only the marker keeps the stall away.
        let rows = ws.board_rows(PROJECT, epoch(WINDOW + 1), WINDOW);
        let held = rows.iter().find(|held| held.task.id == TaskId::from("t-1")).expect("row");
        assert!(held.marks.overdue, "the wait is past the window");
        assert!(
            held.worked_secs <= held.task.estimate.as_ref().expect("estimate").secs,
            "the estimate covers the work",
        );
        let deliver = Recording::default();

        assert_eq!(
            sweep(&ws, &deliver, WINDOW + 1),
            0,
            "the marker keeps it quiet: {:?}",
            deliver.seen.lock(),
        );
        assert!(
            ws.chases_for_project(PROJECT).iter().all(|chase| chase.rung != ChaseRung::WaitStall),
            "no stall is logged: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// A restate that covers the worked time clears the chase park's
    /// overrun detail: the board must not keep claiming an overrun the new
    /// estimate retired.
    #[test]
    fn a_restate_that_covers_the_work_clears_the_parks_overrun_detail() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        running_over_estimate(&ws, "t-1", Some("w-1"));
        let deliver = Recording::default();

        sweep(&ws, &deliver, 200);
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        let wait = held.waiting_on.as_ref().expect("a wait holds");
        assert!(
            wait.detail.as_deref().is_some_and(|detail| detail.contains("over its estimate")),
            "the park starts with the overrun detail: {:?}",
            wait.detail,
        );
        let now = 200 + WINDOW + 1;
        let rows = ws.board_rows(PROJECT, epoch(now), WINDOW);
        let held = rows.iter().find(|held| held.task.id == TaskId::from("t-1")).expect("row");
        let worked = held.worked_secs;
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            task.estimate =
                Some(Estimate { words: "the rest of the day".to_owned(), secs: worked + 1 });
        })
        .expect("no refusal")
        .expect("the row is there");
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        let wait = held.waiting_on.as_ref().expect("a wait holds");
        assert!(wait.replan, "the park stands");
        assert_eq!(wait.detail, None, "the retired overrun is no longer drawn");
    }

    /// The escalation follows only the ask the chase wrote: a wait the user
    /// owns is never escalated, however far past its estimate the row's
    /// worked time is and however old the logged ask is. The ask is the real
    /// nudge, so the log carries the subject the production chase armed.
    #[test]
    fn a_user_parked_wait_never_escalates() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        running_over_estimate(&ws, "t-1", Some("w-1"));
        let deliver = Recording::default();

        // The real ask lands and parks the row.
        sweep(&ws, &deliver, 200);
        assert_eq!(says(&deliver, "It is parked:"), 1, "{:?}", deliver.seen.lock());
        // The owner converts the wait to the user's own backlog.
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            task.waiting_on = Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some("backlog at the user's word".to_owned()),
                on: Vec::new(),
                verification: false,
                parked: true,
                replan: false,
                question: None,
                due: None,
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
                since: Some(epoch(200)),
                raised_at: None,
            });
        })
        .expect("no refusal")
        .expect("the row is there");
        assert_over_at(&ws, "t-1", 200 + CHASE_CADENCE_SECS);
        let before = deliver.seen.lock().len();

        sweep(&ws, &deliver, 200 + CHASE_CADENCE_SECS);
        assert_eq!(
            says(&deliver, "the re-plan ask was raised"),
            0,
            "a user wait is never escalated: {:?}",
            deliver.seen.lock(),
        );
        assert_eq!(deliver.seen.lock().len(), before, "the owner's wait is left alone");
        assert!(
            ws.chases_for_project(PROJECT).iter().all(|chase| chase.rung != ChaseRung::Escalate),
            "no escalation is logged for a wait that is not the chase's: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// A dependency wait is never escalated off an overrun ask either: the
    /// blocker's owner hears the wait's own rung instead, and that positive
    /// control keeps the silence from being a missing chase.
    #[test]
    fn a_dependency_wait_never_escalates() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        running_over_estimate(&ws, "t-waiter", Some("w-1"));
        let deliver = Recording::default();

        // The real ask lands and parks the row.
        sweep(&ws, &deliver, 200);
        assert_eq!(says(&deliver, "It is parked:"), 1, "{:?}", deliver.seen.lock());
        // The owner converts the wait to a dependency on another row, kept
        // fresh so the blocker's own stuck rung stays out of the count.
        let blocker_slot = SessionSlot::thread("TestOrg", PROJECT, "w-blocker");
        let _blocker_rx = ws.install_testing_stub(&blocker_slot);
        let mut blocker = task("t-blocker", TaskStatus::InProgress);
        blocker.owner = Some(blocker_slot.clone());
        blocker.updated_at = epoch(200 + CHASE_CADENCE_SECS - 60);
        ws.seed_test_task(blocker);
        ws.update_task(PROJECT, &TaskId::from("t-waiter"), By::System, |task| {
            task.waiting_on = Some(Waiting {
                kind: Some(WaitingKind::Dependency),
                detail: None,
                on: vec![TaskId::from("t-blocker")],
                verification: false,
                parked: false,
                replan: false,
                question: None,
                due: None,
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
                since: Some(epoch(200)),
                raised_at: None,
            });
        })
        .expect("no refusal")
        .expect("the row is there");
        assert_over_at(&ws, "t-waiter", 200 + CHASE_CADENCE_SECS);
        let before = deliver.seen.lock().len();

        assert_eq!(
            sweep(&ws, &deliver, 200 + CHASE_CADENCE_SECS),
            1,
            "the blocker hears the wait's own rung: {:?}",
            deliver.seen.lock(),
        );
        let seen = deliver.seen.lock();
        assert_eq!(seen.len(), before + 1, "exactly one more message");
        let (seat, text) = seen.last().expect("the message");
        assert_eq!(seat, &blocker_slot, "the blocker's owner hears it");
        assert!(
            text.contains("on \"subject t-blocker\""),
            "the wait rung names the blocker: {text}",
        );
        assert!(
            !text.contains("your"),
            "and no part of it addresses the reader as the blocker's author: {text}",
        );
        drop(seen);
        assert_eq!(says(&deliver, "the re-plan ask was raised"), 0, "and no escalation is said");
        assert!(
            ws.chases_for_project(PROJECT).iter().all(|chase| chase.rung != ChaseRung::Escalate),
            "no escalation is logged for a dependency wait: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// **An orchestrator wait is the orchestrator's to answer.** Past its window the orchestrator
    /// hears the wait's own rung at the cadence, with the question, so the
    /// ask is answered rather than hunted for in prose.
    #[test]
    fn an_orchestrator_wait_is_chased_to_the_orchestrator_at_the_cadence() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Waiting);
        row.estimate = Some(Estimate { words: "1m".to_owned(), secs: 60 });
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Orchestrator),
            detail: None,
            question: Some("ship the additive shape?".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        row.updated_at = epoch(30);
        ws.seed_test_task(row);
        append_transition(&ws, "t-1", TaskStatus::Pending, TaskStatus::InProgress, 10);
        append_transition(&ws, "t-1", TaskStatus::InProgress, TaskStatus::Waiting, 30);
        let rows = ws.board_rows(PROJECT, epoch(WINDOW + 1), WINDOW);
        let held = rows.iter().find(|held| held.task.id == TaskId::from("t-1")).expect("row");
        assert!(held.marks.overdue, "the wait is past the window");
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, WINDOW + 1), 1, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        let (seat, text) = seen.last().expect("the message");
        assert_eq!(
            seat,
            &SessionSlot::orchestrator("TestOrg", PROJECT),
            "the orchestrator hears it"
        );
        assert!(text.contains("on your answer"), "the rung names whose ask it is: {text}");
        assert!(text.contains("ship the additive shape?"), "and carries the question: {text}");
        assert!(text.contains("or say why it has to stay open"), "and the reason door: {text}");
        drop(seen);
        assert!(
            ws.chases_for_project(PROJECT).iter().any(|chase| chase.rung == ChaseRung::WaitStall),
            "the stall is logged: {:?}",
            ws.chases_for_project(PROJECT),
        );
        assert_eq!(
            sweep(&ws, &deliver, WINDOW + 1 + CHASE_CADENCE_SECS - 1),
            0,
            "once per cadence",
        );
    }

    /// **A hand-over wait is custody, not a question.** Past its window the
    /// orchestrator hears the landing it owes; the nudge quotes no question
    /// and asks for no answer.
    #[test]
    fn a_hand_over_wait_is_chased_as_a_landing_not_an_answer() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Waiting);
        row.estimate = Some(Estimate { words: "1m".to_owned(), secs: 60 });
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Orchestrator),
            detail: Some("the cut's local head is ready".to_owned()),
            question: None,
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        row.updated_at = epoch(30);
        ws.seed_test_task(row);
        append_transition(&ws, "t-1", TaskStatus::Pending, TaskStatus::InProgress, 10);
        append_transition(&ws, "t-1", TaskStatus::InProgress, TaskStatus::Waiting, 30);
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, WINDOW + 1), 1, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        let (seat, text) = seen.last().expect("the message");
        assert_eq!(
            seat,
            &SessionSlot::orchestrator("TestOrg", PROJECT),
            "the orchestrator hears it"
        );
        assert!(
            text.contains("has been handed over and waits on the landing"),
            "the rung names the custody: {text}",
        );
        assert!(
            text.contains("anchor it with forge-anchor and land it with forge-land"),
            "the landing names both skills: {text}",
        );
        assert!(text.contains("or say why it has to stay open"), "{text}");
        assert!(text.contains("forge-board-sweep"), "the prompt names the board skill: {text}");
        assert!(!text.contains("on your answer"), "custody is not a question: {text}");
        assert!(!text.contains("no question stated"), "the absence is not quoted back: {text}");
    }

    /// Every task-board chase prompt names the skill that settles the board.
    #[test]
    fn chase_task_board_prompts_name_the_board_skill() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        thread_holding_no_row(&ws, PROJECT, "w-1");
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, 100), 1, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        let text = &seen[0].1;
        assert!(
            text.contains("forge-board-sweep"),
            "the task-board prompt names the board-sweep skill: {text}",
        );
        assert!(text.ends_with(BOARD_SKILL_SUFFIX), "and carries the shared suffix: {text}");
    }

    /// **An orchestrator wait inside its window is not chased.** The chase owns the
    /// overdue row; a stopped orchestrator's fresh wait is the drive's, and an orchestrator
    /// mid-turn's fresh wait is nobody's until one of those gates opens.
    #[test]
    fn a_fresh_orchestrator_wait_is_not_stall_chased() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Waiting);
        row.estimate = Some(Estimate { words: "1m".to_owned(), secs: 60 });
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Orchestrator),
            detail: None,
            question: Some("ship the additive shape?".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(WINDOW)),
            raised_at: None,
        });
        row.updated_at = epoch(WINDOW);
        ws.seed_test_task(row);
        append_transition(&ws, "t-1", TaskStatus::Pending, TaskStatus::InProgress, 10);
        append_transition(&ws, "t-1", TaskStatus::InProgress, TaskStatus::Waiting, 30);
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, WINDOW + 1), 0, "{:?}", deliver.seen.lock());
        assert!(
            deliver.seen.lock().is_empty(),
            "a fresh orchestrator wait is not the chase's to nag"
        );
    }

    /// An orchestrator wait the orchestrator parked by design is the orchestrator's own deferral:
    /// the chase leaves it alone.
    #[test]
    fn a_parked_orchestrator_wait_is_not_stall_chased() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Waiting);
        row.estimate = Some(Estimate { words: "1m".to_owned(), secs: 60 });
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Orchestrator),
            detail: None,
            question: Some("ship it?".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: true,
            replan: false,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        // Worked past the estimate on purpose: the worked-time half of
        // `overdue` does not exempt a parked wait, so `!parked` is the only
        // guard holding this crossing back. Deleting that guard reds here.
        row.updated_at = epoch(90);
        ws.seed_test_task(row);
        append_transition(&ws, "t-1", TaskStatus::Pending, TaskStatus::InProgress, 10);
        append_transition(&ws, "t-1", TaskStatus::InProgress, TaskStatus::Waiting, 90);
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, WINDOW + 1), 0, "{:?}", deliver.seen.lock());
        assert!(
            ws.chases_for_project(PROJECT).iter().all(|chase| chase.rung != ChaseRung::WaitStall),
            "no stall for a parked wait: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// An owner can park the chase's own park as their deferral. The marker
    /// survives, and the owner's park silences the escalation and the stall.
    #[test]
    fn an_owner_parked_chase_park_never_escalates() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        running_over_estimate(&ws, "t-1", Some("w-1"));
        let deliver = Recording::default();

        // The real ask lands and parks the row.
        sweep(&ws, &deliver, 200);
        assert_eq!(says(&deliver, "It is parked:"), 1, "{:?}", deliver.seen.lock());
        // The owner parks the chase's own wait as their deferral.
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            if let Some(wait) = task.waiting_on.as_mut() {
                wait.parked = true;
            }
        })
        .expect("no refusal")
        .expect("the row is there");
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        let wait = held.waiting_on.as_ref().expect("a wait holds");
        assert!(wait.replan, "the marker survives the owner's park");
        assert!(wait.parked, "the owner's park holds");
        assert_over_at(&ws, "t-1", 200 + CHASE_CADENCE_SECS);
        let before = deliver.seen.lock().len();

        assert_eq!(
            sweep(&ws, &deliver, 200 + CHASE_CADENCE_SECS),
            0,
            "the owner's park is left alone: {:?}",
            deliver.seen.lock(),
        );
        assert_eq!(deliver.seen.lock().len(), before, "nothing more is said");
        assert!(
            ws.chases_for_project(PROJECT).iter().all(|chase| chase.rung != ChaseRung::Escalate),
            "no escalation is logged for an owner-parked park: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// A terminal row over its estimate is never chased: a closed row's
    /// numbers are history. A failed row still draws its death.
    #[test]
    fn a_terminal_row_over_its_estimate_is_not_chased() {
        for status in [TaskStatus::Completed, TaskStatus::Canceled, TaskStatus::Failed] {
            let dir = tempdir().expect("tempdir");
            let ws = fixture(dir.path());
            let _orchestrator_rx = live_orchestrator(&ws);
            let mut row = task("t-1", status);
            row.estimate = Some(Estimate { words: "10s".to_owned(), secs: 10 });
            row.updated_at = epoch(100);
            ws.seed_test_task(row);
            append_transition(&ws, "t-1", TaskStatus::Pending, TaskStatus::InProgress, 10);
            append_transition(&ws, "t-1", TaskStatus::InProgress, status, 100);
            let rows = ws.board_rows(PROJECT, epoch(200), WINDOW);
            let held = rows.iter().find(|held| held.task.id == TaskId::from("t-1")).expect("row");
            assert!(
                held.worked_secs > held.task.estimate.as_ref().expect("estimate").secs,
                "{status:?}: the fixture is over its estimate",
            );
            let deliver = Recording::default();

            sweep(&ws, &deliver, 200);
            assert_eq!(
                says(&deliver, "estimate"),
                0,
                "{status:?}: no estimate text is delivered: {:?}",
                deliver.seen.lock(),
            );
            assert!(
                ws.chases_for_project(PROJECT)
                    .iter()
                    .all(|chase| chase.rung != ChaseRung::EstimateNudge),
                "{status:?}: no nudge is logged for a terminal row: {:?}",
                ws.chases_for_project(PROJECT),
            );
            if status == TaskStatus::Failed {
                assert_eq!(says(&deliver, "failed"), 1, "the death rung is the only delivery");
            } else {
                assert_eq!(deliver.seen.lock().len(), 0, "{status:?}: nothing is delivered");
            }

            // The ask landed while the row was being worked and the row
            // closed before the cadence ran out: the escalation reads the
            // logged ask.
            ws.record_chase(&TaskChase {
                task_id: Some(TaskId::from("t-1")),
                subject: Some("10".to_owned()),
                project_name: PROJECT.to_owned(),
                rung: ChaseRung::EstimateNudge,
                at: epoch(100),
            });
            assert!(
                ws.chases_for_project(PROJECT).iter().any(|chase| {
                    chase.rung == ChaseRung::EstimateNudge
                        && chase.task_id == Some(TaskId::from("t-1"))
                        && chase.subject.as_deref() == Some("10")
                }),
                "{status:?}: the logged ask is the escalation's precondition",
            );
            sweep(&ws, &deliver, 201 + CHASE_CADENCE_SECS);
            assert_eq!(
                says(&deliver, "estimate"),
                0,
                "{status:?}: no estimate text after the cadence: {:?}",
                deliver.seen.lock(),
            );
            assert!(
                ws.chases_for_project(PROJECT)
                    .iter()
                    .all(|chase| chase.rung != ChaseRung::Escalate),
                "{status:?}: no escalation is logged for a terminal row: {:?}",
                ws.chases_for_project(PROJECT),
            );
        }
    }

    /// The park refuses a row the owner already moved off `in_progress`:
    /// the board read and the park write are separate, so this guard keeps
    /// the chase from stamping its marker onto a wait it did not write.
    #[test]
    fn park_overrun_leaves_a_row_that_is_not_in_progress_alone() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut row = task("t-1", TaskStatus::Waiting);
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: Some("backlog at the user's word".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: true,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(30)),
            raised_at: None,
        });
        row.updated_at = epoch(30);
        ws.seed_test_task(row);

        assert!(
            !ws.park_overrun(
                PROJECT,
                &TaskId::from("t-1"),
                None,
                &chase(ChaseRung::EstimateNudge, "t-1", Some("10"), 200),
            ),
            "a row off in_progress is left alone",
        );
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        assert_eq!(held.status, TaskStatus::Waiting, "the owner's state stands");
        let wait = held.waiting_on.as_ref().expect("a wait holds");
        assert_eq!(wait.kind, Some(WaitingKind::User), "the owner's wait kind stands");
        assert!(wait.parked, "the owner's park stands");
        assert!(!wait.replan, "and it is not marked as the chase's");
        assert!(
            ws.history_for_project(PROJECT).is_empty(),
            "a refused park writes no history: {:?}",
            ws.history_for_project(PROJECT),
        );
        assert!(
            ws.chases_for_project(PROJECT).is_empty(),
            "and no ask is logged for a park that did not land: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// An in-progress row is parked, and the wait says the chase wrote it.
    /// The row, its transition and the ask are one write: with the park in
    /// place, all three are on the store - a park can never stand alone.
    #[test]
    fn park_overrun_parks_an_in_progress_row() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        running_over_estimate(&ws, "t-1", None);
        // The park stamps the instant it is written; fix it so the test can
        // name it.
        ws.set_test_wall_clock(Some(epoch(200)));

        assert!(
            ws.park_overrun(
                PROJECT,
                &TaskId::from("t-1"),
                Some("10"),
                &chase(ChaseRung::EstimateNudge, "t-1", Some("10"), 200),
            ),
            "the row is parked and its ask logged",
        );
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        assert_eq!(held.status, TaskStatus::Waiting, "the park moved it");
        let wait = held.waiting_on.as_ref().expect("a wait holds");
        assert_eq!(wait.kind, Some(WaitingKind::Resource), "the owner must act");
        assert!(wait.replan, "the chase wrote it");
        assert!(!wait.parked, "not the owner's deferral");
        let history = ws.history_for_project(PROJECT);
        let recorded = history
            .iter()
            .find(|transition| {
                transition.task_id == TaskId::from("t-1")
                    && transition.to == TaskStatus::Waiting
                    && transition.at == epoch(200)
            })
            .expect("the park is in the history, stamped when it was written");
        assert_eq!(recorded.from, Some(TaskStatus::InProgress), "it closes the worked interval");
        assert_eq!(recorded.by, By::System, "the core wrote the park");
        assert!(
            ws.chases_for_project(PROJECT).iter().any(|held| {
                held.rung == ChaseRung::EstimateNudge
                    && held.task_id == Some(TaskId::from("t-1"))
                    && held.at == epoch(200)
            }),
            "the ask landed with the park, at the same stamp: {:?}",
            ws.chases_for_project(PROJECT),
        );
        let stored = {
            let guard = ws.db.lock();
            crate::store::tasks::list(guard.as_ref().expect("db")).expect("the store reads")
        };
        let stored = stored
            .iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the parked row is persisted");
        assert_eq!(stored.status, TaskStatus::Waiting, "the store holds the park");
        assert!(stored.waiting_on.as_ref().expect("a wait holds").replan, "and its marker");
    }

    /// **The park is stamped when it is written, not with the pass's
    /// earlier clock.** A move that lands after the pass began sorts before
    /// the park, so the history reads the work up to the park and not an
    /// interval that never closed.
    #[test]
    fn a_move_after_the_pass_clock_sorts_before_the_park() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        running_over_estimate(&ws, "t-1", None);
        // The pass captured its clock here.
        ws.set_test_wall_clock(Some(epoch(200)));
        // Another seat moves the row out and back in after that capture;
        // its transitions are stamped with the real clock. A row entering
        // `waiting` states the wait it holds, so the waypoint carries one
        // the move back in drops.
        for status in [TaskStatus::Waiting, TaskStatus::InProgress] {
            ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
                task.status = status;
                if status == TaskStatus::Waiting {
                    task.waiting_on = Some(Waiting {
                        kind: Some(WaitingKind::Resource),
                        detail: Some("another seat's waypoint".to_owned()),
                        on: Vec::new(),
                        verification: false,
                        parked: false,
                        replan: false,
                        question: None,
                        due: None,
                        acknowledged_at: None,
                        snoozed: None,
                        expired_at: None,
                        since: Some(epoch(200)),
                        raised_at: None,
                    });
                }
            })
            .expect("no refusal")
            .expect("the row is there");
        }
        // The park takes a later instant of its own.
        let park_at = SystemTime::now() + Duration::from_secs(1);
        ws.set_test_wall_clock(Some(park_at));

        assert!(ws.park_overrun(
            PROJECT,
            &TaskId::from("t-1"),
            Some("10"),
            &chase(ChaseRung::EstimateNudge, "t-1", Some("10"), 200),
        ));
        let history = ws.history_for_project(PROJECT);
        assert_eq!(
            history.iter().map(|transition| transition.at).max(),
            Some(park_at),
            "the park is the newest transition, not the pass's earlier clock",
        );
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        assert_eq!(
            held.waiting_on.as_ref().and_then(|wait| wait.since),
            Some(park_at),
            "and the wait carries the same instant",
        );
    }

    /// The crossing's subject is checked with the park: an estimate
    /// restated since the board read names an overrun the row no longer
    /// has, so the park is refused and the ask with it.
    #[test]
    fn park_overrun_refuses_an_estimate_the_ask_does_not_name() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        running_over_estimate(&ws, "t-1", None);
        assert!(
            !ws.park_overrun(
                PROJECT,
                &TaskId::from("t-1"),
                Some("30"),
                &chase(ChaseRung::EstimateNudge, "t-1", Some("30"), 200),
            ),
            "the row's estimate is 10s, not the crossing's 30s",
        );
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        assert_eq!(held.status, TaskStatus::InProgress, "the row is left as it stands");
        assert!(held.waiting_on.is_none(), "no park is written for a refused ask");

        // The control: the subject the row's estimate names still parks it.
        assert!(
            ws.park_overrun(
                PROJECT,
                &TaskId::from("t-1"),
                Some("10"),
                &chase(ChaseRung::EstimateNudge, "t-1", Some("10"), 200),
            ),
            "the matching ask parks the row",
        );
    }

    /// The escalation gate takes the targeted history read: delivering an
    /// escalation walks no rows of the whole-project read, while a board
    /// read - the path it replaced - does.
    #[test]
    fn the_escalation_gate_walks_no_whole_project_history() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        running_over_estimate(&ws, "t-1", None);
        // A second row's history, so a whole-project read has rows to walk.
        append_transition(&ws, "t-2", TaskStatus::Pending, TaskStatus::InProgress, 10);
        ws.record_chase(&chase(ChaseRung::EstimateNudge, "t-1", Some("10"), 100));
        let walked = || {
            let guard = ws.db.lock();
            guard.as_ref().expect("db").project_history_rows()
        };
        let before = walked();
        let crossing = Crossing {
            rung: ChaseRung::Escalate,
            task_id: Some(TaskId::from("t-1")),
            subject: Some("10".to_owned()),
            seat: Some(SessionSlot::orchestrator("TestOrg", PROJECT)),
            text: "task board: \"subject t-1\" passed its estimate of 10s.".to_owned(),
        };

        assert!(
            ws.deliver_crossing(
                &Recording::default(),
                &SessionSlot::orchestrator("TestOrg", PROJECT),
                PROJECT,
                &crossing,
                epoch(2_000),
            ),
            "the escalation holds and is logged",
        );
        assert_eq!(walked(), before, "the gate walks no whole-project history rows");

        // The control: the board read is the path it replaced, and it moves
        // the counter.
        let _ = ws.board_rows(PROJECT, epoch(2_000), WINDOW);
        assert!(walked() > before, "a board read walks the project's history");
    }

    /// The escalation gate takes no whole-project row read either: it locks
    /// the row set and reads its one row, cloning nothing, while the board
    /// read it replaced starts from `tasks_for_project` and clones them.
    #[test]
    fn the_escalation_gate_clones_no_project_rows() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        running_over_estimate(&ws, "t-1", None);
        let mut other = task("t-2", TaskStatus::Pending);
        other.updated_at = epoch(10);
        ws.seed_test_task(other);
        ws.record_chase(&chase(ChaseRung::EstimateNudge, "t-1", Some("10"), 100));
        let before = ws.cloned_task_rows();
        let crossing = Crossing {
            rung: ChaseRung::Escalate,
            task_id: Some(TaskId::from("t-1")),
            subject: Some("10".to_owned()),
            seat: Some(SessionSlot::orchestrator("TestOrg", PROJECT)),
            text: "task board: \"subject t-1\" passed its estimate of 10s.".to_owned(),
        };

        assert!(
            ws.deliver_crossing(
                &Recording::default(),
                &SessionSlot::orchestrator("TestOrg", PROJECT),
                PROJECT,
                &crossing,
                epoch(2_000),
            ),
            "the escalation holds and is logged",
        );
        assert_eq!(ws.cloned_task_rows(), before, "the gate clones no project rows");

        // The control: the board read is the path it replaced, and it clones
        // the project's rows.
        let _ = ws.board_rows(PROJECT, epoch(2_000), WINDOW);
        assert!(ws.cloned_task_rows() > before, "a board read clones the project's rows");
    }

    /// The send-time check reads the park the message names: it stands while
    /// the chase's marker sits on a waiting row the owner has not parked,
    /// and any of those moving takes it down.
    #[test]
    fn the_send_check_reads_the_park_the_message_names() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        running_over_estimate(&ws, "t-1", None);
        assert!(ws.park_overrun(
            PROJECT,
            &TaskId::from("t-1"),
            Some("10"),
            &chase(ChaseRung::EstimateNudge, "t-1", Some("10"), 200),
        ));
        assert!(
            ws.chase_park_stands(PROJECT, &TaskId::from("t-1")),
            "the park the words name stands after the write",
        );
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            task.status = TaskStatus::InProgress;
        })
        .expect("no refusal")
        .expect("the row is there");
        assert!(
            !ws.chase_park_stands(PROJECT, &TaskId::from("t-1")),
            "a moved row no longer holds the park",
        );

        // The wait itself, not only the status: the chase's marker must sit
        // on a waiting row the owner has not parked.
        assert!(ws.park_overrun(
            PROJECT,
            &TaskId::from("t-1"),
            Some("10"),
            &chase(ChaseRung::EstimateNudge, "t-1", Some("10"), 300),
        ));
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            if let Some(wait) = task.waiting_on.as_mut() {
                wait.parked = true;
            }
        })
        .expect("no refusal")
        .expect("the row is there");
        assert!(
            !ws.chase_park_stands(PROJECT, &TaskId::from("t-1")),
            "a wait the owner parked is not the park the nudge wrote",
        );
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            if let Some(wait) = task.waiting_on.as_mut() {
                wait.parked = false;
            }
        })
        .expect("no refusal")
        .expect("the row is there");
        assert!(
            ws.chase_park_stands(PROJECT, &TaskId::from("t-1")),
            "un-parked, the chase's own park stands again",
        );
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            if let Some(wait) = task.waiting_on.as_mut() {
                wait.replan = false;
            }
        })
        .expect("no refusal")
        .expect("the row is there");
        assert!(
            !ws.chase_park_stands(PROJECT, &TaskId::from("t-1")),
            "a wait without the chase's marker is not its park",
        );
    }

    /// A seat that moves the row between the park write and the send takes
    /// the nudge down with it: the send re-checks the park the words name.
    #[test]
    fn a_move_between_the_park_and_the_send_drops_the_nudge() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        running_over_estimate(&ws, "t-1", Some("w-1"));
        let mover = Arc::clone(&ws);
        *ws.chase_interleave.lock() = Some(Box::new(move || {
            mover
                .update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
                    task.status = TaskStatus::InProgress;
                })
                .expect("no refusal")
                .expect("the row is there");
        }));
        let deliver = Recording::default();

        assert_eq!(
            sweep(&ws, &deliver, 200),
            0,
            "a park that no longer stands sends nothing: {:?}",
            deliver.seen.lock(),
        );
        assert!(deliver.seen.lock().is_empty(), "no words leave: {:?}", deliver.seen.lock());
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        assert_eq!(held.status, TaskStatus::InProgress, "the owner's move stands");
        assert!(
            ws.chases_for_project(PROJECT)
                .iter()
                .any(|chase| chase.rung == ChaseRung::EstimateNudge),
            "the ask that fired is still logged: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// A nudge whose chase record cannot be written writes nothing at all.
    ///
    /// The park is a state the board draws and the message names, and the
    /// escalation follows the ask's own record. The park, its transition
    /// and the ask are one write, so a failed one leaves the row exactly as
    /// it stood and the next sweep derives the same ask again - no park
    /// ever waits with nothing to escalate it. No store is installed here,
    /// a boot that could not read the board, which is one real way the
    /// append fails.
    #[test]
    fn a_nudge_whose_chase_record_cannot_be_written_writes_nothing() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project(PROJECT, "/tmp/tp-chase");
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        let mut row = task("t-1", TaskStatus::InProgress);
        row.owner = Some(owner.clone());
        row.estimate = Some(Estimate { words: "10s".to_owned(), secs: 10 });
        row.updated_at = epoch(100);
        ws.seed_test_task(row);
        let crossing = Crossing {
            rung: ChaseRung::EstimateNudge,
            task_id: Some(TaskId::from("t-1")),
            subject: Some("10".to_owned()),
            seat: Some(owner),
            text: "task board: \"subject t-1\" has worked 20s against an estimate of 10s."
                .to_owned(),
        };
        let deliver = Recording::default();

        assert!(
            !ws.deliver_crossing(
                &deliver,
                &SessionSlot::orchestrator("TestOrg", PROJECT),
                PROJECT,
                &crossing,
                epoch(200),
            ),
            "an ask whose record was lost is not a delivery",
        );
        assert!(deliver.seen.lock().is_empty(), "nothing is said: {:?}", deliver.seen.lock());
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        assert_eq!(
            held.status,
            TaskStatus::InProgress,
            "the failed write left the row as it stood: no park stands with nothing to escalate it",
        );
        assert!(held.waiting_on.is_none(), "no wait is left behind: {:?}", held.waiting_on);
        assert!(
            ws.history_for_project(PROJECT).is_empty(),
            "and no park transition was written: {:?}",
            ws.history_for_project(PROJECT),
        );
        assert!(
            ws.chases_for_project(PROJECT).is_empty(),
            "nor an ask: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// A live-store write failure leaves the row, its history and the log
    /// untouched - one transaction, so no park can land without its ask -
    /// and the next sweep derives and lands the same ask once the store
    /// takes writes again.
    #[test]
    fn a_failed_park_write_leaves_the_row_and_the_log_untouched() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        running_over_estimate(&ws, "t-1", Some("w-1"));
        let deliver = Recording::default();
        let history_before = ws.history_for_project(PROJECT);
        {
            let guard = ws.db.lock();
            guard.as_ref().expect("db").fail_park_writes_for_test(true);
        }

        assert_eq!(sweep(&ws, &deliver, 200), 0, "the failed write delivers nothing");
        assert!(deliver.seen.lock().is_empty(), "and says nothing: {:?}", deliver.seen.lock());
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        assert_eq!(held.status, TaskStatus::InProgress, "the row is exactly as it stood");
        assert!(held.waiting_on.is_none(), "no park is written");
        assert_eq!(
            ws.history_for_project(PROJECT),
            history_before,
            "no park transition is written",
        );
        assert!(ws.chases_for_project(PROJECT).is_empty(), "and no ask is logged");

        // The store takes writes again: the next sweep derives the same ask.
        {
            let guard = ws.db.lock();
            guard.as_ref().expect("db").fail_park_writes_for_test(false);
        }
        assert_eq!(
            sweep(&ws, &deliver, 230),
            1,
            "the re-derived ask lands: {:?}",
            deliver.seen.lock(),
        );
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        assert_eq!(held.status, TaskStatus::Waiting, "the park lands");
        assert!(held.waiting_on.as_ref().expect("a wait holds").replan, "the chase's park");
        assert!(
            ws.chases_for_project(PROJECT).iter().any(|held| held.rung == ChaseRung::EstimateNudge),
            "and its ask is logged: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// A failure inside the park transaction after the row upsert rolls the
    /// row back with the rest: the store holds the row exactly as it stood,
    /// so a row can never land without its ask.
    #[test]
    fn a_failure_after_the_row_upsert_rolls_the_whole_park_back() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        running_over_estimate(&ws, "t-1", Some("w-1"));
        let deliver = Recording::default();
        let history_before = ws.history_for_project(PROJECT);
        let stored_before = {
            let guard = ws.db.lock();
            crate::store::tasks::list(guard.as_ref().expect("db")).expect("the store reads")
        };
        {
            let guard = ws.db.lock();
            guard.as_ref().expect("db").fail_park_after_upsert_for_test(true);
        }

        assert_eq!(sweep(&ws, &deliver, 200), 0, "the failed transaction delivers nothing");
        let stored = {
            let guard = ws.db.lock();
            crate::store::tasks::list(guard.as_ref().expect("db")).expect("the store reads")
        };
        assert_eq!(stored, stored_before, "the row upsert rolled back with the transaction");
        assert_eq!(
            ws.history_for_project(PROJECT),
            history_before,
            "and no park transition landed",
        );
        assert!(ws.chases_for_project(PROJECT).is_empty(), "and no ask is logged");

        // The store takes writes again: the same ask lands whole.
        {
            let guard = ws.db.lock();
            guard.as_ref().expect("db").fail_park_after_upsert_for_test(false);
        }
        assert_eq!(
            sweep(&ws, &deliver, 230),
            1,
            "the re-derived ask lands: {:?}",
            deliver.seen.lock(),
        );
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        assert_eq!(held.status, TaskStatus::Waiting, "the park lands");
        assert!(
            ws.chases_for_project(PROJECT).iter().any(|held| held.rung == ChaseRung::EstimateNudge),
            "with its ask",
        );
    }

    /// **Record before send, for every rung.** A rung whose log entry
    /// cannot be written sends nothing - the record is what keeps it from
    /// repeating - and the queue stall stands for the rungs that keep no
    /// state of their own.
    #[test]
    fn a_rung_whose_record_cannot_be_written_sends_nothing() {
        let dir = tempdir().expect("tempdir");
        // No store: the chase log cannot be written.
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project(PROJECT, "/tmp/tp-chase");
        let _orchestrator_rx = live_orchestrator(&ws);
        let crossing = Crossing {
            rung: ChaseRung::QueueStall,
            task_id: None,
            subject: None,
            seat: Some(SessionSlot::orchestrator("TestOrg", PROJECT)),
            text: "task board: \"a queued row\" has been ready and unowned - dispatch it."
                .to_owned(),
        };
        let deliver = Recording::default();

        assert!(
            !ws.deliver_crossing(
                &deliver,
                &SessionSlot::orchestrator("TestOrg", PROJECT),
                PROJECT,
                &crossing,
                epoch(200),
            ),
            "an unlogged rung is not a delivery",
        );
        assert!(deliver.seen.lock().is_empty(), "and nothing leaves: {:?}", deliver.seen.lock());
    }

    /// The log entry and the park both stand when the message leaves: an
    /// ask is never delivered without the record that stops it repeating,
    /// and never names a park the board does not show. The message's own
    /// `to_seat` reads both, so the assertion is the moment of the send,
    /// not the sweep's return.
    #[test]
    fn a_chase_is_logged_before_its_message_is_sent() {
        struct StateAtDelivery {
            ws: Arc<Workspace>,
            logged: Mutex<Option<bool>>,
            parked: Mutex<Option<bool>>,
        }
        impl Deliver for StateAtDelivery {
            fn to_seat(&self, _slot: &SessionSlot, _text: &str) -> Delivery {
                let logged = self
                    .ws
                    .chases_for_project(PROJECT)
                    .iter()
                    .any(|chase| chase.rung == ChaseRung::EstimateNudge);
                let parked = self
                    .ws
                    .tasks_for_project(PROJECT)
                    .into_iter()
                    .find(|task| task.id == TaskId::from("t-1"))
                    .is_some_and(|task| {
                        task.status == TaskStatus::Waiting
                            && task
                                .waiting_on
                                .as_ref()
                                .is_some_and(|wait| wait.replan && !wait.parked)
                    });
                *self.logged.lock() = Some(logged);
                *self.parked.lock() = Some(parked);
                Delivery::Delivered
            }
        }

        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        let mut row = task("t-1", TaskStatus::InProgress);
        row.owner = Some(owner.clone());
        row.estimate = Some(Estimate { words: "10s".to_owned(), secs: 10 });
        row.updated_at = epoch(100);
        ws.seed_test_task(row);
        let crossing = Crossing {
            rung: ChaseRung::EstimateNudge,
            task_id: Some(TaskId::from("t-1")),
            subject: Some("10".to_owned()),
            seat: Some(owner),
            text: "task board: \"subject t-1\" has worked 20s against an estimate of 10s."
                .to_owned(),
        };
        let deliver = StateAtDelivery {
            ws: Arc::clone(&ws),
            logged: Mutex::new(None),
            parked: Mutex::new(None),
        };

        assert!(ws.deliver_crossing(
            &deliver,
            &SessionSlot::orchestrator("TestOrg", PROJECT),
            PROJECT,
            &crossing,
            epoch(200),
        ));
        assert_eq!(
            *deliver.logged.lock(),
            Some(true),
            "the record is on the log before the message leaves",
        );
        assert_eq!(
            *deliver.parked.lock(),
            Some(true),
            "the park the words name stands at the moment they leave",
        );
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        assert_eq!(held.status, TaskStatus::Waiting, "the nudge's park is a state");
        assert!(held.waiting_on.as_ref().expect("a wait holds").replan, "the chase's own park");
        assert!(
            ws.chases_for_project(PROJECT).iter().any(|chase| {
                chase.rung == ChaseRung::EstimateNudge && chase.task_id == Some(TaskId::from("t-1"))
            }),
            "the ask is logged: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// The nudge is a park before it is a message: when the row moved off
    /// `in_progress` between the board read and the write, the crossing is
    /// neither sent nor recorded, so no ask names a park the board lacks.
    #[test]
    fn a_nudge_crossing_is_dropped_when_the_row_is_no_longer_in_progress() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        let mut row = task("t-1", TaskStatus::Waiting);
        row.owner = Some(owner.clone());
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: Some("backlog at the user's word".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: true,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(30)),
            raised_at: None,
        });
        row.updated_at = epoch(30);
        ws.seed_test_task(row);
        let crossing = Crossing {
            rung: ChaseRung::EstimateNudge,
            task_id: Some(TaskId::from("t-1")),
            subject: Some("10".to_owned()),
            seat: Some(owner),
            text: "task board: \"subject t-1\" has worked 20s against an estimate of 10s."
                .to_owned(),
        };
        let deliver = Recording::default();

        assert!(
            !ws.deliver_crossing(
                &deliver,
                &SessionSlot::orchestrator("TestOrg", PROJECT),
                PROJECT,
                &crossing,
                epoch(200),
            ),
            "the dropped ask is not a delivery",
        );
        assert!(deliver.seen.lock().is_empty(), "nothing is said");
        assert!(
            ws.chases_for_project(PROJECT).is_empty(),
            "and nothing is logged: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// **The nudge's subject reaches the park.** A crossing naming an
    /// estimate the row no longer holds neither parks nor logs; dropping
    /// the argument from the call would park the row regardless.
    #[test]
    fn a_nudge_crossing_with_a_stale_estimate_subject_is_dropped() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        running_over_estimate(&ws, "t-1", Some("w-1"));
        let crossing = Crossing {
            rung: ChaseRung::EstimateNudge,
            task_id: Some(TaskId::from("t-1")),
            subject: Some("30".to_owned()),
            seat: Some(owner),
            text: "task board: \"subject t-1\" has worked 20s against an estimate of 30s."
                .to_owned(),
        };
        let deliver = Recording::default();

        assert!(
            !ws.deliver_crossing(
                &deliver,
                &SessionSlot::orchestrator("TestOrg", PROJECT),
                PROJECT,
                &crossing,
                epoch(200),
            ),
            "the stale subject is not the row's ask",
        );
        assert!(deliver.seen.lock().is_empty(), "nothing is said");
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        assert_eq!(held.status, TaskStatus::InProgress, "and the row is not parked");
        assert!(held.waiting_on.is_none(), "no wait is written");
        assert!(
            ws.chases_for_project(PROJECT).is_empty(),
            "and no ask is logged: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// The escalation is only true while its row still holds the ask: a row
    /// that ended between the board read and the write is not escalated.
    #[test]
    fn an_escalation_crossing_is_dropped_when_the_row_no_longer_holds_it() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Canceled);
        row.estimate = Some(Estimate { words: "10s".to_owned(), secs: 10 });
        row.updated_at = epoch(100);
        ws.seed_test_task(row);
        append_transition(&ws, "t-1", TaskStatus::Pending, TaskStatus::InProgress, 10);
        append_transition(&ws, "t-1", TaskStatus::InProgress, TaskStatus::Canceled, 100);
        let crossing = Crossing {
            rung: ChaseRung::Escalate,
            task_id: Some(TaskId::from("t-1")),
            subject: Some("10".to_owned()),
            seat: Some(SessionSlot::orchestrator("TestOrg", PROJECT)),
            text: "task board: \"subject t-1\" passed its estimate of 10s - it is at 2m and \
                   the re-plan ask was raised 30m ago."
                .to_owned(),
        };
        let deliver = Recording::default();

        assert!(
            !ws.deliver_crossing(
                &deliver,
                &SessionSlot::orchestrator("TestOrg", PROJECT),
                PROJECT,
                &crossing,
                epoch(1_000),
            ),
            "the stale escalation is not a delivery",
        );
        assert!(deliver.seen.lock().is_empty(), "nothing is said");
        assert!(
            ws.chases_for_project(PROJECT).is_empty(),
            "and nothing is logged: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// The escalation gate reads the one row and its own transitions: a row
    /// whose worked time sits in two in-progress intervals still holds the
    /// ask, exactly as the board reads it - and an estimate the crossing
    /// does not name is not that ask.
    #[test]
    fn the_escalation_gate_reads_the_rows_own_worked_time() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        let mut row = task("t-1", TaskStatus::InProgress);
        // 55s: over the SUM of the row's two intervals (10 + 50), but over
        // neither interval alone, nor over the 10s since its last touch.
        row.estimate = Some(Estimate { words: "55s".to_owned(), secs: 55 });
        row.owner = Some(owner);
        row.updated_at = epoch(190);
        ws.seed_test_task(row);
        append_transition(&ws, "t-1", TaskStatus::Pending, TaskStatus::InProgress, 10);
        append_transition(&ws, "t-1", TaskStatus::InProgress, TaskStatus::Waiting, 20);
        append_transition(&ws, "t-1", TaskStatus::Waiting, TaskStatus::InProgress, 150);
        ws.record_chase(&TaskChase {
            task_id: Some(TaskId::from("t-1")),
            subject: Some("55".to_owned()),
            project_name: PROJECT.to_owned(),
            rung: ChaseRung::EstimateNudge,
            at: epoch(100),
        });
        let crossing = |subject: &str| Crossing {
            rung: ChaseRung::Escalate,
            task_id: Some(TaskId::from("t-1")),
            subject: Some(subject.to_owned()),
            seat: Some(SessionSlot::orchestrator("TestOrg", PROJECT)),
            text: "task board: \"subject t-1\" passed its estimate of 55s.".to_owned(),
        };
        let deliver = Recording::default();

        // The fixture only passes on the SUM: 10s in the first interval,
        // 50s into the second, and 10s since the last touch - each alone
        // under the 55s estimate, and only 10 + 50 over it. Swapping the
        // sum for the touch age reds the delivery below.
        assert!(
            ws.deliver_crossing(
                &deliver,
                &SessionSlot::orchestrator("TestOrg", PROJECT),
                PROJECT,
                &crossing("55"),
                epoch(200),
            ),
            "the row's own intervals still hold the ask",
        );
        assert_eq!(says(&deliver, "passed its estimate"), 1, "{:?}", deliver.seen.lock());
        assert!(
            !ws.deliver_crossing(
                &deliver,
                &SessionSlot::orchestrator("TestOrg", PROJECT),
                PROJECT,
                &crossing("30"),
                epoch(201),
            ),
            "an estimate the crossing does not name is not the ask",
        );
        assert_eq!(says(&deliver, "passed its estimate"), 1, "and nothing more is said");
    }

    /// **The escalation gate reads worked time with the row's status.** A
    /// waiting chase park whose history ends in an in-progress transition
    /// (the stamps inverted against the applied order) must not count that
    /// tail, or the gate finds the row over and escalates work that was
    /// never done. The in-progress control counts the tail and escalates.
    #[test]
    fn the_escalation_gate_counts_no_open_tail_on_a_waiting_park() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Waiting);
        row.estimate = Some(Estimate { words: "50s".to_owned(), secs: 50 });
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Resource),
            detail: Some(
                "over its estimate: re-plan it - rescope, split, or close it with the reason"
                    .to_owned(),
            ),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: true,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(10)),
            raised_at: None,
        });
        row.updated_at = epoch(10);
        ws.seed_test_task(row);
        append_transition(&ws, "t-1", TaskStatus::Pending, TaskStatus::InProgress, 10);
        append_transition(&ws, "t-1", TaskStatus::InProgress, TaskStatus::Waiting, 20);
        // Applied after the wait, stamped before it: the tail sorts last.
        append_transition(&ws, "t-1", TaskStatus::Waiting, TaskStatus::InProgress, 30);
        let crossing = Crossing {
            rung: ChaseRung::Escalate,
            task_id: Some(TaskId::from("t-1")),
            subject: Some("50".to_owned()),
            seat: Some(SessionSlot::orchestrator("TestOrg", PROJECT)),
            text: "task board: \"subject t-1\" passed its estimate of 50s.".to_owned(),
        };
        let deliver = Recording::default();

        // 10s of closed work; the 170s tail belongs to a wait.
        assert!(
            !ws.deliver_crossing(
                &deliver,
                &SessionSlot::orchestrator("TestOrg", PROJECT),
                PROJECT,
                &crossing,
                epoch(200),
            ),
            "a waiting park is not over on the tail alone",
        );
        assert!(deliver.seen.lock().is_empty(), "nothing is said");
        assert!(
            ws.chases_for_project(PROJECT).iter().all(|chase| chase.rung != ChaseRung::Escalate),
            "and nothing is logged",
        );

        // The same row in progress really is over: the tail is worked time.
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            task.status = TaskStatus::InProgress;
        })
        .expect("no refusal")
        .expect("the row is there");
        assert!(
            ws.deliver_crossing(
                &deliver,
                &SessionSlot::orchestrator("TestOrg", PROJECT),
                PROJECT,
                &crossing,
                epoch(200),
            ),
            "in progress, the tail counts and the row escalates",
        );
    }

    /// A row parked on the user - a decision wait, or the look's own
    /// verification park - untouched since `updated`. A verification park
    /// belongs to a row carrying its own gate (#2423).
    fn waiting_on_user(ws: &Workspace, id: &str, updated: u64, verification: bool) {
        let mut row = task(id, TaskStatus::Waiting);
        if verification {
            row.verify = Some(Verify::User);
        }
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification,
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
        row.updated_at = epoch(updated);
        ws.seed_test_task(row);
    }

    /// A wait the orchestrator parked by design - the user's own deferral - is left
    /// alone: no nudge, no repeat (#2423/D).
    #[test]
    fn a_parked_wait_is_left_alone() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Waiting);
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: Some("backlog at the user's word".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: true,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        row.updated_at = epoch(0);
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, WINDOW + 1), 0, "a parked wait is not the user's chase");
        assert!(deliver.seen.lock().is_empty());
        assert!(
            ws.chases_for_project(PROJECT)
                .iter()
                .all(|chase| chase.rung != ChaseRung::UserWaitDigest),
            "and no mark is left for it",
        );
    }

    /// A resource wait parked by design is left alone by the stall chase too;
    /// un-parked, its real age arms the stall and it fires at once (#2472).
    #[test]
    fn a_parked_wait_is_not_stall_chased() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Waiting);
        // The wait's own start, so un-parking restores an age the assertion
        // can name: the row's last edit is no longer what the age counts.
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Resource),
            detail: Some("needs the owner's dashboard".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: true,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(SystemTime::now()),
            raised_at: None,
        });
        row.updated_at = epoch(0);
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(
            sweep(&ws, &deliver, WINDOW + 1),
            0,
            "a parked wait is not a stall: {:?}",
            deliver.seen.lock(),
        );
        assert!(
            ws.chases_for_project(PROJECT).iter().all(|chase| chase.rung != ChaseRung::WaitStall),
            "and no WaitStall mark is left for it",
        );

        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            if let Some(wait) = task.waiting_on.as_mut() {
                wait.parked = false;
            }
        })
        .expect("no refusal")
        .expect("the row is there");
        let updated_at = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row survived")
            .updated_at;
        let later = updated_at + Duration::from_secs(WINDOW + 2);
        let later_secs =
            later.duration_since(SystemTime::UNIX_EPOCH).expect("the epoch is before it").as_secs();
        let rows = ws.board_rows(PROJECT, epoch(later_secs), WINDOW);
        let moved = rows.iter().find(|row| row.task.id == TaskId::from("t-1")).expect("the row");
        assert!(!moved.task.waiting_on.as_ref().expect("the wait holds").parked, "un-parked");
        assert!(
            moved.marks.overdue,
            "its real age is the stall again: status={:?} age={} updated={:?} now={:?} wait={:?}",
            moved.task.status,
            moved.updated_secs_ago,
            moved.task.updated_at,
            epoch(later_secs),
            moved.task.waiting_on,
        );
        assert_eq!(sweep(&ws, &deliver, later_secs), 1, "un-parked, the stall fires");
        let seen = deliver.seen.lock();
        assert_eq!(seen.len(), 1, "one WaitStall: {seen:?}");
        assert_eq!(
            seen[0].1,
            "task board: \"subject t-1\" has waited 4h on a resource - unblock it or change its \
             plan. Run forge-board-sweep to settle it.",
            "the WaitStall names the row, its age and the kind it waits on",
        );
    }

    /// **A wait on the user is never chased by the chase.** A decision and a
    /// look are the user's to give when they come back: however old, however
    /// many, no chase rung names them, no rung is logged for them, and a live
    /// orchestrator is not asked to confirm them. The drive names them to a
    /// stopped orchestrator on its own account.
    #[test]
    fn a_wait_on_the_user_is_never_chased() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        waiting_on_user(&ws, "t-1", 0, false);
        waiting_on_user(&ws, "t-2", 0, true);
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, WINDOW + 1), 0, "nothing is delivered for a user wait");
        assert!(deliver.seen.lock().is_empty(), "no seat is asked to act on it");
        assert_eq!(sweep(&ws, &deliver, WINDOW + 3600), 0, "and it stays quiet on the cadence");
        assert!(
            ws.chases_for_project(PROJECT).is_empty(),
            "no rung is logged for a wait on the user: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// A row waiting on the user, held by the orchestrator: `parked` is the orchestrator's
    /// own deferral of the ask.
    fn user_wait_for_orchestrator(ws: &Workspace, id: &str, parked: bool) {
        let mut row = task(id, TaskStatus::Waiting);
        row.owner = Some(SessionSlot::orchestrator("TestOrg", PROJECT));
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: Some("which shape".to_owned()),
            on: Vec::new(),
            verification: false,
            parked,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        row.updated_at = epoch(0);
        ws.seed_test_task(row);
    }

    /// A row waiting on another row, `on`.
    fn dependency_wait_on(ws: &Workspace, id: &str, owner: Option<SessionSlot>, on: &str) {
        let mut row = task(id, TaskStatus::Waiting);
        row.owner = owner;
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: None,
            on: vec![TaskId::from(on)],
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
        row.updated_at = epoch(0);
        ws.seed_test_task(row);
    }

    /// **A dependency wait onto a wait on the user is never chased.** The
    /// chase goes to the blocker's owner to end it, but the blocker is a
    /// question the user has not answered - the chain ends on the user,
    /// parked or not.
    #[test]
    fn a_dependency_wait_on_a_user_wait_is_never_chased() {
        for parked in [false, true] {
            let dir = tempdir().expect("tempdir");
            let ws = fixture(dir.path());
            let _orchestrator_rx = live_orchestrator(&ws);
            user_wait_for_orchestrator(&ws, "t-user", parked);
            dependency_wait_on(&ws, "t-dep", None, "t-user");
            let deliver = Recording::default();

            assert_eq!(
                sweep(&ws, &deliver, WINDOW + 1),
                0,
                "parked={parked}: {:?}",
                deliver.seen.lock(),
            );
            assert!(
                deliver.seen.lock().is_empty(),
                "no agent is asked to end the user's wait (parked={parked})",
            );
        }
    }

    /// **The chain is walked to its end.** A row waiting on a row that
    /// waits on the user is the same claim one step out, so neither link
    /// draws a chase.
    #[test]
    fn a_two_deep_dependency_chain_onto_a_user_wait_is_never_chased() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        user_wait_for_orchestrator(&ws, "t-user", false);
        dependency_wait_on(
            &ws,
            "t-mid",
            Some(SessionSlot::orchestrator("TestOrg", PROJECT)),
            "t-user",
        );
        dependency_wait_on(&ws, "t-dep", None, "t-mid");
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, WINDOW + 1), 0, "{:?}", deliver.seen.lock());
        assert!(deliver.seen.lock().is_empty(), "the chain ends on the user");
    }

    /// **A dependency chain that ends on an orchestrator wait is not the thread's to
    /// end either.** The orchestrator hears the blocker through the direct rung; the
    /// dependency rung must not send the blocker's owner after a row only
    /// the orchestrator can release.
    #[test]
    fn a_dependency_wait_on_an_orchestrator_wait_is_never_chased() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut blocker = task("t-orchestrator", TaskStatus::Waiting);
        blocker.owner = Some(SessionSlot::orchestrator("TestOrg", PROJECT));
        blocker.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Orchestrator),
            detail: None,
            question: Some("ship the additive shape?".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            // Fresh enough that only the dependency link could draw a
            // chase; the guard is the thing under test.
            since: Some(epoch(WINDOW)),
            raised_at: None,
        });
        blocker.updated_at = epoch(WINDOW);
        ws.seed_test_task(blocker);
        dependency_wait_on(&ws, "t-dep", None, "t-orchestrator");
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, WINDOW + 1), 0, "{:?}", deliver.seen.lock());
        assert!(deliver.seen.lock().is_empty(), "only the orchestrator can end its own wait");
    }

    /// The estimate crossing asks the owner once, ever - a later sweep
    /// with the same facts stays quiet because the rung is on the log.
    #[test]
    fn the_estimate_rung_fires_once_ever_per_row() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_project("proj", "/tmp/tp-chase"); // already seeded; harmless
        let key =
            ws.list_projects().into_iter().find(|v| v.name == PROJECT).expect("view").key.clone();
        ws.insert_live_thread(
            &key,
            crate::ThreadEntry {
                label: "w-1".to_owned(),
                charter: "charter".to_owned(),
                slot: SessionSlot::thread("TestOrg", PROJECT, "w-1"),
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
        running_over_estimate(&ws, "t-1", Some("w-1"));
        let deliver = AtSend::for_workspace(&ws);

        assert_eq!(sweep(&ws, &deliver, 100), 1, "one nudge");
        assert_eq!(
            *deliver.parked_at_send.lock(),
            vec![true],
            "the park the words name stands at the send",
        );
        let seen = deliver.seen.lock();
        assert_eq!(seen.len(), 1, "exactly one message: {seen:?}");
        assert_eq!(seen[0].0, SessionSlot::thread("TestOrg", PROJECT, "w-1"));
        assert!(seen[0].1.contains("subject t-1"), "the message names the row: {}", seen[0].1);
        assert!(
            seen[0].1.contains("It is parked: rescope it, split it, or close it"),
            "the ask names the re-plan the overrun owes: {}",
            seen[0].1,
        );
        drop(seen);
        let held = &ws.tasks_for_project(PROJECT)[0];
        assert_eq!(
            held.status,
            TaskStatus::Waiting,
            "the ask is a state: the row is parked waiting on its owner",
        );
        let wait = held.waiting_on.as_ref().expect("the park holds");
        assert!(wait.replan, "the park is the chase's own");
        assert!(!wait.parked, "and not the owner's deferral");

        assert_eq!(sweep(&ws, &deliver, 140), 0, "the rung never repeats");
        assert_eq!(deliver.seen.lock().len(), 1, "and nothing more was said");
    }

    /// A dead owner does not swallow the nudge: it lands with the orchestrator.
    #[test]
    fn a_dead_owners_nudge_goes_to_the_orchestrator() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        running_over_estimate(&ws, "t-1", Some("gone"));
        let deliver = AtSend::for_workspace(&ws);

        sweep(&ws, &deliver, 100);
        let parked_at_send = deliver.parked_at_send.lock();
        assert!(
            !parked_at_send.is_empty() && parked_at_send.iter().all(|parked| *parked),
            "the park the words name stands when the orchestrator hears them: {parked_at_send:?}",
        );
        drop(parked_at_send);
        let seen = deliver.seen.lock();
        let (_, words) = seen
            .iter()
            .find(|(seat, _)| seat == &SessionSlot::orchestrator("TestOrg", PROJECT))
            .expect("the orchestrator hears it");
        assert!(words.contains("It is parked:"), "the park is named: {words}");
        assert!(
            !words.contains("you"),
            "no part of the words addresses the orchestrator as the owner: {words}",
        );
        drop(seen);
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        assert_eq!(
            held.status,
            TaskStatus::Waiting,
            "the message names a park that landed, whoever hears it",
        );
        assert!(held.waiting_on.as_ref().expect("a wait holds").replan, "the chase's own park");
    }

    /// Every seat asleep: the rungs still fire into the log - the mark
    /// alone stands - and NOTHING is delivered and nothing is spawned.
    #[test]
    fn with_every_seat_asleep_the_rung_is_mark_only_and_nothing_spawns() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        running_over_estimate(&ws, "t-1", Some("gone"));
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, 100), 0, "nothing delivered");
        assert!(deliver.seen.lock().is_empty(), "no seat was reached");
        assert!(
            !ws.chases_for_project(PROJECT).is_empty(),
            "and the rung is still on the log, so it fired once and never repeats",
        );
    }

    /// Standing work is checked when its cadence comes due, counted from the
    /// row's last touch - a check IS a touch, so touching the row re-arms it.
    #[test]
    fn a_standing_row_is_checked_when_its_cadence_comes_due() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        let mut row = task("t-1", TaskStatus::InProgress);
        row.kind = forge_primitives::tasks::TaskKind::Standing;
        row.cadence = Some(Estimate { words: "1h".to_owned(), secs: 3_600 });
        row.owner = Some(owner.clone());
        row.updated_at = epoch(0);
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, 3_599), 0, "not due yet");
        assert_eq!(sweep(&ws, &deliver, 3_601), 1, "due: the owner is asked");
        let seen = deliver.seen.lock();
        assert_eq!(seen[0].0, owner, "the check goes to the row's owner");
        assert!(seen[0].1.contains("due for its check (every 1h)"), "{}", seen[0].1);
        drop(seen);
        assert_eq!(sweep(&ws, &deliver, 4_000), 0, "one ask per touch");

        // The owner checks it: the touch re-arms the cadence.
        ws.with_tasks_mut(|tasks| {
            let row = tasks.iter_mut().find(|task| task.id == TaskId::from("t-1")).expect("row");
            row.updated_at = epoch(4_000);
        });
        assert_eq!(sweep(&ws, &deliver, 4_100), 0, "a fresh touch is not due");
        assert_eq!(sweep(&ws, &deliver, 7_601), 1, "the next cadence is a new check");
    }

    /// An in-progress row with a LIVE owner and no movement is stuck, not
    /// gone: the owner is asked, and a new touch re-arms the ask.
    #[test]
    fn a_stuck_row_is_asked_about() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        let mut row = task("t-1", TaskStatus::InProgress);
        row.owner = Some(owner.clone());
        row.updated_at = epoch(0);
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, WINDOW), 0, "inside the band, no ask");
        assert_eq!(sweep(&ws, &deliver, WINDOW + 1), 1, "past it, the owner hears");
        let seen = deliver.seen.lock();
        assert_eq!(seen[0].0, owner);
        assert!(seen[0].1.contains("has not changed in"), "{}", seen[0].1);
        drop(seen);
        assert_eq!(sweep(&ws, &deliver, WINDOW + 1_000), 0, "one ask per last touch");
    }

    /// A connector's look at a link AFTER the row's last touch is new
    /// input: the owner is asked whether the row needs to move, once per
    /// check - a fresher check is a new fact.
    #[test]
    fn a_check_after_the_last_touch_is_new_input() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        let check_at = epoch(2_000);
        let mut row = task("t-1", TaskStatus::Pending);
        row.owner = Some(owner.clone());
        row.updated_at = epoch(1_000);
        row.links.push(forge_primitives::tasks::TaskLink {
            kind: forge_primitives::tasks::LinkKind::Pr,
            label: None,
            target: "https://example.invalid/pull/7".to_owned(),
            state: Some("merged".to_owned()),
            last_check: Some(forge_primitives::tasks::LinkCheck {
                at: check_at,
                changed_at: Some(check_at),
                state: Some("merged".to_owned()),
                head: Some("abc123".to_owned()),
                ci: Some("passing".to_owned()),
                problem: None,
            }),
            added_at: epoch(0),
        });
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, 3_000), 1, "the check is news");
        let seen = deliver.seen.lock();
        assert_eq!(seen[0].0, owner, "the owner is asked");
        assert!(seen[0].1.contains("pull/7"), "the link is named: {}", seen[0].1);
        assert!(seen[0].1.contains("merged; CI passing"), "with what it said: {}", seen[0].1);
        drop(seen);
        assert_eq!(sweep(&ws, &deliver, 3_100), 0, "one ask per check");

        // A check that found something DIFFERENT is a new fact: both the
        // read and the content move.
        ws.with_tasks_mut(|tasks| {
            let row = tasks.iter_mut().find(|task| task.id == TaskId::from("t-1")).expect("row");
            let check = row.links[0].last_check.as_mut().expect("check");
            check.at = epoch(3_200);
            check.changed_at = Some(epoch(3_200));
            check.state = Some("open".to_owned());
        });
        assert_eq!(sweep(&ws, &deliver, 3_300), 1, "the fresher check is asked about");
    }

    /// A dependency wait's chase goes to the BLOCKER's owner, never to the
    /// orchestrator by default: the blocker is the one who can end it.
    #[test]
    fn a_dependency_chase_goes_to_the_blocker() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let blocker_slot = SessionSlot::thread("TestOrg", PROJECT, "w-blocker");
        let _blocker_rx = ws.install_testing_stub(&blocker_slot);
        let mut blocker = task("t-blocker", TaskStatus::InProgress);
        blocker.owner = Some(blocker_slot.clone());
        blocker.updated_at = epoch(0);
        ws.seed_test_task(blocker);
        let mut waiter = task("t-waiter", TaskStatus::Waiting);
        waiter.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: None,
            on: vec![TaskId::from("t-blocker")],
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
        waiter.updated_at = epoch(0);
        ws.seed_test_task(waiter);
        let deliver = Recording::default();

        sweep(&ws, &deliver, WINDOW + 1);
        let seen = deliver.seen.lock();
        let stalled = seen
            .iter()
            .find(|(_, text)| text.contains("on \"subject t-blocker\""))
            .unwrap_or_else(|| panic!("no dependency chase: {seen:?}"));
        assert_eq!(stalled.0, blocker_slot, "the blocker's owner hears it");
        assert!(
            stalled.1.contains("\"subject t-waiter\""),
            "naming the waiting row: {}",
            stalled.1
        );
    }

    /// A waiting row is never estimate-chased: while it is not being worked
    /// its clock is stopped, so worked time past its estimate is not an
    /// ongoing overrun. Its real wait is still checked - the wait's own rung
    /// carries it - and the fixture really is over its estimate, so the
    /// estimate signals decline on the state rather than on a missing fact.
    #[test]
    fn a_waiting_row_is_never_estimate_chased() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Waiting);
        row.estimate = Some(Estimate { words: "10s".to_owned(), secs: 10 });
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Resource),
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
            since: Some(epoch(30)),
            raised_at: None,
        });
        row.updated_at = epoch(30);
        ws.seed_test_task(row);
        append_transition(&ws, "t-1", TaskStatus::Pending, TaskStatus::InProgress, 10);
        append_transition(&ws, "t-1", TaskStatus::InProgress, TaskStatus::Waiting, 30);
        let rows = ws.board_rows(PROJECT, epoch(WINDOW + 1), WINDOW);
        let held = rows.iter().find(|held| held.task.id == TaskId::from("t-1")).expect("row");
        assert!(
            held.worked_secs > held.task.estimate.as_ref().expect("estimate").secs,
            "the fixture worked past its estimate",
        );
        // The gate is the state: with `running` deleted at the nudge, the
        // park would refuse this row at delivery and the sweep would still
        // be silent. Read the crossings the state itself yields.
        let orchestrator = SessionSlot::orchestrator("TestOrg", PROJECT);
        let reached = crossings(&orchestrator, &rows, &[], &[], &[], epoch(WINDOW + 1));
        assert!(
            reached.iter().all(|crossing| crossing.rung != ChaseRung::EstimateNudge
                && crossing.rung != ChaseRung::Escalate),
            "neither estimate crossing is reached: {reached:?}",
        );
        assert_eq!(
            reached.iter().filter(|crossing| crossing.rung == ChaseRung::WaitStall).count(),
            1,
            "the wait's own crossing carries it: {reached:?}",
        );
        let deliver = Recording::default();

        assert_eq!(
            sweep(&ws, &deliver, WINDOW + 1),
            1,
            "the wait's own rung carries it: {:?}",
            deliver.seen.lock(),
        );
        let seen = deliver.seen.lock();
        assert!(
            seen.iter().any(|(seat, text)| seat == &SessionSlot::orchestrator("TestOrg", PROJECT)
                && text.contains("on a resource")),
            "the genuine resource wait is checked with the orchestrator: {seen:?}",
        );
        assert_eq!(
            seen.iter().filter(|(_, text)| text.contains("has worked")).count(),
            0,
            "no estimate nudge: {seen:?}",
        );
        assert_eq!(
            seen.iter().filter(|(_, text)| text.contains("the re-plan ask was raised")).count(),
            0,
            "no escalation: {seen:?}",
        );
        drop(seen);
        assert!(
            ws.chases_for_project(PROJECT)
                .iter()
                .all(|chase| chase.rung != ChaseRung::EstimateNudge
                    && chase.rung != ChaseRung::Escalate),
            "neither estimate rung is logged: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// The same for a wait parked by design: the park is the user's own
    /// deferral, and a row that is not being worked has no ongoing overrun
    /// to ask about.
    #[test]
    fn a_parked_waiting_row_is_never_estimate_chased() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Waiting);
        row.estimate = Some(Estimate { words: "10s".to_owned(), secs: 10 });
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Resource),
            detail: Some("backlog at the user's word".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: true,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(30)),
            raised_at: None,
        });
        row.updated_at = epoch(30);
        ws.seed_test_task(row);
        append_transition(&ws, "t-1", TaskStatus::Pending, TaskStatus::InProgress, 10);
        append_transition(&ws, "t-1", TaskStatus::InProgress, TaskStatus::Waiting, 30);
        let rows = ws.board_rows(PROJECT, epoch(WINDOW + 1), WINDOW);
        let held = rows.iter().find(|held| held.task.id == TaskId::from("t-1")).expect("row");
        assert!(
            held.worked_secs > held.task.estimate.as_ref().expect("estimate").secs,
            "the fixture worked past its estimate",
        );
        // No ask is ever logged for this row, so an assertion on the log
        // could pass with the escalation armed. The crossing is the fact.
        let orchestrator = SessionSlot::orchestrator("TestOrg", PROJECT);
        let reached = crossings(&orchestrator, &rows, &[], &[], &[], epoch(WINDOW + 1));
        assert!(
            reached.iter().all(|crossing| crossing.rung != ChaseRung::EstimateNudge
                && crossing.rung != ChaseRung::Escalate),
            "a parked wait reaches neither estimate crossing: {reached:?}",
        );
        let deliver = Recording::default();

        assert_eq!(
            sweep(&ws, &deliver, WINDOW + 1),
            0,
            "a parked waiting row is not chased: {:?}",
            deliver.seen.lock(),
        );
        assert!(deliver.seen.lock().is_empty(), "and nothing is said");
        assert!(
            ws.chases_for_project(PROJECT).is_empty(),
            "no rung is logged for it: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// A wait that resolved: the waiter's owner hears once, and only once
    /// for that resolution.
    #[test]
    fn a_resolved_wait_messages_the_waiter_once() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let key =
            ws.list_projects().into_iter().find(|v| v.name == PROJECT).expect("view").key.clone();
        ws.insert_live_thread(
            &key,
            crate::ThreadEntry {
                label: "w-1".to_owned(),
                charter: "charter".to_owned(),
                slot: SessionSlot::thread("TestOrg", PROJECT, "w-1"),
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
        let mut row = task("t-1", TaskStatus::Pending);
        row.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-1"));
        row.updated_at = epoch(100);
        ws.seed_test_task(row);
        {
            let guard = ws.db.lock();
            crate::store::task_history::append(
                guard.as_ref().expect("db"),
                &[TaskTransition {
                    task_id: TaskId::from("t-1"),
                    project_name: PROJECT.to_owned(),
                    from: Some(TaskStatus::Waiting),
                    to: TaskStatus::Pending,
                    at: epoch(90),
                    by: By::System,
                }],
            )
            .expect("history");
        }
        let deliver = Recording::default();

        sweep(&ws, &deliver, 100);
        let seen = deliver.seen.lock();
        assert!(
            seen.iter().any(|(seat, text)| seat == &SessionSlot::thread("TestOrg", PROJECT, "w-1")
                && text.contains("was waiting")),
            "the waiter's owner hears the release: {seen:?}",
        );
        let before = seen.len();
        drop(seen);
        sweep(&ws, &deliver, 130);
        assert_eq!(deliver.seen.lock().len(), before, "and it never repeats");
    }

    /// A stalled queue is the orchestrator's failure and is named once.
    #[test]
    fn a_stalled_queue_row_messages_the_orchestrator_once() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Pending);
        row.updated_at = epoch(0);
        ws.seed_test_task(row);
        let deliver = Recording::default();

        sweep(&ws, &deliver, WINDOW + 1);
        let seen = deliver.seen.lock();
        assert_eq!(seen.len(), 1, "one message: {seen:?}");
        assert!(seen[0].1.contains("queue is stalling"), "{}", seen[0].1);
        drop(seen);
        sweep(&ws, &deliver, WINDOW + 10);
        assert_eq!(deliver.seen.lock().len(), 1, "and never twice");
    }

    /// An epic with every child terminal and no retro asks for one, and
    /// once the retro link is on, it asks for the close instead.
    #[test]
    fn the_retro_fires_once_and_then_the_close_nudge_fires_once() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        ws.seed_test_task(task("epic", TaskStatus::InProgress));
        let mut child = task("sub-a", TaskStatus::Completed);
        child.parent = Some(TaskId::from("epic"));
        ws.seed_test_task(child);
        let deliver = Recording::default();

        sweep(&ws, &deliver, 100);
        let seen = deliver.seen.lock();
        assert!(
            seen.iter().any(|(_, text)| {
                text.contains("every child terminal") && text.contains("Numbers")
            }),
            "the retro prompt carries the numbers: {seen:?}",
        );
        drop(seen);

        // The retro runs: the link lands, and the next pass asks for the
        // close - once.
        ws.update_task(
            PROJECT,
            &TaskId::from("epic"),
            By::Seat(SessionSlot::orchestrator("TestOrg", PROJECT)),
            |task| {
                task.links.push(TaskLink {
                    kind: LinkKind::Path,
                    label: Some("retro".to_owned()),
                    target: "docs/retro.md".to_owned(),
                    state: None,
                    last_check: None,
                    added_at: epoch(0),
                });
            },
        )
        .expect("no refusal")
        .expect("the epic is there");
        sweep(&ws, &deliver, 140);
        let seen = deliver.seen.lock();
        assert!(
            seen.iter().any(|(_, text)| text.contains("close it when you agree")),
            "the close nudge fires: {seen:?}",
        );
        let before = seen.len();
        drop(seen);
        sweep(&ws, &deliver, 180);
        assert_eq!(deliver.seen.lock().len(), before, "neither rung repeats");
    }

    /// **A board delivery is queue-first, and forges no row at dispatch.**
    ///
    /// The prompt reaches the model under the machinery's own id prefix, so a
    /// reloaded transcript row still draws as forge's words. Its chat row is
    /// the one the session task draws at the CLI's `started`, carrying
    /// [`PromptSource::Board`] - the forged row at dispatch, retraction into
    /// the pile and redraw at the start are the bounce this cut removes.
    #[test]
    fn the_delivery_is_queue_first_and_forges_no_dispatch_row() {
        let dir = tempdir().expect("tempdir");
        let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project(PROJECT, "/tmp/tp-chase");
        let key = SessionSlot::orchestrator("TestOrg", PROJECT);
        ws.enable_test_dispatch_intercept();
        let deliver = PromptDeliver { workspace: Arc::clone(&ws) };

        let text = "task board: thread w-1 holds no row - message it or assign it a row, or \
                    despawn it only once the purpose it was spawned for is finished; a thread \
                    waiting on an open PR from its cut (an upstream or third-party PR it opened \
                    or submitted included) stays live, holding a row it owns on a resource wait \
                    naming that PR in `detail` or without a row, unless the cut closes - \
                    refused or abandoned.";
        assert_eq!(deliver.to_seat(&key, text), Delivery::Delivered);

        match ws.drain_test_dispatch_buffer().as_slice() {
            [crate::protocol::Command::PromptUnder { uuid, text: wired, source, .. }] => {
                assert_eq!(wired, text, "the model receives the chase's words");
                assert_eq!(
                    *source,
                    crate::protocol::PromptSource::Board,
                    "the board's row is its own kind, not the machinery's",
                );
                assert!(
                    uuid.starts_with("forge_nudge_"),
                    "the id keeps the prefix a reloaded row keys on: {uuid}",
                );
            }
            other => panic!("the delivery wires one prompt; got {other:?}"),
        }
        let drawn: Vec<SessionUpdate> = std::iter::from_fn(|| rx.try_recv().ok())
            .map(|frame| std::sync::Arc::unwrap_or_clone(frame.update))
            .collect();
        assert!(
            !drawn.iter().any(|update| matches!(update, SessionUpdate::ChatAppended { .. })),
            "the board's words enter the chat at `sent`, never at dispatch: {drawn:?}",
        );
    }

    /// **A caller's prompt id is the id the delivery routes.** The drive
    /// stamps its id before the delivery and settles the clock by it, so the
    /// id `to_seat_with_id` is given must be the one the session receives.
    #[test]
    fn prompt_deliver_uses_the_given_id() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project(PROJECT, "/tmp/tp-chase");
        let key = SessionSlot::orchestrator("TestOrg", PROJECT);
        ws.enable_test_dispatch_intercept();
        let deliver = PromptDeliver { workspace: Arc::clone(&ws) };

        assert_eq!(deliver.to_seat_with_id(&key, "words", "fixed-id"), Delivery::Delivered);

        match ws.drain_test_dispatch_buffer().as_slice() {
            [crate::protocol::Command::PromptUnder { uuid, text, .. }] => {
                assert_eq!(uuid.as_str(), "fixed-id", "the given id is the routed id");
                assert_eq!(text, "words", "and the words ride under it");
            }
            other => panic!("the delivery wires one prompt; got {other:?}"),
        }
    }

    /// The markers travel with the wait, not the seat that restates it. An
    /// identical restate keeps the chase's `replan` and the owner's
    /// `parked` together, so a deferral is not silently cleared; a wait
    /// whose words changed is a new wait that carries neither.
    #[test]
    fn a_restated_identical_wait_keeps_both_markers() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        running_over_estimate(&ws, "t-1", Some("w-1"));
        assert!(
            ws.park_overrun(
                PROJECT,
                &TaskId::from("t-1"),
                Some("10"),
                &chase(ChaseRung::EstimateNudge, "t-1", Some("10"), 200),
            ),
            "the row is parked and its ask logged",
        );
        let wait = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .and_then(|task| task.waiting_on)
            .expect("a wait holds");
        assert!(wait.replan);
        assert!(!wait.parked, "the chase writes no deferral");

        // The owner parks the chase's own wait as their deferral.
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            if let Some(wait) = task.waiting_on.as_mut() {
                wait.parked = true;
            }
        })
        .expect("no refusal")
        .expect("the row is there");

        let restated = ws
            .wait_task(
                PROJECT,
                &TaskId::from("t-1"),
                &owner,
                WaitingKind::Resource,
                wait.detail.clone(),
                None,
            )
            .expect("the owner may restate its wait");
        let restated_wait = restated.waiting_on.as_ref().expect("a wait holds");
        assert!(restated_wait.replan, "the same wait is still the chase's");
        assert!(
            restated_wait.parked,
            "and the owner's deferral is not lost to the restate: {restated_wait:?}",
        );
        assert_eq!(restated_wait.since, wait.since, "and it keeps its start");

        let changed = ws
            .wait_task(
                PROJECT,
                &TaskId::from("t-1"),
                &owner,
                WaitingKind::Resource,
                Some("a CI run".to_owned()),
                None,
            )
            .expect("the owner may change its wait");
        let changed_wait = changed.waiting_on.as_ref().expect("a wait holds");
        assert!(!changed_wait.replan, "a different wait is not the chase's");
        assert!(!changed_wait.parked, "and it carries no deferral it did not state");

        // A plain wait re-stated identically is still not the chase's: the
        // marker is minted by the park, never by a restate.
        let mut plain = task("t-plain", TaskStatus::Waiting);
        plain.owner = Some(owner.clone());
        plain.waiting_on = Some(Waiting {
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
            since: Some(epoch(30)),
            raised_at: None,
        });
        plain.updated_at = epoch(30);
        ws.seed_test_task(plain);
        let restated_plain = ws
            .wait_task(
                PROJECT,
                &TaskId::from("t-plain"),
                &owner,
                WaitingKind::Resource,
                Some("a CI run".to_owned()),
                None,
            )
            .expect("the owner may restate a plain wait");
        let plain_wait = restated_plain.waiting_on.as_ref().expect("a wait holds");
        assert!(!plain_wait.replan, "a plain restate does not mint the marker");
    }

    /// A closed row's estimate ask is answered by its end: the logged rungs
    /// go with it, so a reopen with the same estimate asks again rather
    /// than treating a stale ask as still standing.
    #[test]
    fn a_reopened_row_asks_again_for_the_same_estimate() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        running_over_estimate(&ws, "t-1", Some("w-1"));
        let deliver = Recording::default();

        sweep(&ws, &deliver, 200);
        assert_eq!(says(&deliver, "It is parked:"), 1, "{:?}", deliver.seen.lock());
        // Both estimate rungs stand in the log: a forget narrowed to the
        // nudge would leave the escalation behind for the reopen to age.
        let subject = ws
            .chases_for_project(PROJECT)
            .into_iter()
            .find(|chase| chase.rung == ChaseRung::EstimateNudge)
            .and_then(|chase| chase.subject)
            .expect("the ask is logged");
        ws.record_chase(&TaskChase {
            task_id: Some(TaskId::from("t-1")),
            subject: Some(subject),
            project_name: PROJECT.to_owned(),
            rung: ChaseRung::Escalate,
            at: epoch(300),
        });
        // The row is canceled with both rungs standing.
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            task.status = TaskStatus::Canceled;
        })
        .expect("no refusal")
        .expect("the row is there");
        assert!(
            ws.chases_for_project(PROJECT)
                .iter()
                .all(|chase| chase.rung != ChaseRung::EstimateNudge
                    && chase.rung != ChaseRung::Escalate),
            "the end answered the ask: {:?}",
            ws.chases_for_project(PROJECT),
        );

        // Reopened with the same estimate and still over it: a fresh ask.
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            task.status = TaskStatus::InProgress;
        })
        .expect("no refusal")
        .expect("the row is there");
        assert_over_at(&ws, "t-1", 1_000);
        sweep(&ws, &deliver, 1_000);
        assert_eq!(
            says(&deliver, "has worked"),
            2,
            "the reopened row is asked again: {:?}",
            deliver.seen.lock(),
        );
    }

    /// A pending row is not being worked either: its worked time past an
    /// estimate arms no rung, and an assigned row keeps the queue rung out.
    #[test]
    fn a_pending_row_over_its_estimate_is_never_chased() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Pending);
        row.estimate = Some(Estimate { words: "10s".to_owned(), secs: 10 });
        row.owner = Some(SessionSlot::thread("TestOrg", PROJECT, "w-1"));
        row.updated_at = epoch(30);
        ws.seed_test_task(row);
        append_transition(&ws, "t-1", TaskStatus::Pending, TaskStatus::InProgress, 10);
        append_transition(&ws, "t-1", TaskStatus::InProgress, TaskStatus::Pending, 30);
        assert_over_at(&ws, "t-1", WINDOW + 1);
        // The gate is the state, not the park's refusal: the sweep below
        // would also be silent if a nudge crossing were dropped at delivery.
        let orchestrator = SessionSlot::orchestrator("TestOrg", PROJECT);
        let rows = ws.board_rows(PROJECT, epoch(WINDOW + 1), WINDOW);
        let reached = crossings(&orchestrator, &rows, &[], &[], &[], epoch(WINDOW + 1));
        assert!(reached.is_empty(), "a pending row yields no crossing at all: {reached:?}");
        let deliver = Recording::default();

        assert_eq!(
            sweep(&ws, &deliver, WINDOW + 1),
            0,
            "a pending row is not chased: {:?}",
            deliver.seen.lock(),
        );
        assert!(deliver.seen.lock().is_empty(), "nothing is said");
        assert!(
            ws.chases_for_project(PROJECT).is_empty(),
            "no rung is logged for it: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// An estimate restated upward while the row sits in the chase's park is
    /// the re-plan the ask wanted: the escalation stops, and the park's
    /// marker still keeps it out of the resource rung.
    #[test]
    fn an_upward_restated_estimate_ends_the_escalation() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        running_over_estimate(&ws, "t-1", Some("w-1"));
        let deliver = Recording::default();

        sweep(&ws, &deliver, 200);
        assert_eq!(says(&deliver, "It is parked:"), 1, "{:?}", deliver.seen.lock());
        // The owner's re-plan raises the estimate above the worked time the
        // park froze, and leaves the row in the park.
        let now = 200 + WINDOW + 1;
        let rows = ws.board_rows(PROJECT, epoch(now), WINDOW);
        let held = rows.iter().find(|held| held.task.id == TaskId::from("t-1")).expect("row");
        let worked = held.worked_secs;
        ws.update_task(PROJECT, &TaskId::from("t-1"), By::System, |task| {
            task.estimate =
                Some(Estimate { words: "the rest of the day".to_owned(), secs: worked + 1 });
        })
        .expect("no refusal")
        .expect("the row is there");
        let rows = ws.board_rows(PROJECT, epoch(now), WINDOW);
        let held = rows.iter().find(|held| held.task.id == TaskId::from("t-1")).expect("row");
        assert!(
            held.worked_secs <= held.task.estimate.as_ref().expect("estimate").secs,
            "the restated estimate covers the frozen work",
        );
        let before = deliver.seen.lock().len();
        let logged = ws.chases_for_project(PROJECT).len();

        assert_eq!(
            sweep(&ws, &deliver, now),
            0,
            "the re-plan stopped the escalation: {:?}",
            deliver.seen.lock(),
        );
        assert_eq!(deliver.seen.lock().len(), before, "nothing more is said");
        assert_eq!(ws.chases_for_project(PROJECT).len(), logged, "and no rung is logged");
        assert!(
            ws.chases_for_project(PROJECT).iter().all(|chase| chase.rung != ChaseRung::Escalate),
            "no escalation survives the re-plan: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// A deadline's cancel is a terminal move like any other: the row's
    /// estimate rungs go with it, so a reopen asks again.
    #[test]
    fn an_expired_ask_forgets_its_estimate_rungs() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        running_over_estimate(&ws, "t-1", Some("w-1"));
        let deliver = Recording::default();
        sweep(&ws, &deliver, 200);
        assert_eq!(says(&deliver, "It is parked:"), 1, "{:?}", deliver.seen.lock());
        assert!(
            ws.chases_for_project(PROJECT)
                .iter()
                .any(|chase| chase.rung == ChaseRung::EstimateNudge),
            "the ask is logged",
        );

        let expired =
            ws.expire_ask(PROJECT, &TaskId::from("t-1"), epoch(400), "the deadline passed");
        assert!(expired.is_some(), "the row is canceled by the deadline");
        assert_eq!(expired.expect("the row").status, TaskStatus::Canceled, "the deadline ended it");
        assert!(
            ws.chases_for_project(PROJECT)
                .iter()
                .all(|chase| chase.rung != ChaseRung::EstimateNudge
                    && chase.rung != ChaseRung::Escalate),
            "the expiration answered the ask: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// **The sweep's pass runs at the instant captured after the connector
    /// refresh**, not the one before it. The queued clock drives the loop's
    /// two captures apart; the park, its transition and the ask carry the
    /// instant the park is written, which is at or after the second capture
    /// and never the pre-refresh one.
    #[tokio::test(start_paused = true)]
    async fn the_sweep_stamps_after_the_connector_refresh() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project(PROJECT, "/tmp/tp-chase");
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("open db");
        ws.install_db_for_test(db);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _owner_rx = ws.install_testing_stub(&owner);
        running_over_estimate(&ws, "t-1", Some("w-1"));
        ws.sweep_clock.lock().extend([epoch(100), epoch(200)]);
        ws.start_chase_sweep();
        // Let the member register its interval before the clock moves, or
        // its first deadline would be measured from the advanced instant.
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(Duration::from_secs(CHASE_INTERVAL_SECS + 1)).await;
        for _ in 0..40 {
            tokio::task::yield_now().await;
            if !ws.chases_for_project(PROJECT).is_empty() {
                break;
            }
        }

        let chase = ws
            .chases_for_project(PROJECT)
            .into_iter()
            .find(|chase| chase.rung == ChaseRung::EstimateNudge)
            .expect("the sweep fired the nudge");
        assert!(
            chase.at >= epoch(200),
            "the park stamps its write instant, at or after the pass's own clock: {:?}",
            chase.at,
        );
        let held = ws
            .tasks_for_project(PROJECT)
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is there");
        let since =
            held.waiting_on.as_ref().and_then(|wait| wait.since).expect("the park is stamped");
        assert_eq!(held.updated_at, since, "the row, its wait and its ask carry one instant");
        assert_eq!(chase.at, since, "the ask carries the same instant as the park");
        assert!(
            ws.history_for_project(PROJECT)
                .iter()
                .any(|transition| transition.to == TaskStatus::Waiting && transition.at == since),
            "and so does its transition",
        );
    }

    /// **The chase no longer announces the board on a no-op pass** (#2540).
    /// The client's 30 s board beat moves the time-derived marks; a
    /// `TasksChanged` for an unchanged set made every board and home
    /// subscriber re-read its whole subject. A pass with nothing to deliver
    /// must put no task set on the stream.
    #[tokio::test(start_paused = true)]
    async fn a_noop_chase_pass_announces_no_tasks_changed() {
        let dir = tempdir().expect("tempdir");
        let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project(PROJECT, "/tmp/tp-chase");
        ws.start_chase_sweep();
        tokio::time::advance(Duration::from_secs(CHASE_INTERVAL_SECS + 1)).await;
        // The spawned sweep runs on the runtime; give it the tick and the
        // updates it would have put on the stream.
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(&*frame.update, SessionUpdate::TasksChanged { .. }),
                "a no-op chase pass announced a task set: {:?}",
                frame.update,
            );
        }
    }

    /// A row waiting on a set of rows, `on`.
    fn dependency_wait_on_set(
        ws: &Workspace,
        id: &str,
        owner: Option<SessionSlot>,
        on: &[&str],
        parked: bool,
    ) {
        let mut row = task(id, TaskStatus::Waiting);
        row.owner = owner;
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: None,
            on: on.iter().map(|id| TaskId::from(*id)).collect(),
            verification: false,
            parked,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        row.updated_at = epoch(0);
        ws.seed_test_task(row);
    }

    /// A dependency wait over a set chases each open blocker's owner, and
    /// each blocker keeps its own cadence: b-a's logged firing holds only
    /// b-a back, and b-b's later firing does not hold b-a back.
    #[test]
    fn a_multi_blocker_wait_chases_each_chaseable_blocker_on_its_own_cadence() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        for (id, label) in [("b-a", "w-a"), ("b-b", "w-b")] {
            let slot = SessionSlot::thread("TestOrg", PROJECT, label);
            let _rx = ws.install_testing_stub(&slot);
            let mut blocker = task(id, TaskStatus::InProgress);
            blocker.owner = Some(slot);
            blocker.updated_at = epoch(WINDOW + CHASE_CADENCE_SECS);
            ws.seed_test_task(blocker);
        }
        dependency_wait_on_set(&ws, "t-w", None, &["b-a", "b-b"], false);
        {
            let guard = ws.db.lock();
            crate::store::task_chases::append(
                guard.as_ref().expect("db"),
                &[chase(ChaseRung::WaitStall, "t-w", Some("b-a"), WINDOW)],
            )
            .expect("seed the legacy firing");
        }
        let dependency_messages = |deliver: &Recording| -> Vec<(SessionSlot, String)> {
            deliver
                .seen
                .lock()
                .iter()
                .filter(|(_, text)| text.contains("\"subject t-w\"") && text.contains("has waited"))
                .cloned()
                .collect()
        };

        let first = Recording::default();
        sweep(&ws, &first, WINDOW + CHASE_CADENCE_SECS - 1);
        let seen = dependency_messages(&first);
        assert_eq!(seen.len(), 1, "only the blocker with no recent firing is chased: {seen:?}");
        assert_eq!(
            seen[0].0,
            SessionSlot::thread("TestOrg", PROJECT, "w-b"),
            "b-b's owner hears it",
        );
        assert!(seen[0].1.contains("on \"subject b-b\""), "naming b-b: {}", seen[0].1);
        assert!(!seen[0].1.contains("subject b-a"), "and not b-a: {}", seen[0].1);

        let second = Recording::default();
        sweep(&ws, &second, WINDOW + CHASE_CADENCE_SECS);
        let seen = dependency_messages(&second);
        assert_eq!(seen.len(), 1, "now b-a's cadence is up and b-b's just ran: {seen:?}");
        assert_eq!(
            seen[0].0,
            SessionSlot::thread("TestOrg", PROJECT, "w-a"),
            "b-a's owner hears it",
        );
        assert!(seen[0].1.contains("on \"subject b-a\""), "naming b-a: {}", seen[0].1);
        assert!(!seen[0].1.contains("subject b-b"), "and not b-b: {}", seen[0].1);
        let logged = ws.chases_for_project(PROJECT);
        assert!(
            logged.iter().any(|entry| entry.rung == ChaseRung::WaitStall
                && entry.task_id == Some(TaskId::from("t-w"))
                && entry.subject.as_deref() == Some("b-a")),
            "b-a's firing logs its own subject: {logged:?}",
        );
        assert!(
            logged.iter().any(|entry| entry.rung == ChaseRung::WaitStall
                && entry.task_id == Some(TaskId::from("t-w"))
                && entry.subject.as_deref() == Some("b-b")),
            "and b-b's logs its own: {logged:?}",
        );
    }

    /// A partial blocker end shrinks the wait with no Waiting to Pending
    /// transition, so no WaitResolved fires; the final release sends it once.
    #[test]
    fn a_partial_shrink_sends_no_wait_resolved_and_the_last_does() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let now = SystemTime::now();
        let waiter_slot = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _waiter_rx = ws.install_testing_stub(&waiter_slot);
        let _orchestrator_rx = live_orchestrator(&ws);
        for id in ["b-1", "b-2"] {
            let mut blocker = task(id, TaskStatus::Pending);
            blocker.created_at = now;
            blocker.updated_at = now;
            ws.seed_test_task(blocker);
        }
        let mut waiter = task("t-1", TaskStatus::Waiting);
        waiter.owner = Some(waiter_slot.clone());
        waiter.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: None,
            on: vec![TaskId::from("b-1"), TaskId::from("b-2")],
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(now),
            raised_at: None,
        });
        waiter.created_at = now;
        waiter.updated_at = now;
        ws.seed_test_task(waiter);
        let deliver = Recording::default();

        let released = ws.resolve_wait_on(PROJECT, &TaskId::from("b-1"));
        assert!(released.is_empty(), "one blocker leaving of two releases nobody");
        ws.chase_sweep(&deliver, SystemTime::now());
        assert!(
            deliver.seen.lock().iter().all(|(_, text)| !text.contains("was waiting")),
            "a partial shrink sends no WaitResolved: {:?}",
            deliver.seen.lock(),
        );

        let released = ws.resolve_wait_on(PROJECT, &TaskId::from("b-2"));
        assert_eq!(released.len(), 1, "the last blocker leaving releases the row");
        ws.chase_sweep(&deliver, SystemTime::now() + Duration::from_secs(1));
        let messages: Vec<_> = deliver
            .seen
            .lock()
            .iter()
            .filter(|(_, text)| text.contains("was waiting"))
            .cloned()
            .collect();
        assert_eq!(messages.len(), 1, "the final release sends WaitResolved once: {messages:?}");
        assert_eq!(messages[0].0, waiter_slot, "to the waiter's owner");
        assert!(messages[0].1.contains("\"subject t-1\""), "naming the waiter: {}", messages[0].1);

        ws.chase_sweep(&deliver, SystemTime::now() + Duration::from_secs(2));
        let repeats =
            deliver.seen.lock().iter().filter(|(_, text)| text.contains("was waiting")).count();
        assert_eq!(repeats, 1, "and it never repeats");
    }

    /// A parked dependency wait over a set is chased by nobody, however many
    /// blockers the set names.
    #[test]
    fn a_parked_multi_blocker_wait_is_chased_by_nobody() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        for (id, label) in [("b-a", "w-a"), ("b-b", "w-b")] {
            let slot = SessionSlot::thread("TestOrg", PROJECT, label);
            let _rx = ws.install_testing_stub(&slot);
            let mut blocker = task(id, TaskStatus::InProgress);
            blocker.owner = Some(slot);
            blocker.updated_at = epoch(WINDOW + CHASE_CADENCE_SECS);
            ws.seed_test_task(blocker);
        }
        dependency_wait_on_set(&ws, "t-w", None, &["b-a", "b-b"], true);
        let deliver = Recording::default();

        assert_eq!(sweep(&ws, &deliver, WINDOW + 1), 0, "{:?}", deliver.seen.lock());
        assert!(deliver.seen.lock().is_empty(), "a parked multi-blocker wait is chased by nobody");
        assert!(
            ws.chases_for_project(PROJECT).is_empty(),
            "and logs no rung: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }

    /// A dependency nudge logged before the subject key existed (no subject)
    /// still counts for this row's blocker cadence, so an upgrade does not
    /// re-chase an already-fired wait once.
    #[test]
    fn a_legacy_subject_none_wait_stall_counts_for_the_cadence() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let blocker_slot = SessionSlot::thread("TestOrg", PROJECT, "w-blocker");
        let _blocker_rx = ws.install_testing_stub(&blocker_slot);
        let mut blocker = task("t-blocker", TaskStatus::InProgress);
        blocker.owner = Some(blocker_slot.clone());
        blocker.updated_at = epoch(WINDOW + CHASE_CADENCE_SECS);
        ws.seed_test_task(blocker);
        dependency_wait_on(&ws, "t-waiter", None, "t-blocker");
        {
            let guard = ws.db.lock();
            crate::store::task_chases::append(
                guard.as_ref().expect("db"),
                &[chase(ChaseRung::WaitStall, "t-waiter", None, WINDOW)],
            )
            .expect("seed the legacy firing");
        }
        let dependency_messages = |deliver: &Recording| -> Vec<(SessionSlot, String)> {
            deliver
                .seen
                .lock()
                .iter()
                .filter(|(_, text)| {
                    text.contains("\"subject t-waiter\"") && text.contains("has waited")
                })
                .cloned()
                .collect()
        };

        let inside = Recording::default();
        sweep(&ws, &inside, WINDOW + CHASE_CADENCE_SECS - 1);
        assert!(
            dependency_messages(&inside).is_empty(),
            "the legacy subject-none firing holds the cadence: {:?}",
            dependency_messages(&inside),
        );

        let at_cadence = Recording::default();
        sweep(&ws, &at_cadence, WINDOW + CHASE_CADENCE_SECS);
        let seen = dependency_messages(&at_cadence);
        assert_eq!(seen.len(), 1, "the cadence elapses and the blocker is chased: {seen:?}");
        assert_eq!(seen[0].0, blocker_slot, "the blocker's owner hears it");
        assert!(
            seen[0].1.contains("on \"subject t-blocker\""),
            "naming the blocker: {}",
            seen[0].1
        );
    }

    /// A resource or orchestrator wait ignores a subject-less `WaitStall`
    /// firing from before its own start: the wait's `since` floors both
    /// rungs, while a firing at or after the start still holds the cadence.
    #[test]
    fn a_resource_or_orchestrator_wait_ignores_a_firing_before_its_start() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let orchestrator = SessionSlot::orchestrator("TestOrg", PROJECT);
        let since = 200u64;
        let stale_at = 150u64;
        let now_inside = 230u64;
        let now_at_cadence = since + CHASE_CADENCE_SECS;
        let seed_overdue = |id: &str, kind: WaitingKind, question: Option<&str>| {
            let mut row = task(id, TaskStatus::Waiting);
            row.estimate = Some(Estimate { words: "10s".to_owned(), secs: 10 });
            row.waiting_on = Some(Waiting {
                kind: Some(kind),
                detail: (kind == WaitingKind::Resource).then(|| "the CI run".to_owned()),
                on: Vec::new(),
                verification: false,
                parked: false,
                replan: false,
                question: question.map(str::to_owned),
                due: None,
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
                since: Some(epoch(since)),
                raised_at: None,
            });
            row.updated_at = epoch(since);
            ws.seed_test_task(row);
            append_transition(&ws, id, TaskStatus::Pending, TaskStatus::InProgress, 0);
            append_transition(&ws, id, TaskStatus::InProgress, TaskStatus::Waiting, 100);
        };
        seed_overdue("t-res", WaitingKind::Resource, None);
        seed_overdue("t-orch", WaitingKind::Orchestrator, Some("which shape"));
        let wait_stall_crossings = |id: &str, now: u64, fired_at: u64| {
            let rows = ws.board_rows(PROJECT, epoch(now), 30);
            let fired = vec![chase(ChaseRung::WaitStall, id, None, fired_at)];
            crossings(&orchestrator, &rows, &[], &[], &fired, epoch(now))
                .into_iter()
                .filter(|crossing| {
                    crossing.rung == ChaseRung::WaitStall
                        && crossing.task_id == Some(TaskId::from(id))
                })
                .collect::<Vec<_>>()
        };

        for id in ["t-res", "t-orch"] {
            assert_eq!(
                wait_stall_crossings(id, now_inside, stale_at).len(),
                1,
                "{id}: a firing before the wait's start does not suppress its first nudge",
            );
            assert!(
                wait_stall_crossings(id, now_inside, since).is_empty(),
                "{id}: a firing at the wait's start still holds the cadence",
            );
            assert_eq!(
                wait_stall_crossings(id, now_at_cadence, since).len(),
                1,
                "{id}: and the cadence elapses from it",
            );
        }
    }

    /// A full release forgets the released waiter's legacy subject-less
    /// `WaitStall` firing, and a firing that predates a later wait's start
    /// cannot count against it: after a dependency release a resource wait's
    /// first nudge is emitted inside the cadence rather than withheld.
    #[test]
    fn a_released_legacy_wait_stall_does_not_suppress_a_later_resource_nudge() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let seat = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _seat_rx = ws.install_testing_stub(&seat);
        let t0 = 1_000u64;
        ws.seed_test_task(task("b-1", TaskStatus::Pending));
        let mut waiter = task("t-w", TaskStatus::Waiting);
        waiter.owner = Some(seat.clone());
        waiter.estimate = Some(Estimate { words: "10s".to_owned(), secs: 10 });
        waiter.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: None,
            on: vec![TaskId::from("b-1")],
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(t0)),
            raised_at: None,
        });
        waiter.updated_at = epoch(t0);
        ws.seed_test_task(waiter);
        {
            let guard = ws.db.lock();
            crate::store::task_history::append(
                guard.as_ref().expect("db"),
                &[
                    TaskTransition {
                        task_id: TaskId::from("t-w"),
                        project_name: PROJECT.to_owned(),
                        from: Some(TaskStatus::Pending),
                        to: TaskStatus::InProgress,
                        at: epoch(0),
                        by: By::System,
                    },
                    TaskTransition {
                        task_id: TaskId::from("t-w"),
                        project_name: PROJECT.to_owned(),
                        from: Some(TaskStatus::InProgress),
                        to: TaskStatus::Waiting,
                        at: epoch(100),
                        by: By::System,
                    },
                ],
            )
            .expect("history");
            crate::store::task_chases::append(
                guard.as_ref().expect("db"),
                &[chase(ChaseRung::WaitStall, "t-w", None, t0)],
            )
            .expect("seed the legacy subject-less firing");
        }

        // The blocker ends at t0 + 10, releasing the waiter.
        ws.update_task(PROJECT, &TaskId::from("b-1"), By::System, |task| {
            task.status = TaskStatus::Canceled;
        })
        .expect("no refusal")
        .expect("the blocker is there");
        // The owner raises a resource wait at t0 + 20.
        ws.wait_task_at_version(
            PROJECT,
            &TaskId::from("t-w"),
            &seat,
            WaitingKind::Resource,
            Some("the CI run".to_owned()),
            None,
            &[],
            None,
        )
        .expect("the owner raises a resource wait");
        // Pin the wait's start to the synthetic timeline the sweep runs on.
        ws.update_task(PROJECT, &TaskId::from("t-w"), By::System, |task| {
            if let Some(wait) = task.waiting_on.as_mut() {
                wait.since = Some(epoch(t0 + 20));
            }
        })
        .expect("no refusal")
        .expect("the row is there");

        let deliver = Recording::default();
        sweep(&ws, &deliver, t0 + 30);
        let seen: Vec<(SessionSlot, String)> = deliver
            .seen
            .lock()
            .iter()
            .filter(|(_, text)| text.contains("\"subject t-w\"") && text.contains("on a resource"))
            .cloned()
            .collect();
        assert_eq!(
            seen.len(),
            1,
            "the resource wait is nudged inside the cadence; the released wait's stale firing \
             does not suppress it: {:?}",
            deliver.seen.lock(),
        );
        assert_eq!(
            seen[0].0,
            SessionSlot::orchestrator("TestOrg", PROJECT),
            "the orchestrator hears it",
        );
    }

    /// A subject-less `WaitStall` fired by an earlier resource wait does not
    /// hold back the dependency nudge for a wait restated after that firing:
    /// the legacy None match is scoped to firings at or after the wait's
    /// own start, so the dependency chases at once rather than waiting out
    /// the old resource firing's cadence.
    #[test]
    fn a_resource_wait_stall_does_not_suppress_a_restated_dependency_nudge() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let orchestrator = SessionSlot::orchestrator("TestOrg", PROJECT);
        let blocker_slot = SessionSlot::thread("TestOrg", PROJECT, "w-blocker");
        let _blocker_rx = ws.install_testing_stub(&blocker_slot);
        let resource_firing = 1_000;
        let restated_at = 1_060;
        let now = 1_120;
        let mut blocker = task("t-blocker", TaskStatus::InProgress);
        blocker.owner = Some(blocker_slot.clone());
        blocker.updated_at = epoch(now);
        ws.seed_test_task(blocker);
        let mut waiter = task("t-w", TaskStatus::Waiting);
        waiter.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: None,
            on: vec![TaskId::from("t-blocker")],
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(restated_at)),
            raised_at: None,
        });
        waiter.created_at = epoch(0);
        waiter.updated_at = epoch(restated_at);
        ws.seed_test_task(waiter);
        let rows = ws.board_rows(PROJECT, epoch(now), 30);
        let fired = vec![chase(ChaseRung::WaitStall, "t-w", None, resource_firing)];
        let crossings = crossings(&orchestrator, &rows, &[], &[], &fired, epoch(now));
        let dependency: Vec<_> = crossings
            .iter()
            .filter(|crossing| {
                crossing.rung == ChaseRung::WaitStall
                    && crossing.subject.as_deref() == Some("t-blocker")
            })
            .collect();
        assert_eq!(
            dependency.len(),
            1,
            "the restated dependency wait is chased {now}s from the resource firing, under the \
             {CHASE_CADENCE_SECS}s cadence: {crossings:?}",
        );
        assert_eq!(dependency[0].seat, Some(blocker_slot), "at the blocker's owner");
        assert!(
            dependency[0].text.contains("on \"subject t-blocker\""),
            "naming the blocker: {}",
            dependency[0].text,
        );
    }

    /// A `WaitStall` firing logged under a blocker's subject before the
    /// current wait's start does not suppress that blocker's nudge after a
    /// restate adding a second blocker: the `since` floor applies to the
    /// subject-keyed arm too, so both blockers are nudged shortly after the
    /// restate.
    #[test]
    fn a_pre_since_subject_firing_does_not_suppress_a_restated_blocker() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let fired_at = 5_000;
        let restated_at = 5_100;
        let now = 5_130;
        for (id, label) in [("b-1", "w-a"), ("b-2", "w-b")] {
            let slot = SessionSlot::thread("TestOrg", PROJECT, label);
            let _rx = ws.install_testing_stub(&slot);
            let mut blocker = task(id, TaskStatus::InProgress);
            blocker.owner = Some(slot);
            blocker.updated_at = epoch(now);
            ws.seed_test_task(blocker);
        }
        // An estimate-overdue waiting row restated onto both blockers.
        let mut waiter = task("t-w", TaskStatus::Waiting);
        waiter.estimate = Some(Estimate { words: "10s".to_owned(), secs: 10 });
        waiter.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: None,
            on: vec![TaskId::from("b-1"), TaskId::from("b-2")],
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(restated_at)),
            raised_at: None,
        });
        waiter.updated_at = epoch(0);
        ws.seed_test_task(waiter);
        {
            let guard = ws.db.lock();
            crate::store::task_history::append(
                guard.as_ref().expect("db"),
                &[
                    TaskTransition {
                        task_id: TaskId::from("t-w"),
                        project_name: PROJECT.to_owned(),
                        from: Some(TaskStatus::Pending),
                        to: TaskStatus::InProgress,
                        at: epoch(0),
                        by: By::System,
                    },
                    TaskTransition {
                        task_id: TaskId::from("t-w"),
                        project_name: PROJECT.to_owned(),
                        from: Some(TaskStatus::InProgress),
                        to: TaskStatus::Waiting,
                        at: epoch(100),
                        by: By::System,
                    },
                ],
            )
            .expect("history");
            crate::store::task_chases::append(
                guard.as_ref().expect("db"),
                &[chase(ChaseRung::WaitStall, "t-w", Some("b-1"), fired_at)],
            )
            .expect("seed the pre-restate firing");
        }
        let deliver = Recording::default();

        sweep(&ws, &deliver, now);
        let seen: Vec<(SessionSlot, String)> = deliver
            .seen
            .lock()
            .iter()
            .filter(|(_, text)| text.contains("\"subject t-w\"") && text.contains("has waited"))
            .cloned()
            .collect();
        assert_eq!(
            seen.len(),
            2,
            "both blockers are nudged after the restate, the retained one included: {seen:?}",
        );
        assert!(
            seen.iter().any(|(_, text)| text.contains("on \"subject b-1\"")),
            "b-1's pre-since firing does not hold its nudge back: {seen:?}",
        );
        assert!(
            seen.iter().any(|(_, text)| text.contains("on \"subject b-2\"")),
            "b-2 is nudged too: {seen:?}",
        );
    }

    /// The `since` floor passes for `Some(since)`: a subject-less firing at
    /// or after the wait's start counts for its cadence, so no re-chase
    /// lands inside the cadence window and the chase fires at it; a firing
    /// exactly at `since` counts the same way.
    #[test]
    fn a_since_floor_passes_a_subject_none_firing_at_or_after_the_wait_start() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let orchestrator = SessionSlot::orchestrator("TestOrg", PROJECT);
        ws.seed_test_task(task("t-blocker", TaskStatus::InProgress));
        let seed_waiter = |id: &str, since: u64| {
            let mut waiter = task(id, TaskStatus::Waiting);
            waiter.waiting_on = Some(Waiting {
                kind: Some(WaitingKind::Dependency),
                detail: None,
                on: vec![TaskId::from("t-blocker")],
                verification: false,
                parked: false,
                replan: false,
                question: None,
                due: None,
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
                since: Some(epoch(since)),
                raised_at: None,
            });
            waiter.updated_at = epoch(since);
            ws.seed_test_task(waiter);
        };
        let dependency_crossings = |id: &str, firing_at: u64, now: u64| {
            let rows = ws.board_rows(PROJECT, epoch(now), 30);
            let fired = vec![chase(ChaseRung::WaitStall, id, None, firing_at)];
            crossings(&orchestrator, &rows, &[], &[], &fired, epoch(now))
                .into_iter()
                .filter(|crossing| {
                    crossing.rung == ChaseRung::WaitStall
                        && crossing.task_id == Some(TaskId::from(id))
                        && crossing.subject.as_deref() == Some("t-blocker")
                })
                .collect::<Vec<_>>()
        };

        // A firing after the wait's start: no nudge inside the cadence, one
        // at the cadence.
        let since = WINDOW - 60;
        seed_waiter("t-w-after", since);
        assert!(
            dependency_crossings("t-w-after", WINDOW, WINDOW + CHASE_CADENCE_SECS - 1).is_empty(),
            "a firing at or after since holds the cadence",
        );
        assert_eq!(
            dependency_crossings("t-w-after", WINDOW, WINDOW + CHASE_CADENCE_SECS).len(),
            1,
            "and the blocker is chased once the cadence elapses",
        );

        // A firing exactly at the wait's start counts the same way.
        seed_waiter("t-w-at", WINDOW);
        assert!(
            dependency_crossings("t-w-at", WINDOW, WINDOW + CHASE_CADENCE_SECS - 1).is_empty(),
            "a firing exactly at since holds the cadence",
        );
        assert_eq!(
            dependency_crossings("t-w-at", WINDOW, WINDOW + CHASE_CADENCE_SECS).len(),
            1,
            "and the chase fires at the cadence from it",
        );
    }

    /// A mixed blocker set chases only the blocker an agent can end: the
    /// branch whose chain ends on the user is skipped while the open
    /// blocker's owner still hears its nudge.
    #[test]
    fn a_mixed_blocker_set_chases_only_the_chaseable_blocker() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _orchestrator_rx = live_orchestrator(&ws);
        let open_slot = SessionSlot::thread("TestOrg", PROJECT, "w-open");
        let _open_rx = ws.install_testing_stub(&open_slot);
        let mut open = task("t-open", TaskStatus::InProgress);
        open.owner = Some(open_slot.clone());
        open.updated_at = epoch(WINDOW + CHASE_CADENCE_SECS);
        ws.seed_test_task(open);
        let mut user_chain = task("t-user", TaskStatus::Waiting);
        user_chain.waiting_on = Some(Waiting {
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
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(user_chain);
        dependency_wait_on_set(&ws, "t-w", None, &["t-user", "t-open"], false);
        let deliver = Recording::default();

        sweep(&ws, &deliver, WINDOW + CHASE_CADENCE_SECS);
        let dependency: Vec<_> = deliver
            .seen
            .lock()
            .iter()
            .filter(|(_, text)| text.contains("\"subject t-w\"") && text.contains("has waited"))
            .cloned()
            .collect();
        assert_eq!(
            dependency.len(),
            1,
            "only the open blocker is chased, not the user-chained branch: {dependency:?}",
        );
        assert_eq!(dependency[0].0, open_slot, "the open blocker's owner hears it");
        assert!(
            dependency[0].1.contains("on \"subject t-open\""),
            "naming the open blocker: {}",
            dependency[0].1,
        );
        assert!(
            !dependency[0].1.contains("subject t-user"),
            "the user-chained blocker is not named: {}",
            dependency[0].1,
        );
    }

    /// A `WaitStall` crossing computed from an earlier board read is logged
    /// and sent only while the wait it names still stands: a waiter that
    /// moved on, a blocker that ended, and a wait of another kind all drop
    /// the crossing with no log entry and no message.
    #[test]
    fn a_wait_stall_crossing_is_dropped_when_the_wait_moved_on() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let orchestrator = SessionSlot::orchestrator("TestOrg", PROJECT);
        let _orchestrator_rx = live_orchestrator(&ws);
        let open_slot = SessionSlot::thread("TestOrg", PROJECT, "w-open");
        let _open_rx = ws.install_testing_stub(&open_slot);
        let mut open = task("b-open", TaskStatus::InProgress);
        open.owner = Some(open_slot.clone());
        ws.seed_test_task(open);
        ws.seed_test_task(task("b-2", TaskStatus::InProgress));
        ws.seed_test_task(task("b-done", TaskStatus::Completed));
        let dependency = |on: &str| {
            Some(Waiting {
                kind: Some(WaitingKind::Dependency),
                detail: None,
                on: vec![TaskId::from(on)],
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
            })
        };
        let seed = |id: &str, status: TaskStatus, waiting_on: Option<Waiting>| {
            let mut row = task(id, status);
            row.waiting_on = waiting_on;
            ws.seed_test_task(row);
        };
        seed("t-stale", TaskStatus::Waiting, dependency("b-2"));
        seed("t-term", TaskStatus::Waiting, dependency("b-done"));
        seed("t-pending", TaskStatus::Pending, None);
        seed("t-dep-resource", TaskStatus::Waiting, dependency("b-open"));
        seed(
            "t-res",
            TaskStatus::Waiting,
            Some(Waiting {
                kind: Some(WaitingKind::Resource),
                detail: Some("the CI run".to_owned()),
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
            }),
        );
        seed("t-open", TaskStatus::Waiting, dependency("b-open"));
        let deliver = Recording::default();
        let crossing = |task_id: &str, subject: Option<&str>, seat: Option<SessionSlot>| Crossing {
            rung: ChaseRung::WaitStall,
            task_id: Some(TaskId::from(task_id)),
            subject: subject.map(str::to_owned),
            seat,
            text: format!("wait-stall crossing for {task_id}"),
        };
        let at = epoch(1_000);

        for (id, subject) in [
            ("t-stale", Some("b-1")),
            ("t-term", Some("b-done")),
            ("t-pending", Some("b-open")),
            ("t-dep-resource", None),
        ] {
            assert!(
                !ws.deliver_crossing(
                    &deliver,
                    &orchestrator,
                    PROJECT,
                    &crossing(id, subject, Some(open_slot.clone())),
                    at,
                ),
                "{id} crossing does not stand and is skipped",
            );
        }
        assert!(
            deliver.seen.lock().is_empty(),
            "no stale crossing is sent: {:?}",
            deliver.seen.lock(),
        );
        assert!(
            ws.chases_for_project(PROJECT).is_empty(),
            "and none is logged: {:?}",
            ws.chases_for_project(PROJECT),
        );

        assert!(
            ws.deliver_crossing(
                &deliver,
                &orchestrator,
                PROJECT,
                &crossing("t-open", Some("b-open"), Some(open_slot.clone())),
                at,
            ),
            "a standing dependency crossing is delivered",
        );
        assert!(
            ws.deliver_crossing(
                &deliver,
                &orchestrator,
                PROJECT,
                &crossing("t-res", None, None),
                at,
            ),
            "a standing resource crossing is delivered",
        );
        let logged = ws.chases_for_project(PROJECT);
        assert_eq!(logged.len(), 2, "the two standing crossings are logged: {logged:?}");
        assert!(logged.iter().any(|chase| {
            chase.task_id == Some(TaskId::from("t-open"))
                && chase.subject.as_deref() == Some("b-open")
        }));
        assert!(logged.iter().any(|chase| {
            chase.task_id == Some(TaskId::from("t-res")) && chase.subject.is_none()
        }));
        let sent = deliver.seen.lock().clone();
        assert_eq!(sent.len(), 2, "both standing crossings are sent: {sent:?}");
    }

    /// A `WaitStall` crossing computed from a pass before a wait's latest
    /// restate is dropped: the new wait's `since` is past the pass instant,
    /// so the pre-restate crossing cannot log or send; a pass at or after the
    /// restate still delivers it.
    #[test]
    fn a_wait_stall_crossing_restated_after_the_pass_began_is_dropped() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let orchestrator = SessionSlot::orchestrator("TestOrg", PROJECT);
        let waiter_slot = SessionSlot::thread("TestOrg", PROJECT, "w-waiter");
        let _waiter_rx = ws.install_testing_stub(&waiter_slot);
        let blocker_slot = SessionSlot::thread("TestOrg", PROJECT, "w-open");
        let _blocker_rx = ws.install_testing_stub(&blocker_slot);
        let mut blocker = task("b-open", TaskStatus::InProgress);
        blocker.owner = Some(blocker_slot.clone());
        ws.seed_test_task(blocker);
        let mut waiter = task("t-open", TaskStatus::Waiting);
        waiter.owner = Some(waiter_slot.clone());
        waiter.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: None,
            on: vec![TaskId::from("b-open")],
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(900)),
            raised_at: None,
        });
        waiter.updated_at = epoch(900);
        ws.seed_test_task(waiter);

        // The wait is restated after a pass read the old one at epoch(1_000).
        ws.wait_task_at_version(
            PROJECT,
            &TaskId::from("t-open"),
            &waiter_slot,
            WaitingKind::Dependency,
            Some("restated words".to_owned()),
            None,
            &[TaskId::from("b-open")],
            Some(0),
        )
        .expect("the restate lands");
        let crossing = Crossing {
            rung: ChaseRung::WaitStall,
            task_id: Some(TaskId::from("t-open")),
            subject: Some("b-open".to_owned()),
            seat: Some(blocker_slot.clone()),
            text: "task board: \"subject t-open\" has waited 5m on \"subject b-open\" - end it, \
                   unblock it, or say why it has to stay open."
                .to_owned(),
        };
        let deliver = Recording::default();

        assert!(
            !ws.deliver_crossing(&deliver, &orchestrator, PROJECT, &crossing, epoch(1_000)),
            "the pre-restate crossing is dropped",
        );
        assert!(
            deliver.seen.lock().is_empty(),
            "no pre-restate crossing is sent: {:?}",
            deliver.seen.lock(),
        );
        assert!(
            ws.chases_for_project(PROJECT).is_empty(),
            "nor logged: {:?}",
            ws.chases_for_project(PROJECT),
        );

        let later = SystemTime::now() + Duration::from_secs(1);
        assert!(
            ws.deliver_crossing(&deliver, &orchestrator, PROJECT, &crossing, later),
            "a pass after the restate still delivers the crossing",
        );
        assert_eq!(deliver.seen.lock().len(), 1, "the crossing is sent once");
        assert_eq!(
            ws.chases_for_project(PROJECT).len(),
            1,
            "and logged once: {:?}",
            ws.chases_for_project(PROJECT),
        );
    }
}
