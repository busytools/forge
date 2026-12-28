//! The drive: the pass that keeps a stopped orchestrator moving.
//!
//! It fires when a project's orchestrator has stopped without cause - no turn is
//! running - and the board still owes something it alone can do:
//!
//! - a row it owns sits in progress (it should be working it, or hand it
//!   on);
//! - the project has ready, unowned work (dispatch is the orchestrator's job);
//! - a row waits on the orchestrator's answer, hands a cut over to it (custody
//!   held to the cut's merge or close), or waits on a row the orchestrator owns
//!   (the blocker is the orchestrator's);
//! - a row waits on the user, on another row or on a resource (the waiting set
//!   is the orchestrator's work queue: every wait whose wait states a kind is
//!   answered, advanced or handed into an ask; a row with no stated kind is
//!   left to the board, the facts name up to DRIVE_NAMES subjects of each kind
//!   and count the rest, an unparked, unsnoozed wait on the user is named,
//!   any user ask is named once its `due` passes (parked or not, snoozed or
//!   not), an unparked, unsnoozed look is named whether or not its period
//!   has passed, a parked look is never named, and a snoozed look is not
//!   named while its snooze holds, any other parked
//!   wait is skipped, a dependency wait on a blocker whose chain ends on a
//!   user wait is skipped while the row is still named for its other
//!   blockers, and an orchestrator-answer fact carries no holder);
//! - an in-flight row has not moved and no one will move it (its thread is
//!   failed or absent, or nobody owns it);
//! - a live thread holds no row (message it or assign it a row, or despawn it only once the purpose it was spawned for is finished; a thread with an unfinished purpose is not a despawn candidate, row or no row, unless the cut closes);
//! - a live thread's turn ended with a row it owns not moving (name the
//!   stall).
//!
//! The nudge carries those facts and one ask: move each now - continue it, hand
//! it to a thread, answer, advance, re-raise with `tasks__raise` while a user
//! wait's waiting period runs, withdraw or park a wait, or mint a user wait
//! with `tasks__wait` `kind: user` - and say why for any that stays. Every
//! unparked, unsnoozed waiting row is answered, advanced or re-surfaced, and
//! every user ask past its waiting period (parked or not, snoozed or not)
//! whose default is `escalate` or `reask`, or whose acknowledgement the drive
//! names as forgotten while the ask is not parked (or is past its due), quiet
//! under an active snooze until the snooze lapses or its due passes, whichever
//! comes first - except a policy-settled ask (an ask whose teaching `class` a
//! project policy note already settles), which is not escalated unless its
//! due default initiated the direct ask - has its holding seat put the
//! question to the user directly with `AskUserQuestion` and record the answer
//! on the row (`tasks__answer`) - you
//! when you hold the row; a thread holding it asks and records itself and
//! messages you the outcome, and you record nothing for an ask on a row a thread holds -
//! never merely annotated: a re-surface is `tasks__raise` on the row, never a
//! report line alone, and an `expire` default ends the row canceled; a
//! hand-over wait is held only to its cut's merge or close. A wait on the
//! user is a claim like any other: the drive names it so the orchestrator
//! re-raises it at its next sweep or says why it stays (a stale park is
//! cleared instead - moved off waiting, or withdrawn only when the ask is
//! moot - never attested or re-raised), and once the ask is
//! past its waiting period with a default that initiates the direct ask, or
//! the drive names its acknowledgement as forgotten, the holding seat asks the
//! user directly, except a policy-settled ask unless its due default initiated
//! the direct ask. A parked user ask stays exempt only until its `due` passes,
//! never past it; a parked look stays exempt past its due and never runs a
//! default; an unparked look's due default still runs (`escalate`/`reask`
//! send the orchestrator a message and spend or re-arm the deadline; `expire`
//! cancels the row) but the look never becomes a due-initiated direct ask and
//! keeps its own approve/send-back path; a snoozed look is not named in the
//! drive's nudge and no thread is nudged for it while its snooze holds.
//!
//! A live thread holding a wait on the orchestrator's answer or on an
//! unparked, unsnoozed stale park (a verification wait on a row with no
//! `verify: "user"` gate of its own) is nudged directly, in a turn of its own,
//! to message its orchestrator rather than sit idle; a live thread holding an
//! unparked, unsnoozed look is nudged to show the proof in the chat as
//! screenshots or measured evidence (not a hand-off) and put the look to the
//! user directly with
//! `AskUserQuestion` (approve or send back), then message its orchestrator the
//! outcome - a waiting state is never a resting
//! state. A thread holding a user ask inside
//! its waiting period is not nudged for the period alone; a forgotten
//! acknowledgement with no active snooze nudges it (except a policy-settled
//! class, which is not reached unless its due default initiated the direct
//! ask), while a parked ask is skipped until its due passes and an active
//! snooze quiets it
//! until the snooze lapses or its due passes, whichever comes first; once
//! the period
//! passes unanswered (parked or not, snoozed or not) with a default that
//! initiates the direct ask (`escalate` or `reask`), it is nudged to put the
//! question to the user directly with `AskUserQuestion`, record the answer on
//! its own row with `tasks__answer`, and message its orchestrator the outcome
//! with `agents__send_message`; an `expire` default ends the row canceled
//! instead. An orchestrator-held ask is asked and recorded by the
//! orchestrator. A thread-held look gets only the look reach-out, which tells
//! the holder to show the proof in the chat as screenshots or measured evidence
//! (not a hand-off) and put the look to the user directly with
//! `AskUserQuestion` (approve or send back), then message its orchestrator the
//! outcome; a thread-held stale park gets only the stale park reach-out, which
//! tells the holder to message its orchestrator, and the orchestrator clears a
//! stale park with a move off waiting, or a withdraw only when the ask is moot -
//! it never attests or re-raises one. For both a look and a stale park, a parked wait stays
//! exempt past its due and never runs a default; an unparked wait's due default
//! still runs (`escalate`/`reask` send the orchestrator a message and spend or
//! re-arm the deadline; `expire` cancels the row) but never becomes a
//! due-initiated direct ask, and a look keeps its own approve/send-back path; a
//! snoozed look or stale park is not named in the drive's nudge and no thread
//! is nudged for it while its snooze holds. The look and message-orchestrator
//! reach-outs wait for a pooled orchestrator session: with none to receive
//! their outcome or message the turns are wasted, so that project's thread
//! clocks keep until the orchestrator's next start, while a user-ask holder's
//! clock is kept: its direct ask needs no orchestrator session and is nudged
//! without one.
//!
//! Caps: one outstanding nudge per project - the same claim is never
//! re-sent, and a CHANGED claim waits out [`DRIVE_MIN_GAP_SECS`] so a
//! flapping board cannot become a stream of nudges. The nudge clears
//! when the claim set empties - the orchestrator acted, or the board moved - and a
//! fresh claim starts its own clock. A sleeping orchestrator is never woken: its
//! next session start reads the board, and the clock is dropped so that
//! start is fresh. An orchestrator in a turn is working, so the stall fact waits
//! for the next stop - this pass owns the stopped orchestrator, and nothing
//! interrupts a turn in flight.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use forge_primitives::tasks::{DefaultIfIgnored, Task, TaskId, TaskStatus, Waiting, WaitingKind};
use tracing::Instrument;

use crate::SessionSlot;
use crate::chase::{Deliver, Delivery, PromptDeliver, fmt_secs};
use crate::workspace::Workspace;

/// How often the drive looks. An orchestrator that stops is nudged within this.
pub const DRIVE_INTERVAL_SECS: u64 = 60;

/// How close together two DIFFERENT claims may be nudged in one project.
pub const DRIVE_MIN_GAP_SECS: u64 = 30 * 60;

/// How many subjects of each kind a nudge names before it counts the
/// rest. The message is read by a model deciding what to do next, so it
/// stays one screen.
const DRIVE_NAMES: usize = 3;

/// How many thread reach-outs one pass may deliver: a burst of waiting
/// threads is served over ticks, so the first few cannot starve the rest.
const DRIVE_THREAD_NUDGES_PER_PASS: usize = 3;

/// How long an acknowledgement may stand unanswered before the drive names it
/// forgotten: it reaches the orchestrator and the holding thread, and the
/// board draws the card as forgotten.
pub const FORGOTTEN_ACK_SECS: u64 = 4 * 3_600;

/// The period a `reask` default re-arms when the ask's own wait does not
/// carry one.
const REASK_PERIOD_SECS: u64 = 30 * 60;

/// The direct-ask instruction the drive delivers with its escalate, reask and
/// forgotten-acknowledgement texts: what the holding seat does for an ask, the
/// takeover of a gone holder's or an unowned row, the look's procedure, and how
/// the answer is recorded. Each text leads with the trigger that fired and
/// closes with what the recipient still owes; the block between them is the
/// same everywhere.
const DIRECT_ASK_INSTRUCTION: &str = " For an ask, the seat holding the row puts the \
question to the user directly with `AskUserQuestion` now (the row's question and options) - you \
when you hold the row; a thread holding the row asks the user directly, records the answer on \
the row itself with `tasks__answer`, and messages you the outcome, and you record nothing for \
an ask on a row a thread holds. A row whose holding thread is gone - failed or despawned; a \
sleeping thread is nudged at its next start and is not gone - or an ask on an unowned row - a \
row with no owner, never a row that was never minted, which `tasks__wait` refuses until taken \
- is taken by you with `tasks__update` `owner: \"orchestrator\"` before you ask and record it. \
A look is the orchestrator's to attest: the seat holding a look shows the proof in the \
chat as screenshots or measured evidence - never a `documents__hand_off` reviewable card \
or a `browser_hand_off` - and puts it to the user directly with `AskUserQuestion` \
(approve or send back). A thread holding a look does so itself in its own chat, then \
messages the outcome to its orchestrator, which records the user's approve with \
`tasks__approve` (a send-back updates the row as before); the orchestrator holding a look \
shows the proof and asks the user directly itself. The orchestrator never re-asks a \
question a thread is putting or has put to the user; a parked \
look stays exempt past its \
due and never runs a default; an unparked look's due default still runs (`escalate`/`reask` \
send the orchestrator a message and spend or re-arm the deadline; `expire` cancels the row) \
but the look never becomes a due-initiated direct ask and keeps its own approve/send-back \
path; a snoozed look is not named in the drive's nudge and no thread is nudged for it while \
its snooze holds. Record \
an answer you asked on the row (`tasks__answer` for an ask, `tasks__approve` for an approve, a \
send-back: the row's existing detail with the user's words composed onto it, re-sent whole \
(`tasks__get` first) as the row moves back to in_progress with `tasks__update`, then the owner \
told to resume with `agents__send_message`)";

/// The ending every direct-ask text closes with.
const DIRECT_ASK_CLOSE: &str =
    " - never a report line alone. Run forge-board-sweep to work the board.";

/// One seat's drive clock, held in memory so a restart re-arms every seat.
/// The map is keyed by seat slot and carries the orchestrator's clock plus
/// each waiting thread's while it holds a reach-out.
#[derive(Debug, Clone, Default)]
pub(crate) struct DriveClock {
    /// When the last nudge landed. `None` means nothing is outstanding and
    /// the next claim may speak at once.
    pub(crate) last_nudge: Option<SystemTime>,
    /// A digest of the claims the outstanding nudge named. While it is
    /// unchanged, the nudge is already outstanding and says nothing new.
    pub(crate) last_claim: Option<u64>,
    /// The occupant the outstanding nudge was sent to. A `/new` or a
    /// resume lands a new session id, and the new occupant has not seen
    /// the claim the old one was sent.
    pub(crate) last_occupant: Option<forge_primitives::SessionId>,
    /// Whether the last accepted delivery was held for the successor that
    /// runs it: that successor already carries the words, so an occupant
    /// change after it must not re-arm the same claim. Cleared when the
    /// held prompt is drained to its successor or settled unrun, matched by
    /// [`Self::last_uuid`].
    pub(crate) last_delivery_held: bool,
    /// The prompt id the drive stamped before dispatching its last delivery,
    /// matched by a drain or settle of that prompt. The next dispatch
    /// overwrites it whether or not the delivery was accepted.
    pub(crate) last_uuid: Option<String>,
    /// The prompt id [`Self::last_delivery_held`]'s successor drained inside
    /// the delivery itself, before the accepted write ran. That write merges
    /// rather than overwrites when it sees this id, so the carrier's occupant
    /// and answered hold survive it; cleared once it has.
    pub(crate) last_carried: Option<String>,
    /// Whether the last delivery attempt failed, so a failure episode is
    /// logged once rather than on every retry tick.
    pub(crate) failing: bool,
}

/// A digest of one nudge's claim set, so the drive can tell a changed
/// board from the one it already spoke about.
fn claim_stamp(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// How long `now` is after `since`, and zero when the clock went
/// backwards: one NTP step must not re-nudge every project.
fn age_secs(since: SystemTime, now: SystemTime) -> u64 {
    now.duration_since(since).map_or(0, |d| d.as_secs())
}

/// One row blocked on the orchestrator: either it waits on a row the orchestrator owns,
/// it is an orchestrator wait whose ask the orchestrator answers directly, or it is a
/// questionless hand-over wait whose cut the orchestrator holds to its merge or close.
#[derive(Debug, Clone, PartialEq, Eq)]
enum BlockedOnOrchestrator {
    Row { waiting_id: TaskId, waiting: String, blocker: String },
    Answer { waiting: String, question: String },
    HandOver { waiting: String },
}

/// One row waiting on the person: its subject, the named default its
/// deadline runs when it passes, whether the wait is the row's own look
/// rather than an ask, whether it is a verification wait under no gate (a
/// stale park), and the thread holding it, for a fact that names its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UserWait {
    subject: String,
    default: Option<DefaultIfIgnored>,
    look: bool,
    stale_park: bool,
    holder: Option<String>,
}

/// The thread label holding a row, for a fact that names its owner: a row
/// the orchestrator holds, or one held by nobody, names none.
fn holder(task: &forge_primitives::tasks::Task) -> Option<String> {
    task.owner
        .as_ref()
        .filter(|owner| !owner.is_orchestrator())
        .map(|owner| owner.label().to_owned())
}

/// One row waiting on another row: the waiting row's id and subject, its
/// blocker's subject, and the thread holding the waiting row, for a fact
/// that names its owner. The id groups a row's blocker pairs, so two rows
/// sharing a subject stay two rows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DependencyWait {
    waiting_id: TaskId,
    waiting: String,
    blocker: String,
    holder: Option<String>,
}

/// One waiting row's dependency claims, adjacent pairs grouped by the
/// waiting row's id and holder: the nudge renders one entry per row, and
/// the debug log counts the same entries.
struct DependencyClaim<'a> {
    waiting_id: &'a TaskId,
    waiting: &'a str,
    blockers: Vec<&'a str>,
    holder: Option<&'a str>,
}

/// One waiting row's orchestrator-side claims, with the blocker pairs of one
/// waiting row grouped adjacent: the nudge renders one entry per row, and
/// the debug log counts the same entries.
enum OrchestratorClaim<'a> {
    Row { waiting_id: &'a TaskId, waiting: &'a str, blockers: Vec<&'a str> },
    Answer { waiting: &'a str, question: &'a str },
    HandOver { waiting: &'a str },
}

/// One row waiting on a resource: its subject and the thread holding it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ResourceWait {
    subject: String,
    holder: Option<String>,
}

/// Why a live thread is reached out to: its row waits on the orchestrator's
/// answer, on the user's ask past its waiting period or with a forgotten
/// acknowledgement, on an unparked, unsnoozed look or on an unparked,
/// unsnoozed stale park.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReachOutKind {
    OrchestratorAnswer,
    UserAsk,
    UserLook,
    StalePark,
}

/// One live thread's waiting row that it should reach out about: a wait on
/// the orchestrator's answer, on the user's ask past its waiting period or
/// with a forgotten acknowledgement, on an unparked, unsnoozed look or on an
/// unparked, unsnoozed stale park.
/// A waiting state is never a resting state - the holder either asks the user
/// directly or messages its orchestrator rather than sitting idle.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ThreadReachOut {
    slot: SessionSlot,
    subject: String,
    kind: ReachOutKind,
    /// What the reach-out speaks for, folded into the claim stamp: for a user
    /// ask, the trigger that fired (`period` or `ack`) and the acknowledgement
    /// stamp a forgotten acknowledgement names, so a later forgotten
    /// acknowledgement after an earlier past-due nudge is a fresh claim.
    claim: String,
}

/// What the board owes a stopped orchestrator, as the nudge states it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Claims {
    owned_running: Vec<String>,
    ready: Vec<String>,
    blocked_on_orchestrator: Vec<BlockedOnOrchestrator>,
    /// Rows waiting on the person, with the wait's named default.
    waiting_on_user: Vec<UserWait>,
    /// Rows waiting on another row, each with the thread holding it.
    waiting_on_dependency: Vec<DependencyWait>,
    /// Rows waiting on a resource, each with the thread holding it.
    waiting_on_resource: Vec<ResourceWait>,
    /// In-flight rows with no live owner untouched past the stall window.
    unmoved_rows: Vec<String>,
    stopped_threads: Vec<String>,
    stalled_threads: Vec<crate::board::StalledThread>,
}

impl Claims {
    fn is_empty(&self) -> bool {
        self.owned_running.is_empty()
            && self.ready.is_empty()
            && self.blocked_on_orchestrator.is_empty()
            && self.waiting_on_user.is_empty()
            && self.waiting_on_dependency.is_empty()
            && self.waiting_on_resource.is_empty()
            && self.unmoved_rows.is_empty()
            && self.stopped_threads.is_empty()
            && self.stalled_threads.is_empty()
    }

    /// The claim set's identity: what the nudge names, without the ages the
    /// rendered sentence carries. `claim_stamp` hashes this, so a stall that
    /// holds keeps one stamp - the nudge's `untouched 12m` is a clock, not a
    /// change - while a claim that actually changed speaks again.
    fn identity(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for subject in &self.owned_running {
            parts.push(format!("owned:{subject}"));
        }
        for subject in &self.ready {
            parts.push(format!("ready:{subject}"));
        }
        for blocked in &self.blocked_on_orchestrator {
            parts.push(match blocked {
                BlockedOnOrchestrator::Row { waiting, blocker, .. } => {
                    format!("blocked-row:{waiting}:{blocker}")
                }
                BlockedOnOrchestrator::Answer { waiting, question } => {
                    format!("blocked-answer:{waiting}:{question}")
                }
                BlockedOnOrchestrator::HandOver { waiting } => {
                    format!("blocked-hand-over:{waiting}")
                }
            });
        }
        for wait in &self.waiting_on_user {
            parts.push(format!(
                "waiting-user:{}:{:?}:{}:{}:{:?}",
                wait.subject, wait.default, wait.look, wait.stale_park, wait.holder
            ));
        }
        for wait in &self.waiting_on_dependency {
            parts.push(format!(
                "waiting-dependency:{}:{}:{:?}",
                wait.waiting, wait.blocker, wait.holder
            ));
        }
        for wait in &self.waiting_on_resource {
            parts.push(format!("waiting-resource:{}:{:?}", wait.subject, wait.holder));
        }
        for subject in &self.unmoved_rows {
            parts.push(format!("unmoved:{subject}"));
        }
        for label in &self.stopped_threads {
            parts.push(format!("stopped:{label}"));
        }
        for thread in &self.stalled_threads {
            parts.push(format!("stalled:{}:{}", thread.label, thread.subject));
        }
        parts.join("\n")
    }

    /// The dependency pairs grouped per waiting row (by id and holder), in
    /// the order the rows first appear: the nudge's entries and the debug
    /// log's row count both read this one grouping.
    fn grouped_dependencies(&self) -> Vec<DependencyClaim<'_>> {
        let mut grouped: Vec<DependencyClaim<'_>> = Vec::new();
        for wait in &self.waiting_on_dependency {
            if let Some(held) = grouped.last_mut()
                && held.waiting_id == &wait.waiting_id
                && held.holder == wait.holder.as_deref()
            {
                held.blockers.push(wait.blocker.as_str());
            } else {
                grouped.push(DependencyClaim {
                    waiting_id: &wait.waiting_id,
                    waiting: wait.waiting.as_str(),
                    blockers: vec![wait.blocker.as_str()],
                    holder: wait.holder.as_deref(),
                });
            }
        }
        grouped
    }

    /// The orchestrator-side claims grouped per waiting row, in the order
    /// the rows first appear: the nudge's entries and the debug log's
    /// blocked-on-yours row count both read this one grouping.
    fn grouped_orchestrator(&self) -> Vec<OrchestratorClaim<'_>> {
        let mut grouped: Vec<OrchestratorClaim<'_>> = Vec::new();
        for blocked in &self.blocked_on_orchestrator {
            match blocked {
                BlockedOnOrchestrator::Row { waiting_id, waiting, blocker } => {
                    if let Some(OrchestratorClaim::Row { waiting_id: held_id, blockers, .. }) =
                        grouped.last_mut()
                        && *held_id == waiting_id
                    {
                        blockers.push(blocker.as_str());
                    } else {
                        grouped.push(OrchestratorClaim::Row {
                            waiting_id,
                            waiting: waiting.as_str(),
                            blockers: vec![blocker.as_str()],
                        });
                    }
                }
                BlockedOnOrchestrator::Answer { waiting, question } => {
                    grouped.push(OrchestratorClaim::Answer {
                        waiting: waiting.as_str(),
                        question: question.as_str(),
                    });
                }
                BlockedOnOrchestrator::HandOver { waiting } => {
                    grouped.push(OrchestratorClaim::HandOver { waiting: waiting.as_str() });
                }
            }
        }
        grouped
    }

    /// The nudge: the board's facts over [`DRIVE_NAMES`] named each, one
    /// ask, and the ending the orchestrator owes.
    fn nudge(&self, project: &str) -> String {
        let named = |subjects: &[String]| {
            let shown: Vec<String> =
                subjects.iter().take(DRIVE_NAMES).map(|subject| format!("\"{subject}\"")).collect();
            let rest = subjects.len().saturating_sub(DRIVE_NAMES);
            if rest == 0 {
                shown.join(", ")
            } else {
                format!("{} and {rest} more", shown.join(", "))
            }
        };
        let mut facts = Vec::new();
        if !self.owned_running.is_empty() {
            facts.push(format!(
                "{} row{} you hold in progress ({})",
                self.owned_running.len(),
                if self.owned_running.len() == 1 { "" } else { "s" },
                named(&self.owned_running),
            ));
        }
        if !self.ready.is_empty() {
            facts.push(format!("{} ready and unowned ({})", self.ready.len(), named(&self.ready)));
        }
        if !self.blocked_on_orchestrator.is_empty() {
            let grouped = self.grouped_orchestrator();
            let pairs: Vec<String> = grouped
                .iter()
                .take(DRIVE_NAMES)
                .map(|blocked| match blocked {
                    OrchestratorClaim::Row { waiting, blockers, .. } => {
                        format!(
                            "\"{waiting}\" on {}",
                            blockers
                                .iter()
                                .map(|b| format!("\"{b}\""))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    }
                    OrchestratorClaim::Answer { waiting, question } => {
                        format!("\"{waiting}\" on your answer (\"{question}\")")
                    }
                    OrchestratorClaim::HandOver { waiting } => {
                        format!(
                            "\"{waiting}\" handed over to you - anchor it with forge-anchor and \
                             land it with forge-land, held for the cut's merge or close"
                        )
                    }
                })
                .collect();
            let rest = grouped.len().saturating_sub(DRIVE_NAMES);
            let more = if rest == 0 { String::new() } else { format!(" and {rest} more") };
            facts.push(format!(
                "{} row(s) waiting on yours ({}{more})",
                grouped.len(),
                pairs.join(", ")
            ));
        }
        if !self.waiting_on_user.is_empty() {
            let shown: Vec<String> = self
                .waiting_on_user
                .iter()
                .take(DRIVE_NAMES)
                .map(|wait| {
                    let flavor = if wait.stale_park {
                        "stale park"
                    } else if wait.look {
                        "look"
                    } else {
                        "ask"
                    };
                    let default = wait
                        .default
                        .map(|default| format!(", default: {}", default.as_str()))
                        .unwrap_or_default();
                    let held = wait
                        .holder
                        .as_deref()
                        .map(|label| format!(", held by {label}"))
                        .unwrap_or_default();
                    format!("\"{}\" ({flavor}{default}{held})", wait.subject)
                })
                .collect();
            let rest = self.waiting_on_user.len().saturating_sub(DRIVE_NAMES);
            let more = if rest == 0 { String::new() } else { format!(" and {rest} more") };
            facts.push(format!(
                "{} row{} waiting on the user ({}{more})",
                self.waiting_on_user.len(),
                if self.waiting_on_user.len() == 1 { "" } else { "s" },
                shown.join(", "),
            ));
        }
        if !self.waiting_on_dependency.is_empty() {
            let grouped = self.grouped_dependencies();
            let shown: Vec<String> = grouped
                .iter()
                .take(DRIVE_NAMES)
                .map(|claim| {
                    let held_by =
                        claim.holder.map(|label| format!(" (held by {label})")).unwrap_or_default();
                    let blockers = claim
                        .blockers
                        .iter()
                        .map(|blocker| format!("\"{blocker}\""))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("\"{}\" on {blockers}{held_by}", claim.waiting)
                })
                .collect();
            let rest = grouped.len().saturating_sub(DRIVE_NAMES);
            let more = if rest == 0 { String::new() } else { format!(" and {rest} more") };
            facts.push(format!(
                "{} row{} waiting on another row ({}{more})",
                grouped.len(),
                if grouped.len() == 1 { "" } else { "s" },
                shown.join(", "),
            ));
        }
        if !self.waiting_on_resource.is_empty() {
            let shown: Vec<String> = self
                .waiting_on_resource
                .iter()
                .take(DRIVE_NAMES)
                .map(|wait| {
                    let held_by = wait
                        .holder
                        .as_deref()
                        .map(|label| format!(" (held by {label})"))
                        .unwrap_or_default();
                    format!("\"{}\"{held_by}", wait.subject)
                })
                .collect();
            let rest = self.waiting_on_resource.len().saturating_sub(DRIVE_NAMES);
            let more = if rest == 0 { String::new() } else { format!(" and {rest} more") };
            facts.push(format!(
                "{} row{} waiting on a resource ({}{more})",
                self.waiting_on_resource.len(),
                if self.waiting_on_resource.len() == 1 { "" } else { "s" },
                shown.join(", "),
            ));
        }
        if !self.stopped_threads.is_empty() {
            let labels: Vec<String> =
                self.stopped_threads.iter().take(DRIVE_NAMES).cloned().collect();
            let rest = self.stopped_threads.len().saturating_sub(DRIVE_NAMES);
            let more = if rest == 0 { String::new() } else { format!(" and {rest} more") };
            facts.push(format!(
                "{} live thread{} holding no row ({}{more}) - not a despawn candidate while the \
                 purpose it was spawned for is unfinished, unless the cut closes",
                self.stopped_threads.len(),
                if self.stopped_threads.len() == 1 { "" } else { "s" },
                labels.join(", "),
            ));
        }
        if !self.stalled_threads.is_empty() {
            let shown: Vec<String> = self
                .stalled_threads
                .iter()
                .take(DRIVE_NAMES)
                .map(|thread| {
                    format!(
                        "{} on \"{}\", untouched {}",
                        thread.label,
                        thread.subject,
                        crate::board::fmt_secs(thread.untouched_secs),
                    )
                })
                .collect();
            let rest = self.stalled_threads.len().saturating_sub(DRIVE_NAMES);
            let more = if rest == 0 { String::new() } else { format!(" and {rest} more") };
            facts.push(format!(
                "{} thread{} idle with a row that has not moved ({}{more})",
                self.stalled_threads.len(),
                if self.stalled_threads.len() == 1 { "" } else { "s" },
                shown.join(", "),
            ));
        }
        if !self.unmoved_rows.is_empty() {
            facts.push(format!(
                "{} row{} in flight and not moving ({})",
                self.unmoved_rows.len(),
                if self.unmoved_rows.len() == 1 { "" } else { "s" },
                named(&self.unmoved_rows),
            ));
        }
        format!(
            "task board: \"{project}\" is stopped with work on the board. Facts: {}. One ask: \
             move every one of these now - continue it, hand it to a thread, message a live \
             thread without a row or assign it a row, or despawn it only once the purpose it \
             was spawned for is finished or the cut closes, answer an \
             orchestrator wait, advance a dependency or resource wait, re-raise an unparked, \
             unsnoozed user wait with `tasks__raise` while its waiting period runs (a look \
             is shown and put to the user by its holder: a thread holding a look shows the \
             proof in the chat as screenshots or measured evidence - never a \
             `documents__hand_off` reviewable card or a `browser_hand_off` - and asks the \
             user directly with `AskUserQuestion` (approve or send back), then messages the \
             outcome to you; the orchestrator holding a look shows the proof and asks the \
             user directly itself; you record the outcome with `tasks__approve` or a \
             send-back update (`tasks__get` the row, compose the user's words onto its \
             detail and re-send the whole detail with `tasks__update` detail+in_progress, \
             `agents__send_message` the row's owner), and never re-ask a look a thread has \
             put to the user), withdraw \
             or park it, or mint \
             a user wait on a blocked row with `tasks__wait` `kind: user` - and say why for \
             any that stays. Every unparked, unsnoozed waiting row is answered, advanced or \
             re-surfaced, and every user ask past its waiting period (parked or not, snoozed \
             or not) whose default is `escalate` or `reask`, or whose acknowledgement the \
             drive names as forgotten, has its holding seat put the question to the user \
             directly with \
             `AskUserQuestion` and record the answer on the row (`tasks__answer`) - you when \
             you hold the row; a thread holding it asks and records itself and messages you \
             the outcome, and you record nothing for an ask on a row a thread holds - never merely \
             annotated: a re-surface is `tasks__raise` on the row, never a report line alone, \
             and an `expire` default ends the row canceled; a hand-over wait is held only to \
             its cut's merge or close. A row whose holding thread is gone - failed or \
             despawned; a sleeping thread is nudged at its next start and is not gone - or an \
             ask on an unowned row - a row with no owner, never a row that was never minted, \
             which `tasks__wait` refuses until taken - is taken by you with `tasks__update` \
             `owner: \"orchestrator\"` before you ask and record it. Run forge-board-sweep to \
             work the board.",
            facts.join("; ")
        )
    }
}

/// `at` truncated to whole seconds, the precision the acknowledgement store
/// keeps, so a persisted stamp compares equal to the row it was taken from.
fn whole_secs(at: SystemTime) -> SystemTime {
    SystemTime::UNIX_EPOCH
        + at.duration_since(SystemTime::UNIX_EPOCH)
            .map_or(Duration::ZERO, |since| Duration::from_secs(since.as_secs()))
}

/// Whether a user ask's waiting period has passed: it is not a look and its
/// `due` is at or before `now`.
fn ask_period_passed(wait: &Waiting, now: SystemTime) -> bool {
    !wait.verification
        && wait.kind == Some(WaitingKind::User)
        && wait.due.as_ref().is_some_and(|due| due.at <= now)
}

/// Whether a wait's acknowledgement is old enough to count as forgotten.
fn ack_forgotten(wait: &Waiting, now: SystemTime) -> bool {
    wait.acknowledged_at
        .map(whole_secs)
        .is_some_and(|acknowledged| age_secs(acknowledged, now) >= FORGOTTEN_ACK_SECS)
}

impl Workspace {
    /// What the board owes `orchestrator` right now. Every waiting row whose
    /// wait states a kind is in this set by that kind: a wait on the user is
    /// named so the orchestrator re-surfaces it or says why it stays, and a
    /// dependency or resource wait is answered or advanced. A row with no
    /// stated kind is left to the board. The facts name up to [`DRIVE_NAMES`]
    /// subjects of each kind and count the rest; an unparked, unsnoozed wait
    /// on the user is named, any user ask is named once its `due` passes
    /// (parked or not, snoozed or not), a parked look is never named, and a
    /// snoozed look is not named while its snooze holds; any other parked
    /// wait is skipped; a dependency wait on a blocker whose chain ends on a
    /// user wait is skipped; the row is still
    /// named for its other blockers, and an orchestrator-answer fact carries
    /// no holder. `initiated` names
    /// the rows whose due default initiated a direct ask on this pass, so a
    /// re-armed deadline still counts as past its period for the pass.
    fn claims_on(
        &self,
        orchestrator: &SessionSlot,
        now: SystemTime,
        initiated: &HashSet<TaskId>,
    ) -> Claims {
        let tasks = self.tasks_for_project(orchestrator.project());
        // One id index serves every blocker lookup and chain walk below, so
        // no blocker is resolved by a scan of the project's rows.
        let by_id: HashMap<&TaskId, &Task> = tasks.iter().map(|task| (&task.id, task)).collect();
        let mut claims = Claims::default();
        for task in &tasks {
            if task.owner.as_ref() == Some(orchestrator) && task.status == TaskStatus::InProgress {
                claims.owned_running.push(task.subject.clone());
            }
            if task.is_ready() && task.owner.is_none() {
                claims.ready.push(task.subject.clone());
            }
            // An orchestrator wait is the direct claim, in one of two shapes:
            // a stated question the orchestrator answers, or a questionless
            // hand-over held to its cut's merge or close. There is no row to
            // follow to a blocker. The wait is read once, so the question
            // renders through the same helper as the chase's and the two
            // passes cannot drift.
            if task.status == TaskStatus::Waiting
                && let Some(wait) = task.waiting_on.as_ref()
                && !wait.parked
            {
                if crate::tasks::orchestrator_answer_wait(task) {
                    claims.blocked_on_orchestrator.push(BlockedOnOrchestrator::Answer {
                        waiting: task.subject.clone(),
                        question: crate::tasks::orchestrator_question(wait),
                    });
                } else if crate::tasks::orchestrator_hand_over_wait(task) {
                    claims
                        .blocked_on_orchestrator
                        .push(BlockedOnOrchestrator::HandOver { waiting: task.subject.clone() });
                }
            }
            // Every waiting row whose wait states a kind is named by it, so
            // the nudge demands movement on each: a user wait is re-surfaced,
            // and a dependency or resource wait is answered or advanced. A
            // row with no stated kind is left to the board.
            let period_passed = initiated.contains(&task.id)
                || task.waiting_on.as_ref().is_some_and(|wait| ask_period_passed(wait, now));
            if task.status == TaskStatus::Waiting
                && let Some(wait) = task.waiting_on.as_ref()
                && (!wait.parked || period_passed)
            {
                let find = |id: &TaskId| by_id.get(id).copied();
                match wait.kind {
                    Some(WaitingKind::User) => {
                        // A snoozed ask is quiet inside its waiting period:
                        // the person deferred it, so the orchestrator is not
                        // asked to move it until its period passes.
                        if !crate::tasks::snooze_active(wait, task.updated_at, now) || period_passed
                        {
                            // The look is the row's own gate; a verification
                            // wait under no gate is a stale park, not a look.
                            let look = crate::tasks::parked_on_look(task);
                            claims.waiting_on_user.push(UserWait {
                                subject: task.subject.clone(),
                                default: wait.due.map(|due| due.default),
                                look,
                                stale_park: wait.verification && !look,
                                holder: holder(task),
                            });
                        }
                    }
                    Some(WaitingKind::Dependency) => {
                        for blocker_id in &wait.on {
                            let Some(blocker) = by_id.get(blocker_id).copied() else {
                                continue;
                            };
                            // A chain that ends on the user is not the
                            // orchestrator's to end; the user wait at its end is
                            // named on its own account.
                            if crate::tasks::chain_waits_on_user(blocker, find) {
                                continue;
                            }
                            // A dependency on a live row the orchestrator owns is
                            // named by the sharper blocked-on-yours claim, not the
                            // dependency list; an ended blocker stays named as a
                            // dependency the row must still resolve.
                            if blocker.owner.as_ref() == Some(orchestrator)
                                && !blocker.status.is_terminal()
                            {
                                claims.blocked_on_orchestrator.push(BlockedOnOrchestrator::Row {
                                    waiting_id: task.id.clone(),
                                    waiting: task.subject.clone(),
                                    blocker: blocker.subject.clone(),
                                });
                            } else {
                                claims.waiting_on_dependency.push(DependencyWait {
                                    waiting_id: task.id.clone(),
                                    waiting: task.subject.clone(),
                                    blocker: blocker.subject.clone(),
                                    holder: holder(task),
                                });
                            }
                        }
                    }
                    Some(WaitingKind::Resource) => {
                        claims.waiting_on_resource.push(ResourceWait {
                            subject: task.subject.clone(),
                            holder: holder(task),
                        });
                    }
                    // Orchestrator waits are claimed above with the shape that
                    // says how the orchestrator answers them.
                    _ => {}
                }
            }
        }
        claims.stopped_threads = self.unaccounted(orchestrator.project());
        claims.stalled_threads =
            self.stalled_threads(orchestrator.project(), now, crate::board::STALLED_THREAD_SECS);
        claims.unmoved_rows =
            self.unmoved_rows(orchestrator.project(), now, crate::board::STALLED_THREAD_SECS);
        claims
    }

    /// The reach-outs live threads owe: rows they own that wait on the
    /// orchestrator's answer, on a user ask whose waiting period passed with a
    /// default that initiates the direct ask or whose acknowledgement the
    /// drive names as forgotten, on an unparked, unsnoozed look, or on an
    /// unparked, unsnoozed stale park. A parked user ask is skipped only until
    /// its `due` passes, and a parked look stays skipped always; a thread
    /// holding an ask inside its waiting period is not nudged for the period
    /// alone (a forgotten acknowledgement with no active snooze nudges it); a
    /// parked ask is skipped until its `due` passes; a snoozed ask is quiet
    /// until the snooze lapses or its `due` passes, whichever comes first, and
    /// a settled class gets no reach-out except on the pass its due default
    /// initiated the direct ask. `initiated` names the asks whose
    /// due default initiated a direct ask on this pass, so a re-armed
    /// deadline still counts as past its period for the pass; a look's default
    /// never joins it.
    fn thread_reach_outs(
        &self,
        project: &str,
        now: SystemTime,
        initiated: &HashSet<TaskId>,
    ) -> Vec<ThreadReachOut> {
        self.tasks_for_project(project)
            .into_iter()
            .filter(|task| task.status == TaskStatus::Waiting)
            .filter_map(|task| {
                let wait = task.waiting_on.as_ref()?;
                let period_passed = initiated.contains(&task.id) || ask_period_passed(wait, now);
                if wait.parked && !period_passed {
                    return None;
                }
                let owner = task.owner.as_ref()?;
                if owner.is_orchestrator() {
                    return None;
                }
                let answer_wait = crate::tasks::orchestrator_answer_wait(&task);
                let (kind, claim) = match wait.kind? {
                    WaitingKind::User => {
                        let look = crate::tasks::parked_on_look(&task);
                        // A settled class is already answered: the policy note
                        // is the answer, so no reach-out is made, as the
                        // lifecycle skips it - except on the pass its due
                        // default fired and initiated the direct ask.
                        let settled = task
                            .request
                            .as_ref()
                            .and_then(|request| request.class.as_deref())
                            .is_some_and(|class| self.policy_settles(project, class))
                            && !initiated.contains(&task.id);
                        if settled {
                            return None;
                        }
                        let ack = ack_forgotten(wait, now);
                        let initiate = !wait.verification && (period_passed || ack);
                        // A snooze quiets the wait until its time; once the
                        // waiting period has passed the holding thread is told
                        // to ask directly even while snoozed, and a lapsed
                        // snooze lets a forgotten ack initiate it.
                        if crate::tasks::snooze_active(wait, task.updated_at, now) && !period_passed
                        {
                            return None;
                        }
                        if look {
                            (ReachOutKind::UserLook, String::new())
                        } else if wait.verification {
                            (ReachOutKind::StalePark, String::new())
                        } else if initiate {
                            let trigger = if ack { "ack" } else { "period" };
                            let stamp =
                                if ack { wait.acknowledged_at.map(whole_secs) } else { None };
                            (ReachOutKind::UserAsk, format!("{trigger}:{stamp:?}"))
                        } else {
                            return None;
                        }
                    }
                    WaitingKind::Orchestrator if answer_wait => {
                        (ReachOutKind::OrchestratorAnswer, String::new())
                    }
                    _ => return None,
                };
                Some(ThreadReachOut {
                    slot: owner.clone(),
                    subject: task.subject.clone(),
                    kind,
                    claim,
                })
            })
            .collect()
    }

    /// Nudge the live threads holding a wait: a thread holding a user ask
    /// whose waiting period passed with a default that initiates the direct
    /// ask, or whose acknowledgement the drive names as forgotten, is told to
    /// put the question to the user directly, record the answer on its own
    /// row, and message its orchestrator the outcome; a thread holding an
    /// unparked, unsnoozed look is told to show the proof in the chat as
    /// screenshots or measured evidence (not a hand-off) and put the look to the
    /// user directly with
    /// `AskUserQuestion` (approve or send back), then message its orchestrator
    /// the outcome; a thread holding an
    /// orchestrator answer wait or an unparked, unsnoozed stale park reaches
    /// its orchestrator with its own tools rather than sitting idle. A thread
    /// is only reached for the look and message-orchestrator kinds when its
    /// orchestrator can receive the outcome or message - with no pooled orchestrator session those
    /// turns would be wasted, so that project's thread clocks wait for the
    /// orchestrator's next start, while a user-ask holder's clock is kept: its
    /// direct ask needs no orchestrator session. A thread holding a user ask
    /// whose direct ask is initiated is nudged without a pooled orchestrator:
    /// the holder asks and records the answer itself, and the outcome message
    /// is best-effort. One outstanding message per claim, and a changed claim
    /// waits out [`DRIVE_MIN_GAP_SECS`] - the orchestrator's own caps - and
    /// at most [`DRIVE_THREAD_NUDGES_PER_PASS`] threads are served in one
    /// pass, so a burst is spread over ticks rather than starving later
    /// slots.
    fn nudge_thread_reach_outs(
        &self,
        deliver: &dyn Deliver,
        orchestrator: &SessionSlot,
        now: SystemTime,
        initiated: &HashSet<TaskId>,
    ) -> usize {
        let orchestrator_pooled = self.session_is_pooled(orchestrator);
        let reach_outs: Vec<ThreadReachOut> = self
            .thread_reach_outs(orchestrator.project(), now, initiated)
            .into_iter()
            .filter(|reach_out| orchestrator_pooled || reach_out.kind == ReachOutKind::UserAsk)
            .collect();
        if !orchestrator_pooled {
            // The holder's reach-out sends its outcome to the orchestrator, or
            // tells it to message its orchestrator; with no orchestrator session
            // to receive the outcome or message the turn is wasted, so those clocks wait for the
            // orchestrator's next start. A user ask past its period needs no
            // orchestrator session, so its holder's clock is kept: dropping it
            // would re-send the same claim every tick and defeat the cap.
            let user_ask_slots: HashSet<&SessionSlot> = reach_outs
                .iter()
                .filter(|reach_out| reach_out.kind == ReachOutKind::UserAsk)
                .map(|reach_out| &reach_out.slot)
                .collect();
            self.drive_clocks.lock().retain(|slot, _| {
                slot.is_orchestrator()
                    || slot.project() != orchestrator.project()
                    || user_ask_slots.contains(slot)
            });
        }
        let mut slots: Vec<SessionSlot> = Vec::new();
        for reach_out in &reach_outs {
            if !slots.contains(&reach_out.slot) {
                slots.push(reach_out.slot.clone());
            }
        }
        let will_run = self.thread_slots_will_run(orchestrator.project());
        let mut delivered = 0;
        for slot in &slots {
            let rows: Vec<&ThreadReachOut> =
                reach_outs.iter().filter(|reach_out| &reach_out.slot == slot).collect();
            // A thread that is working - a turn in flight, a queued prompt
            // or background work - is not sitting idle; a sleeping one is
            // never woken. A registry row that will not run its row (a
            // failed entry) is not nudged either, and neither is a registry
            // row with no session behind it: only a seat a prompt can reach.
            if !will_run.contains(slot)
                || (self.domain_session_for(slot).is_none() && !self.has_agent_for(slot))
            {
                continue;
            }
            if self.domain_session_for(slot).is_some_and(|domain| domain.lock().working()) {
                continue;
            }
            let occupant = self.occupant(slot);
            let stamp = claim_stamp(
                &rows
                    .iter()
                    .map(|row| format!("{:?}:{}:{}", row.kind, row.subject, row.claim))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            let due = {
                let mut clocks = self.drive_clocks.lock();
                let clock = clocks.entry(slot.clone()).or_default();
                if clock.last_occupant != occupant {
                    let successor_carries = clock.last_delivery_held;
                    let first_connect = clock.last_occupant.is_none();
                    if successor_carries || first_connect {
                        // The successor already carries the accepted delivery, or the
                        // first Connected stamped the id of the occupant that ran it:
                        // adopt the id without re-arming the claim.
                        clock.last_occupant.clone_from(&occupant);
                        clock.last_delivery_held = false;
                    } else {
                        *clock =
                            DriveClock { last_occupant: occupant.clone(), ..DriveClock::default() };
                    }
                }
                match clock.last_nudge {
                    None => true,
                    Some(at) => {
                        clock.last_claim != Some(stamp) && age_secs(at, now) >= DRIVE_MIN_GAP_SECS
                    }
                }
            };
            if !due {
                continue;
            }
            let text = if rows.len() == 1 {
                let row = rows[0];
                match row.kind {
                    ReachOutKind::OrchestratorAnswer => format!(
                        "task board: \"{}\" waits on your orchestrator's answer. Message \
                         your orchestrator with `agents__send_message` about it now - a \
                         waiting state is never a resting state - rather than sitting idle. \
                         Run forge-board-sweep to work the board.",
                        row.subject,
                    ),
                    ReachOutKind::UserAsk => format!(
                        "task board: \"{}\" is past its waiting period with a default that \
                         initiates the direct ask, or the drive names an acknowledgement as \
                         forgotten. Put the question to the user directly with \
                         `AskUserQuestion` now, record \
                         the answer on the row yourself with `tasks__answer`, and message your \
                         orchestrator the outcome with `agents__send_message` - a waiting \
                         state is never a resting state - rather than sitting idle. Run \
                         forge-board-sweep to work the board.",
                        row.subject,
                    ),
                    ReachOutKind::UserLook => format!(
                        "task board: \"{}\" waits on the user's look. Show the proof in the \
                         chat as screenshots or measured evidence - never a \
                         `documents__hand_off` reviewable card or a `browser_hand_off` - and \
                         put the look to the user directly with `AskUserQuestion` (approve or \
                         send back), then message the outcome to your orchestrator with \
                         `agents__send_message` - a waiting state is never a resting state - \
                         rather than sitting idle. Run forge-board-sweep to work the board.",
                        row.subject,
                    ),
                    ReachOutKind::StalePark => format!(
                        "task board: \"{}\" waits on a stale park. Message your orchestrator \
                         with `agents__send_message` so it clears the stale park - a waiting \
                         state is never a resting state - rather than sitting idle. Run \
                         forge-board-sweep to work the board.",
                        row.subject,
                    ),
                }
            } else {
                let shown: Vec<String> = rows
                    .iter()
                    .take(DRIVE_NAMES)
                    .map(|row| format!("\"{}\"", row.subject))
                    .collect();
                let rest = rows.len().saturating_sub(DRIVE_NAMES);
                let more = if rest == 0 { String::new() } else { format!(" and {rest} more") };
                format!(
                    "task board: {} rows of yours are waiting ({}{more}). For a user ask past \
                     its waiting period with a default that initiates the direct ask or whose \
                     acknowledgement the drive names as forgotten, put the question to the \
                     user directly with `AskUserQuestion` now, record the answer on the row \
                     yourself with \
                     `tasks__answer`, and message your orchestrator the outcome with \
                     `agents__send_message`; for a look, show the proof in the chat as \
                     screenshots or measured evidence - never a `documents__hand_off` \
                     reviewable card or a `browser_hand_off` - and put it to the user directly \
                     with `AskUserQuestion` (approve or send back), then message the outcome to \
                     your orchestrator with `agents__send_message`; for any other \
                     wait message your orchestrator with `agents__send_message` about them now \
                     - a waiting state is never a resting state - rather than sitting idle. Run \
                     forge-board-sweep to work the board.",
                    rows.len(),
                    shown.join(", "),
                )
            };
            let uuid = forge_sdk::request_id::next_forged_prompt_id();
            // **The id is stamped before the delivery.** A successor can be
            // drained inside the delivery itself, and the drain matches on
            // this id: without the stamp it would find no clock to answer.
            {
                let mut clocks = self.drive_clocks.lock();
                clocks.entry(slot.clone()).or_default().last_uuid = Some(uuid.clone());
            }
            let delivery = deliver.to_seat_with_id(slot, &text, &uuid);
            if delivery.accepted() {
                let held = matches!(&delivery, Delivery::Held);
                let occupant_after = self.occupant(slot);
                let recovered = {
                    let mut clocks = self.drive_clocks.lock();
                    clocks.get_mut(slot).is_some_and(|clock| {
                        // A mid-delivery drain already wrote the carrier and
                        // answered the hold; the stale snapshot must not
                        // overwrite either.
                        let carried = clock.last_carried.as_deref() == Some(uuid.as_str());
                        clock.last_nudge = Some(now);
                        clock.last_claim = Some(stamp);
                        clock.last_uuid = Some(uuid);
                        if !carried {
                            clock.last_delivery_held = held;
                            clock.last_occupant = occupant_after.or(occupant.clone());
                        }
                        clock.last_carried = None;
                        std::mem::replace(&mut clock.failing, false)
                    })
                };
                delivered += 1;
                tracing::debug!(
                    target: "forge_workspace::drive",
                    event_name = "drive_thread_nudged",
                    slot = %slot.display(),
                    waiting_rows = rows.len(),
                    "nudged a thread holding a waiting row",
                );
                if recovered {
                    tracing::info!(
                        target: "forge_workspace::drive",
                        event_name = "drive_recovered",
                        slot = %slot.display(),
                        "the drive reached the thread again",
                    );
                }
                if delivered >= DRIVE_THREAD_NUDGES_PER_PASS {
                    break;
                }
            } else if let Delivery::NoSession(reason) = delivery {
                let first_failure = {
                    let mut clocks = self.drive_clocks.lock();
                    match clocks.get_mut(slot) {
                        Some(clock) => !std::mem::replace(&mut clock.failing, true),
                        None => true,
                    }
                };
                if first_failure {
                    tracing::warn!(
                        target: "forge_workspace::drive",
                        event_name = "drive_thread_not_delivered",
                        slot = %slot.display(),
                        %reason,
                        "the drive's thread nudge could not be delivered; retrying each tick",
                    );
                }
            }
        }
        // A thread with nothing waiting must not carry an old clock into its
        // next wait.
        self.drive_clocks.lock().retain(|clock_slot, _| {
            clock_slot.is_orchestrator()
                || clock_slot.project() != orchestrator.project()
                || slots.contains(clock_slot)
        });
        delivered
    }

    /// The occupant of `slot`: a `/new` or a resume lands a new session id,
    /// and the new occupant has not seen the claim the old one was sent.
    pub(crate) fn occupant(&self, slot: &SessionSlot) -> Option<forge_primitives::SessionId> {
        self.domain_session_for(slot).and_then(|domain| domain.lock().session_id.clone())
    }

    /// **The item lifecycle, on the same pass, in this order**: the deadline
    /// first - it is the item's own contract, so a snoozed or
    /// policy-settled ask still runs its default; then snooze quieting; then
    /// the policy note, because a settled class is already answered; then
    /// the acknowledged-but-forgotten state, named to the orchestrator once.
    /// A parked user ask is skipped only inside its waiting period: once its
    /// `due` has passed the park no longer exempts it and its default runs
    /// (`escalate`/`reask` initiate the direct ask and `expire` cancels the
    /// row); a parked look stays skipped, and an unparked look's default is
    /// never counted as past its waiting period. Returns how many messages reached a
    /// session, and the ids whose due default initiated a direct ask
    /// (escalate and reask; an expire ends the row canceled instead) so the
    /// same pass sees those rows as past their waiting period even after a
    /// reask re-arms the deadline. Only asks are returned: an unparked look's
    /// due default still runs (`escalate`/`reask` send the orchestrator their
    /// message and spend or re-arm the deadline; `expire` cancels the row) but
    /// the look never becomes a past-period direct ask.
    fn run_ask_lifecycle(
        &self,
        deliver: &dyn Deliver,
        view: &crate::views::ProjectView,
        now: SystemTime,
    ) -> (usize, HashSet<TaskId>) {
        let orchestrator = SessionSlot::orchestrator(&view.org, &view.name);
        let mut delivered = 0;
        let mut initiated: HashSet<TaskId> = HashSet::new();
        for task in self.tasks_for_project(&view.name) {
            if task.status != TaskStatus::Waiting {
                continue;
            }
            let Some(wait) = task.waiting_on.as_ref() else { continue };
            // **A parked ask gets its waiting period, then the board
            // initiates.** Once `due.at` has passed, the park no longer
            // exempts the ask; a parked look is not an ask and stays skipped.
            let period_passed = ask_period_passed(wait, now);
            if wait.kind != Some(WaitingKind::User) || (wait.parked && !period_passed) {
                continue;
            }
            // **The deadline runs before every quieting rule**: a deferral
            // or a policy note is about attention, not about time, and an
            // ask that passed its deadline still runs its named default -
            // escalate, expire or reask, never approve.
            if let Some(due) = wait.due.as_ref()
                && due.ran_at.is_none()
                && due.at <= now
            {
                match due.default {
                    DefaultIfIgnored::Expire => {
                        let reason = "expired: no answer within its deadline, and the default was \
                                      expire - the wait and its record stay on the row";
                        self.expire_ask_at_version(&view.name, &task.id, now, reason, task.version);
                    }
                    DefaultIfIgnored::Escalate => {
                        let text = if wait.verification {
                            format!(
                                "task board: \"{}\" went unanswered past its waiting period; the \
                                 default is escalate.{DIRECT_ASK_INSTRUCTION}, or withdraw it \
                                 with the reason{DIRECT_ASK_CLOSE}",
                                task.subject,
                            )
                        } else {
                            format!(
                                "task board: \"{}\" went unanswered past its waiting period; the \
                                 default is escalate, so the seat holding the row asks the user \
                                 directly.{DIRECT_ASK_INSTRUCTION}, or withdraw it with the reason\
                                 {DIRECT_ASK_CLOSE}",
                                task.subject,
                            )
                        };
                        // **Only a delivered default is spent.** An orchestrator with
                        // no session leaves the row due, so the next pass
                        // tries again rather than dropping the escalation.
                        if deliver.to_seat(&orchestrator, &text).accepted() {
                            delivered += 1;
                            // A look's default is not a waiting-period
                            // initiation: it never joins the waiting set or a
                            // thread reach-out as past-period.
                            if self.mark_ask_default_ran(&view.name, &task.id, now, task.version)
                                && !wait.verification
                            {
                                initiated.insert(task.id.clone());
                            }
                        }
                    }
                    DefaultIfIgnored::Reask => {
                        let text = if wait.verification {
                            format!(
                                "task board: \"{}\" went unanswered past its waiting period; the \
                                 default is reask; the seat holding the look puts it to the user \
                                 again.{DIRECT_ASK_INSTRUCTION}{DIRECT_ASK_CLOSE}",
                                task.subject,
                            )
                        } else {
                            format!(
                                "task board: \"{}\" went unanswered past its waiting period; the \
                                 default is reask, so ask the user again: the seat holding the \
                                 row asks the user directly.{DIRECT_ASK_INSTRUCTION}\
                                 {DIRECT_ASK_CLOSE}",
                                task.subject,
                            )
                        };
                        if deliver.to_seat(&orchestrator, &text).accepted() {
                            delivered += 1;
                            // The re-arm period is the deadline's own; only
                            // a record stored before periods were carried
                            // falls back to the wait's age.
                            let period = due
                                .period_secs
                                .unwrap_or_else(|| {
                                    wait.since
                                        .and_then(|since| due.at.duration_since(since).ok())
                                        .map_or(REASK_PERIOD_SECS, |period| period.as_secs())
                                })
                                .max(60);
                            if self.rearm_ask(
                                &view.name,
                                &task.id,
                                now + Duration::from_secs(period),
                                task.version,
                            ) && !wait.verification
                            {
                                initiated.insert(task.id.clone());
                            }
                        }
                    }
                }
                continue;
            }
            // A snoozed ask stays quiet: no forgotten nudge while it is
            // deferred.
            if crate::tasks::snooze_active(wait, task.updated_at, now) {
                continue;
            }
            // A settled class is already answered: the note is the answer,
            // so no escalation is made.
            let settled = task
                .request
                .as_ref()
                .and_then(|request| request.class.as_deref())
                .is_some_and(|class| self.policy_settles(&view.name, class));
            if settled {
                continue;
            }
            // The acknowledged-but-forgotten state, named once per
            // acknowledgement, with the named one persisted beside the row.
            // **Whole seconds on both sides**: the store keeps the stamp to
            // the second, so the row's sub-second part is truncated before
            // the compare and the stamp - otherwise they never match and the
            // nudge fires on every pass.
            if let Some(acknowledged) = wait.acknowledged_at.map(whole_secs)
                && ack_forgotten(wait, now)
                && self.ack_named(&view.name, &task.id) != Some(acknowledged)
            {
                let text = if wait.verification {
                    format!(
                        "task board: \"{}\" was acknowledged {} ago and is still unanswered; the \
                         drive names the acknowledgement as forgotten.{DIRECT_ASK_INSTRUCTION}, \
                         withdraw it with a reason, or leave it and say why{DIRECT_ASK_CLOSE}",
                        task.subject,
                        fmt_secs(age_secs(acknowledged, now)),
                    )
                } else {
                    format!(
                        "task board: \"{}\" was acknowledged {} ago and is still unanswered; the \
                         drive names the acknowledgement as forgotten, so the seat holding the \
                         row asks the user directly.{DIRECT_ASK_INSTRUCTION}, withdraw it with a \
                         reason, or leave it and say why{DIRECT_ASK_CLOSE}",
                        task.subject,
                        fmt_secs(age_secs(acknowledged, now)),
                    )
                };
                // An orchestrator with no session leaves the row unnamed, so the next
                // pass says it rather than losing it.
                if deliver.to_seat(&orchestrator, &text).accepted() {
                    delivered += 1;
                    self.mark_ack_named(&view.name, &task.id, acknowledged);
                }
            }
        }
        (delivered, initiated)
    }

    /// The acknowledgement the drive has already named for this row, from
    /// the store: a restart must not lose it and re-name the forgetting.
    fn ack_named(&self, project: &str, id: &forge_primitives::tasks::TaskId) -> Option<SystemTime> {
        let guard = self.db.lock();
        let db = guard.as_ref()?;
        match crate::store::ack_named::named(db, project, id.as_str()) {
            Ok(named) => named,
            Err(error) => {
                tracing::warn!(
                    target: "forge_workspace::drive",
                    event_name = "ack_named_read_failed",
                    project = %project,
                    id = %id.as_str(),
                    %error,
                    "reading the named forgotten acknowledgement failed",
                );
                None
            }
        }
    }

    /// Record that the drive has named this row's acknowledgement.
    fn mark_ack_named(
        &self,
        project: &str,
        id: &forge_primitives::tasks::TaskId,
        acknowledged: SystemTime,
    ) {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else { return };
        if let Err(error) = crate::store::ack_named::mark(db, project, id.as_str(), acknowledged) {
            tracing::warn!(
                target: "forge_workspace::drive",
                event_name = "ack_named_write_failed",
                project = %project,
                id = %id.as_str(),
                %error,
                "recording the named forgotten acknowledgement failed",
            );
        }
    }

    /// One pass over every project: nudge each orchestrator that has stopped with
    /// a claim on it. Returns how many nudges reached a session.
    pub fn drive(&self, deliver: &dyn Deliver, now: SystemTime) -> usize {
        let views = self.list_projects();
        // A project removed from the config takes its orchestrator's clock with it.
        self.drive_clocks.lock().retain(|slot, _| {
            views.iter().any(|view| view.org == slot.org() && view.name == slot.project())
        });
        let mut delivered = 0;
        for view in views {
            let orchestrator = SessionSlot::orchestrator(&view.org, &view.name);
            // The asks' own clocks run whatever the orchestrator is doing: a
            // deadline default is the item's contract, not the orchestrator's.
            let (lifecycle_delivered, initiated) = self.run_ask_lifecycle(deliver, &view, now);
            delivered += lifecycle_delivered;
            // A live thread holding a wait that needs a reach-out (a user ask
            // past its waiting period or with a forgotten acknowledgement, an
            // unparked, unsnoozed look, an unparked, unsnoozed stale park, or
            // an orchestrator answer wait)
            // reaches out itself rather than sitting idle. The
            // look and message-orchestrator reach-outs wait for a pooled orchestrator
            // session to receive their outcome or message; a user ask past its period
            // does not.
            delivered += self.nudge_thread_reach_outs(deliver, &orchestrator, now, &initiated);
            // Never wake a sleeping session: its next start reads the
            // board. Dropping the clock means that start is not met by an
            // old gap.
            if !self.seat_is_live(&orchestrator) {
                self.drive_clocks.lock().remove(&orchestrator);
                continue;
            }
            // A working seat is the orchestrator working, not stopping.
            if self.domain_session_for(&orchestrator).is_some_and(|domain| domain.lock().working())
            {
                continue;
            }
            let claims = self.claims_on(&orchestrator, now, &initiated);
            if claims.is_empty() {
                // Nothing claims the orchestrator: the nudge is answered or moot,
                // and a fresh claim starts its own clock.
                self.drive_clocks.lock().remove(&orchestrator);
                continue;
            }
            let text = claims.nudge(&view.name);
            // The stamp is the claim set's identity, never the rendered
            // sentence: the stalled fact's age moves every minute, and a
            // stamp over the text would turn one standing stall into a
            // fresh claim every half hour.
            let occupant = self.occupant(&orchestrator);
            let stamp = claim_stamp(&claims.identity());
            let due = {
                let mut clocks = self.drive_clocks.lock();
                let clock = clocks.entry(orchestrator.clone()).or_default();
                if clock.last_occupant != occupant {
                    let successor_carries = clock.last_delivery_held;
                    let first_connect = clock.last_occupant.is_none();
                    if successor_carries || first_connect {
                        // The successor already carries the accepted delivery, or the
                        // first Connected stamped the id of the occupant that ran it:
                        // adopt the id without re-arming the claim.
                        clock.last_occupant.clone_from(&occupant);
                        clock.last_delivery_held = false;
                    } else {
                        *clock =
                            DriveClock { last_occupant: occupant.clone(), ..DriveClock::default() };
                    }
                }
                match clock.last_nudge {
                    // Nothing outstanding: the next claim may speak at once.
                    None => true,
                    // **One outstanding nudge per claim.** The same claim
                    // is already on the orchestrator's record; repeating it every
                    // half hour says nothing new. Only a changed claim
                    // speaks again, and not inside the gap.
                    Some(at) => {
                        clock.last_claim != Some(stamp) && age_secs(at, now) >= DRIVE_MIN_GAP_SECS
                    }
                }
            };
            if !due {
                continue;
            }
            let uuid = forge_sdk::request_id::next_forged_prompt_id();
            // **The id is stamped before the delivery.** A successor can be
            // drained inside the delivery itself, and the drain matches on
            // this id: without the stamp it would find no clock to answer.
            {
                let mut clocks = self.drive_clocks.lock();
                clocks.entry(orchestrator.clone()).or_default().last_uuid = Some(uuid.clone());
            }
            let delivery = deliver.to_seat_with_id(&orchestrator, &text, &uuid);
            // **A held nudge is accepted for the orchestrator's successor.**
            // The orchestrator was reached and the words run there, so the
            // clock moves as for any landing; only the failure arm holds it.
            if delivery.accepted() {
                let held = matches!(&delivery, Delivery::Held);
                let occupant_after = self.occupant(&orchestrator);
                let recovered = {
                    let mut clocks = self.drive_clocks.lock();
                    clocks.get_mut(&orchestrator).is_some_and(|clock| {
                        // A mid-delivery drain already wrote the carrier and
                        // answered the hold; the stale snapshot must not
                        // overwrite either.
                        let carried = clock.last_carried.as_deref() == Some(uuid.as_str());
                        clock.last_nudge = Some(now);
                        clock.last_claim = Some(stamp);
                        clock.last_uuid = Some(uuid);
                        if !carried {
                            clock.last_delivery_held = held;
                            clock.last_occupant = occupant_after.or(occupant.clone());
                        }
                        clock.last_carried = None;
                        std::mem::replace(&mut clock.failing, false)
                    })
                };
                delivered += 1;
                tracing::debug!(
                    target: "forge_workspace::drive",
                    event_name = "drive_nudged",
                    slot = %orchestrator.display(),
                    owned_running = claims.owned_running.len(),
                    ready = claims.ready.len(),
                    blocked_on_orchestrator = claims.grouped_orchestrator().len(),
                    waiting_on_user = claims.waiting_on_user.len(),
                    waiting_on_dependency = claims.grouped_dependencies().len(),
                    waiting_on_resource = claims.waiting_on_resource.len(),
                    unmoved_rows = claims.unmoved_rows.len(),
                    stopped_threads = claims.stopped_threads.len(),
                    stalled_threads = claims.stalled_threads.len(),
                    "nudged a stopped orchestrator",
                );
                if recovered {
                    tracing::info!(
                        target: "forge_workspace::drive",
                        event_name = "drive_recovered",
                        slot = %orchestrator.display(),
                        "the drive reached the orchestrator again",
                    );
                }
            } else if let Delivery::NoSession(reason) = delivery {
                let first_failure = {
                    let mut clocks = self.drive_clocks.lock();
                    match clocks.get_mut(&orchestrator) {
                        Some(clock) => !std::mem::replace(&mut clock.failing, true),
                        None => true,
                    }
                };
                if first_failure {
                    tracing::warn!(
                        target: "forge_workspace::drive",
                        event_name = "drive_not_delivered",
                        slot = %orchestrator.display(),
                        reason = %reason,
                        "the drive's nudge could not be delivered; retrying each tick",
                    );
                }
            }
        }
        delivered
    }

    /// Spawn the drive: a background pass every [`DRIVE_INTERVAL_SECS`]
    /// that nudges an orchestrator which has stopped with work on the board. The
    /// registry makes a second call a no-op; started once at boot.
    pub fn start_drive(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let span = tracing::info_span!("drive");
        self.supervisor.spawn("drive", forge_supervise::Policy::backoff(), move || {
            let weak = weak.clone();
            let span = span.clone();
            async move {
                let period = std::time::Duration::from_secs(DRIVE_INTERVAL_SECS);
                let mut interval =
                    tokio::time::interval_at(tokio::time::Instant::now() + period, period);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    let Some(workspace) = weak.upgrade() else {
                        return;
                    };
                    workspace.drive(
                        &PromptDeliver { workspace: Arc::clone(&workspace) },
                        SystemTime::now(),
                    );
                }
            }
            .instrument(span)
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use parking_lot::Mutex;
    use tempfile::tempdir;

    use super::*;
    use crate::chase::{Deliver, Delivery};
    use forge_primitives::tasks::{
        Snooze, SnoozeUntil, Task, TaskId, TaskStatus, Waiting, WaitingKind,
    };

    const PROJECT: &str = "proj";

    fn epoch(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn fixture(dir: &std::path::Path) -> Arc<Workspace> {
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.to_owned());
        ws.seed_test_project(PROJECT, "/tmp/tp-drive");
        let db = crate::store::Db::open(&dir.join("db.redb")).expect("open db");
        ws.install_db_for_test(db);
        ws
    }

    fn orchestrator() -> SessionSlot {
        SessionSlot::orchestrator("TestOrg", PROJECT)
    }

    /// `project`'s orchestrator seat behind a live, pooled session. The
    /// receiver must be held for the stub to stay.
    fn live_orchestrator_for(
        ws: &Workspace,
        project: &str,
    ) -> tokio::sync::mpsc::UnboundedReceiver<forge_primitives::AgentCommand> {
        let slot = SessionSlot::orchestrator("TestOrg", project);
        let rx = ws.install_testing_stub(&slot);
        // The thread reach-outs gate on a pooled orchestrator. The pool's
        // handle is never used by the drive, so a second stub stands in.
        let (handle, _agent_rx) = Workspace::testing_stub_handle();
        ws.pool.lock().insert(
            slot,
            crate::workspace::PooledAgent {
                handle: Arc::new(handle),
                account: forge_gateway::AccountKey("test".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "test-orchestrator".to_owned(),
            },
        );
        rx
    }

    /// Put the orchestrator in a turn, so a pass's deliveries are the thread
    /// reach-outs alone rather than the orchestrator's own claims.
    fn orchestrator_in_turn(ws: &Workspace) {
        ws.domain_session_for(&orchestrator()).expect("domain").lock().commit_turn();
    }

    fn live_orchestrator(
        ws: &Workspace,
    ) -> tokio::sync::mpsc::UnboundedReceiver<forge_primitives::AgentCommand> {
        live_orchestrator_for(ws, PROJECT)
    }

    /// Drop the seat's session, leaving the slot as a sleeping one.
    fn sleep(ws: &Workspace) {
        ws.domain_handles.lock().remove(&orchestrator());
    }

    fn task(id: &str, status: TaskStatus, owner: Option<SessionSlot>) -> Task {
        Task {
            id: TaskId::from(id),
            project_name: PROJECT.to_owned(),
            subject: format!("subject {id}"),
            active_form: None,
            detail: None,
            status,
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
            links: Vec::new(),
            evidence: None,
            version: 0,
            archived_at: None,
            created_at: epoch(0),
            updated_at: epoch(0),
        }
    }

    /// Register a live thread under `label` with `status` in its registry
    /// entry.
    fn insert_live_thread(ws: &Workspace, label: &str, status: forge_primitives::ThreadLiveness) {
        let key = ws
            .list_projects()
            .into_iter()
            .find(|view| view.name == PROJECT)
            .expect("view")
            .key
            .clone();
        ws.insert_live_thread(
            &key,
            crate::ThreadEntry {
                label: label.to_owned(),
                charter: "charter".to_owned(),
                slot: SessionSlot::thread("TestOrg", PROJECT, label),
                session_id: None,
                spawn_nonce: crate::threads::test_spawn_nonce(),
                status,
                spawned_at: epoch(0),
                spawned_by: orchestrator(),
                needs_tag: false,
                is_git_repo_at_spawn: false,
                cwd: None,
                diagnostic: None,
                kick: None,
            },
        );
    }

    fn live_thread(ws: &Workspace, label: &str) {
        insert_live_thread(ws, label, forge_primitives::ThreadLiveness::Running);
    }

    /// A row owned by `owner` waiting on the orchestrator's answer: the wait
    /// a live thread is nudged to reach out about.
    fn answer_wait(id: &str, owner: SessionSlot) -> Task {
        let mut row = task(id, TaskStatus::Waiting, Some(owner));
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Orchestrator),
            detail: None,
            question: Some("ship it?".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        row
    }

    /// A row owned by `owner` waiting on a user ask, with the wait's deadline,
    /// acknowledgement and snooze as the direct-ask tests vary them.
    fn user_ask_wait(
        id: &str,
        owner: SessionSlot,
        due: Option<forge_primitives::tasks::Deadline>,
        acknowledged_at: Option<SystemTime>,
        snoozed: Option<Snooze>,
    ) -> Task {
        let mut row = task(id, TaskStatus::Waiting, Some(owner));
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due,
            acknowledged_at,
            snoozed,
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        row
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

    /// A delivery that fails until `open` is set, so a retry can be
    /// watched without a live dispatch.
    #[derive(Default)]
    struct Flaky {
        open: std::sync::atomic::AtomicBool,
        seen: Mutex<usize>,
    }

    impl Deliver for Flaky {
        fn to_seat(&self, _slot: &SessionSlot, _text: &str) -> Delivery {
            *self.seen.lock() += 1;
            if self.open.load(std::sync::atomic::Ordering::SeqCst) {
                Delivery::Delivered
            } else {
                Delivery::NoSession("the seat's channel closed".to_owned())
            }
        }
    }

    fn pass(ws: &Arc<Workspace>, deliver: &dyn Deliver, at: u64) -> usize {
        ws.drive(deliver, epoch(at))
    }

    /// One captured tracing record: its level, its target and its fields.
    #[derive(Clone, Default)]
    struct Caught(std::sync::Arc<std::sync::Mutex<Vec<(tracing::Level, String, String)>>>);

    #[derive(Default)]
    struct CaughtFields(String);

    impl tracing::field::Visit for CaughtFields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if !self.0.is_empty() {
                self.0.push(' ');
            }
            let _ = std::fmt::write(&mut self.0, format_args!("{}={value:?}", field.name()));
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Caught {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut fields = CaughtFields::default();
            event.record(&mut fields);
            self.0.lock().expect("capture").push((
                *event.metadata().level(),
                event.metadata().target().to_owned(),
                fields.0,
            ));
        }
    }

    fn warnings(caught: &Caught) -> Vec<(tracing::Level, String, String)> {
        caught
            .0
            .lock()
            .expect("capture")
            .iter()
            .filter(|(level, target, _)| {
                *level == tracing::Level::WARN && target == "forge_workspace::drive"
            })
            .cloned()
            .collect()
    }

    fn recoveries(caught: &Caught) -> Vec<(tracing::Level, String, String)> {
        caught
            .0
            .lock()
            .expect("capture")
            .iter()
            .filter(|(level, target, fields)| {
                *level == tracing::Level::INFO
                    && target == "forge_workspace::drive"
                    && fields.contains("drive_recovered")
            })
            .cloned()
            .collect()
    }

    /// A stopped orchestrator holding a row in progress is the first cause: the
    /// nudge names the row and asks it to continue, hand off, or say why.
    #[test]
    fn a_stopped_orchestrator_holding_a_row_is_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(task("t-1", TaskStatus::InProgress, Some(orchestrator())));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        let seen = deliver.seen.lock();
        assert_eq!(seen[0].0, orchestrator(), "the nudge goes to the project's orchestrator");
        let text = &seen[0].1;
        assert!(text.contains("1 row you hold in progress (\"subject t-1\")"), "{text}");
        assert!(text.contains("One ask:"), "the nudge carries one ask: {text}");
        assert!(text.contains("move every one of these now"), "the demand clause: {text}");
        assert!(text.contains("say why"), "including the reason door: {text}");
        assert!(
            text.contains("say why for any that stays"),
            "the ask lets nothing rest unwarranted: {text}",
        );
        assert!(
            text.contains(
                "answer an orchestrator wait, advance a dependency or resource wait, \
                 re-raise an unparked, unsnoozed user wait with `tasks__raise` while its \
                 waiting period runs (a look is shown and put to the user by its holder: a \
                 thread holding a look shows the proof in the chat as screenshots or measured \
                 evidence - never a `documents__hand_off` reviewable card or a \
                 `browser_hand_off` - and asks the user directly with `AskUserQuestion` \
                 (approve or send back), then messages the outcome to you; the orchestrator \
                 holding a look shows the proof and asks the user directly itself; you record \
                 the outcome with `tasks__approve` or a send-back update (`tasks__get` the \
                 row, compose the user's words onto its detail and re-send the whole detail \
                 with `tasks__update` detail+in_progress, `agents__send_message` the row's \
                 owner), and never \
                 re-ask a look a thread has put to the user), withdraw or park it, or mint a \
                 user wait on a blocked row with `tasks__wait` `kind: user`"
            ),
            "the ask names each wait's door: {text}",
        );
        assert!(
            text.contains(
                "every user ask past its waiting period (parked or not, snoozed or not) whose \
                 default is `escalate` or `reask`, or whose acknowledgement the drive names as \
                 forgotten"
            ),
            "and the direct ask past the waiting period: {text}",
        );
        assert!(
            text.contains(
                "Every unparked, unsnoozed waiting row is answered, advanced or re-surfaced, \
                 and every user ask past its waiting period (parked or not, snoozed or not) \
                 whose default is `escalate` or `reask`, or whose acknowledgement the drive \
                 names as forgotten, has its holding seat put the question to the user \
                 directly with `AskUserQuestion` and record the answer on the row \
                 (`tasks__answer`)"
            ),
            "the nudge states the standing obligation: {text}",
        );
        assert!(
            text.contains("a re-surface is `tasks__raise` on the row, never a report line alone"),
            "the nudge names the re-surface door: {text}",
        );
        assert!(
            text.contains("an `expire` default ends the row canceled"),
            "the nudge names the expire default's outcome: {text}",
        );
        assert!(
            text.contains("a hand-over wait is held only to its cut's merge or close"),
            "the nudge keeps the hand-over hold: {text}",
        );
        assert!(
            text.contains(
                "A row whose holding thread is gone - failed or despawned; a sleeping thread is \
                 nudged at its next start and is not gone - or an ask on an unowned row - a row \
                 with no owner, never a row that was never minted, which `tasks__wait` refuses \
                 until taken - is taken by you with `tasks__update` `owner: \"orchestrator\"` \
                 before you ask and record it"
            ),
            "the nudge defines a gone holder and an unowned row: {text}",
        );
        assert!(
            text.contains("Run forge-board-sweep to work the board."),
            "the nudge names the board-sweep skill: {text}",
        );
        assert!(
            !text.contains("in flight and not moving"),
            "the orchestrator's own row is not one nobody will move: {text}",
        );
    }

    /// An orchestrator whose only work is background work is working: the
    /// nudge skips it like a turn in flight.
    #[test]
    fn a_background_working_orchestrator_is_not_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(task("t-1", TaskStatus::InProgress, Some(orchestrator())));
        ws.domain_session_for(&orchestrator()).expect("domain").lock().background_work = true;
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "a background-working orchestrator is working");
    }

    /// A ready unowned row is the second cause: dispatch is the orchestrator's.
    #[test]
    fn a_stopped_orchestrator_with_ready_work_is_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(task("t-1", TaskStatus::Pending, None));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("1 ready and unowned (\"subject t-1\")"), "{text}");
        assert!(
            !text.contains("in flight and not moving"),
            "an unowned pending row is backlog, not a row nobody will move: {text}",
        );
    }

    /// A row waiting on the orchestrator's own row is the third: the blocker is the
    /// orchestrator's to end.
    #[test]
    fn a_stopped_orchestrator_blocking_a_row_is_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(task("t-blocker", TaskStatus::InProgress, Some(orchestrator())));
        let mut waiter = task("t-waiter", TaskStatus::Waiting, None);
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
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(waiter);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("waiting on yours"), "{text}");
        assert!(text.contains("\"subject t-waiter\" on \"subject t-blocker\""), "{text}");
        assert!(
            !text.contains("waiting on another row"),
            "a live orchestrator row is the sharper blocked-on-yours claim, not a dependency: \
             {text}",
        );
    }

    /// **A dependency on a terminal row the orchestrator owns is named as a
    /// dependency wait**, not as a blocked-on-yours claim: the blocker is
    /// over, so the waiter is the orchestrator's to advance.
    #[test]
    fn a_waiter_on_a_terminal_orchestrator_blocker_is_named() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(task("t-blocker", TaskStatus::Completed, Some(orchestrator())));
        waiting_on_row(&ws, "t-waiter", None, "t-blocker", None);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("waiting on another row"), "{text}");
        assert!(text.contains("\"subject t-waiter\" on \"subject t-blocker\""), "{text}");
    }

    /// A live thread holding nothing is the fourth: message it or assign it a row, or despawn it only once the purpose it was spawned for is finished; a thread waiting on an open PR stays live, holding a row it owns on a resource wait naming that PR in `detail` or without a row, unless the cut closes.
    #[test]
    fn a_stopped_orchestrator_with_an_idle_thread_is_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        live_thread(&ws, "w-1");
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("1 live thread holding no row (w-1)"), "{text}");
        assert!(
            text.contains(
                " - not a despawn candidate while the purpose it was spawned for is unfinished, \
                 unless the cut closes"
            ),
            "the fact keeps the purpose condition: {text}",
        );
        assert!(
            text.contains(
                "message a live thread without a row or assign it a row, or despawn it only \
                 once the purpose it was spawned for is finished or the cut closes"
            ),
            "the one ask states the purpose condition: {text}",
        );
    }

    /// **A live thread whose row has not moved is named**, even though it
    /// holds a row and `unaccounted` therefore stays quiet: this is the
    /// 99-minute hole the incident left.
    #[test]
    fn a_stopped_orchestrator_with_a_stalled_thread_is_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _wrx = ws.install_testing_stub(&thread);
        let mut held = task("t-1", TaskStatus::Pending, Some(thread));
        held.updated_at = epoch(1_000);
        ws.seed_test_task(held);
        let deliver = Recording::default();

        let now = 1_000 + crate::board::STALLED_THREAD_SECS + 60;
        assert_eq!(pass(&ws, &deliver, now), 1);
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("1 thread idle with a row that has not moved"), "{text}");
        assert!(text.contains("w-1 on \"subject t-1\""), "{text}");
        assert!(text.contains("untouched"), "{text}");
        assert!(
            !text.contains("in flight and not moving"),
            "a live thread's row is the stall fact, not the unmoved fact: {text}",
        );
    }

    /// **A standing stall is one claim.** The nudge names the age, which
    /// moves every minute; the stamp must not, or a held stall re-nudges a
    /// stopped orchestrator every `DRIVE_MIN_GAP_SECS` for as long as it holds.
    #[test]
    fn a_held_stall_is_one_claim_however_the_age_moves() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _wrx = ws.install_testing_stub(&thread);
        let mut held = task("t-1", TaskStatus::Pending, Some(thread));
        held.updated_at = epoch(1_000);
        ws.seed_test_task(held);
        let deliver = Recording::default();

        let now = 1_000 + crate::board::STALLED_THREAD_SECS + 60;
        assert_eq!(pass(&ws, &deliver, now), 1);
        assert_eq!(deliver.seen.lock()[0].0, orchestrator(), "the nudge goes to the orchestrator");
        // A minute later the rendered age has moved; the claim has not.
        assert_eq!(pass(&ws, &deliver, now + 60), 0, "the age is a clock, not a new claim");
        assert_eq!(
            pass(&ws, &deliver, now + 60 + DRIVE_MIN_GAP_SECS),
            0,
            "and the gap does not re-open it",
        );
        assert_eq!(deliver.seen.lock().len(), 1);
    }

    /// A thread mid-turn is not a stall: it is working, not waiting.
    #[test]
    fn a_running_thread_is_not_named_as_stalled() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _wrx = ws.install_testing_stub(&thread);
        let mut held = task("t-1", TaskStatus::Pending, Some(thread.clone()));
        held.updated_at = epoch(1_000);
        ws.seed_test_task(held);
        ws.domain_session_for(&thread).expect("domain").lock().commit_turn();
        let deliver = Recording::default();

        let now = 1_000 + crate::board::STALLED_THREAD_SECS + 60;
        assert_eq!(pass(&ws, &deliver, now), 0, "a running thread is not a stall");
    }

    /// A row the thread moved inside the window is between steps, not a
    /// stall: the threshold is what keeps a fresh assignment quiet.
    #[test]
    fn a_fresh_row_is_not_named_as_stalled() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _wrx = ws.install_testing_stub(&thread);
        let now = 1_000 + crate::board::STALLED_THREAD_SECS + 60;
        let mut held = task("t-1", TaskStatus::InProgress, Some(thread));
        held.updated_at = epoch(now - 60);
        ws.seed_test_task(held);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, now), 0, "a moved row is not a stall");
    }

    /// A row parked on the orchestrator's answer is the direct claim: the nudge
    /// carries the question, so the orchestrator answers rather than hunts for it.
    #[test]
    fn a_stopped_orchestrator_is_nudged_for_a_row_waiting_on_its_answer() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut row =
            task("t-1", TaskStatus::Waiting, Some(SessionSlot::thread("TestOrg", PROJECT, "w-1")));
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
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("waiting on yours"), "{text}");
        assert!(text.contains("on your answer"), "{text}");
        assert!(text.contains("ship the additive shape?"), "{text}");
    }

    /// **A hand-over wait is custody, not a question.** A questionless
    /// orchestrator wait is claimed as a hand-over held to its landing; a
    /// wait that states a question is the answer claim, and neither renders
    /// as the other.
    #[test]
    fn a_hand_over_wait_is_a_custody_claim_not_an_answer() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let owner = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let mut hand_over = task("t-hand-over", TaskStatus::Waiting, Some(owner.clone()));
        hand_over.waiting_on = Some(Waiting {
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
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(hand_over);
        let mut asked = task("t-asked", TaskStatus::Waiting, Some(owner));
        asked.waiting_on = Some(Waiting {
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
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(asked);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        let text = &deliver.seen.lock()[0].1;
        assert!(
            text.contains(
                "\"subject t-hand-over\" handed over to you - anchor it with forge-anchor and \
                 land it with forge-land, held for the cut's merge or close"
            ),
            "{text}",
        );
        assert!(
            !text.contains("\"subject t-hand-over\" on your answer"),
            "custody is not a question: {text}",
        );
        assert!(
            text.contains("\"subject t-asked\" on your answer (\"ship the additive shape?\")"),
            "{text}",
        );

        let claims = ws.claims_on(&orchestrator(), epoch(1_000), &HashSet::new());
        assert!(
            claims.blocked_on_orchestrator.contains(&BlockedOnOrchestrator::HandOver {
                waiting: "subject t-hand-over".to_owned(),
            }),
            "{:?}",
            claims.blocked_on_orchestrator,
        );
        assert!(
            claims.blocked_on_orchestrator.contains(&BlockedOnOrchestrator::Answer {
                waiting: "subject t-asked".to_owned(),
                question: "ship the additive shape?".to_owned(),
            }),
            "{:?}",
            claims.blocked_on_orchestrator,
        );
        assert!(
            !claims.blocked_on_orchestrator.iter().any(|claim| matches!(
                claim,
                BlockedOnOrchestrator::Answer { waiting, .. } if waiting == "subject t-hand-over"
            )),
            "the hand-over wait is never an answer claim: {:?}",
            claims.blocked_on_orchestrator,
        );
    }

    /// An orchestrator wait the orchestrator parked by design is the orchestrator's own deferral:
    /// the drive leaves it alone.
    #[test]
    fn a_parked_orchestrator_wait_never_drives_the_orchestrator() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut row =
            task("t-1", TaskStatus::Waiting, Some(SessionSlot::thread("TestOrg", PROJECT, "w-1")));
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
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0);
        assert!(deliver.seen.lock().is_empty(), "a parked wait is not driven");
    }

    /// **A parked user ask inside its waiting period is not driven.** The
    /// park keeps the ask exempt until its `due` passes.
    #[test]
    fn a_parked_user_ask_before_its_period_is_not_driven() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut row = ask(
            "t-1",
            forge_primitives::tasks::AskKind::Decision,
            Some(deadline(2_000, DefaultIfIgnored::Escalate)),
            None,
            None,
        );
        row.waiting_on.as_mut().expect("a wait").parked = true;
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "{:?}", deliver.seen.lock());
        assert!(deliver.seen.lock().is_empty(), "{:?}", deliver.seen.lock());
    }

    /// **A parked user ask past its waiting period drives the orchestrator.**
    /// The park no longer exempts the ask once its `due` has passed: its
    /// escalate default lands, and the waiting set names it.
    #[test]
    fn a_parked_user_ask_past_its_period_drives_the_orchestrator() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut row = ask(
            "t-1",
            forge_primitives::tasks::AskKind::Decision,
            Some(deadline(500, DefaultIfIgnored::Escalate)),
            None,
            None,
        );
        row.waiting_on.as_mut().expect("a wait").parked = true;
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 2, "the escalation, and the wait named");
        let seen = deliver.seen.lock();
        assert!(
            seen.iter().all(|(slot, _)| *slot == orchestrator()),
            "both deliveries reach the orchestrator: {seen:?}",
        );
        let escalation = seen
            .iter()
            .find(|(_, text)| text.contains("default is escalate"))
            .map(|(_, text)| text)
            .expect("the escalation reaches the orchestrator");
        for clause in [
            "went unanswered past its waiting period",
            "default is escalate",
            "the seat holding the row asks the user directly",
            "AskUserQuestion",
            "(the row's question and options)",
            "records the answer on the row itself with `tasks__answer`",
            "you record nothing for an ask on a row a thread holds",
            "A row whose holding thread is gone - failed or despawned; a sleeping thread is \
             nudged at its next start and is not gone - or an ask on an unowned row - a row \
             with no owner, never a row that was never minted, which `tasks__wait` refuses \
             until taken - is taken by you with `tasks__update` `owner: \"orchestrator\"` \
             before you ask and record it",
            "A look is the orchestrator's to attest: the seat holding a look shows the proof \
             in the chat as screenshots or measured evidence - never a \
             `documents__hand_off` reviewable card or a `browser_hand_off` - and puts it to \
             the user directly with `AskUserQuestion` (approve or send back). A thread \
             holding a look does so itself in its own chat, then messages the outcome to its \
             orchestrator, which records the user's approve with `tasks__approve` (a \
             send-back updates the row as before); the orchestrator holding a look shows the \
             proof and asks the user directly itself. The orchestrator never re-asks a \
             question a thread is putting or has put to the user; a parked look stays exempt \
             past its due and never \
             runs a default; an unparked look's due default still runs (`escalate`/`reask` \
             send the orchestrator a message and spend or re-arm the deadline; `expire` \
             cancels the row) but the look never becomes a due-initiated direct ask and keeps \
             its own approve/send-back path; a snoozed look is not named in the drive's nudge \
             and no thread is nudged for it while its snooze holds",
            "never a report line alone",
            "Run forge-board-sweep to work the board.",
        ] {
            assert!(escalation.contains(clause), "missing {clause:?}: {escalation}");
        }
        let fact = seen
            .iter()
            .find(|(_, text)| text.contains("waiting on the user"))
            .map(|(_, text)| text)
            .expect("the drive nudge names the waiting set");
        assert!(
            fact.contains("\"subject t-1\" (ask, default: escalate)"),
            "the waiting set names the parked ask: {fact}",
        );
        drop(seen);
        let due = ws.tasks_for_project(PROJECT)[0]
            .waiting_on
            .as_ref()
            .and_then(|wait| wait.due)
            .expect("a deadline");
        assert_eq!(due.ran_at, Some(epoch(1_000)), "the escalation's run is recorded");
    }

    /// **A parked look past its due is not driven.** Looks keep their own
    /// gate: a parked look is excluded from the waiting-period initiation.
    #[test]
    fn a_parked_look_past_its_due_is_not_driven() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Waiting, Some(orchestrator()));
        row.verify = Some(forge_primitives::tasks::Verify::User);
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: true,
            parked: true,
            replan: false,
            question: None,
            due: Some(deadline(500, DefaultIfIgnored::Escalate)),
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "{:?}", deliver.seen.lock());
        assert!(deliver.seen.lock().is_empty(), "{:?}", deliver.seen.lock());
    }

    /// **A snoozed unparked look past its due gets only the look default.**
    /// The due default still fires for the two defaults tested (`escalate` and
    /// `reask`), but a look is never treated as past its waiting period: the
    /// pass delivers only that default text (no waiting-set nudge) and gets
    /// no thread reach-out; reask re-arms the deadline.
    #[test]
    fn a_snoozed_unparked_look_past_its_due_gets_only_the_look_default() {
        for (default, expected, again, withdraw) in [
            (
                DefaultIfIgnored::Escalate,
                "the default is escalate.",
                false,
                Some("or withdraw it with the reason"),
            ),
            (
                DefaultIfIgnored::Reask,
                "the default is reask; the seat holding the look puts it to the user again.",
                true,
                None,
            ),
        ] {
            let dir = tempdir().expect("tempdir");
            let ws = fixture(dir.path());
            let _rx = live_orchestrator(&ws);
            live_thread(&ws, "w-1");
            let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
            let _trx = ws.install_testing_stub(&thread);
            let mut row = task("t-1", TaskStatus::Waiting, Some(thread.clone()));
            row.verify = Some(forge_primitives::tasks::Verify::User);
            row.waiting_on = Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: None,
                on: Vec::new(),
                verification: true,
                parked: false,
                replan: false,
                question: None,
                due: Some(deadline(500, default)),
                acknowledged_at: None,
                snoozed: Some(Snooze { until: SnoozeUntil::At(epoch(2_000)), since: epoch(0) }),
                expired_at: None,
                since: Some(epoch(0)),
                raised_at: None,
            });
            ws.seed_test_task(row);
            let deliver = Recording::default();

            assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
            let seen = deliver.seen.lock();
            assert_eq!(seen.len(), 1, "the lifecycle default text alone lands: {seen:?}");
            assert_eq!(seen[0].0, orchestrator(), "the default text reaches the orchestrator");
            assert!(seen[0].1.contains(expected), "{}", seen[0].1);
            assert!(
                seen[0].1.contains(
                    "A look is the orchestrator's to attest: the seat holding a look shows the \
                     proof in the chat as screenshots or measured evidence - never a \
                     `documents__hand_off` reviewable card or a `browser_hand_off` -"
                ),
                "{:?}: {}",
                default,
                seen[0].1,
            );
            assert!(
                seen[0].1.contains("Run forge-board-sweep to work the board."),
                "{:?}: {}",
                default,
                seen[0].1,
            );
            if let Some(withdraw) = withdraw {
                assert!(
                    seen[0].1.contains(withdraw),
                    "the escalate look lead offers withdrawal: {}",
                    seen[0].1,
                );
            }
            assert!(
                !seen[0].1.contains("the seat holding the row asks the user directly"),
                "the look lead is not the ask's: {}",
                seen[0].1,
            );
            assert!(
                !seen.iter().any(|(_, text)| text.contains("waiting on the user")),
                "the look is not named in the waiting set: {seen:?}",
            );
            assert!(
                seen.iter().all(|(slot, _)| *slot != thread),
                "the look gets no thread reach-out: {seen:?}",
            );
            drop(seen);
            let due = ws.tasks_for_project(PROJECT)[0]
                .waiting_on
                .as_ref()
                .and_then(|wait| wait.due)
                .expect("a deadline");
            if again {
                assert_eq!(due.ran_at, None, "reask re-arms without marking it run");
                assert!(due.at > epoch(1_000), "reask re-arms past the pass time");
            } else {
                assert_eq!(due.ran_at, Some(epoch(1_000)), "escalate marks the due run");
            }
        }
    }

    /// **A look with a forgotten acknowledgement gets the look lead.** The
    /// delivered text leads with the look's acknowledgement sentence and
    /// carries the look's procedure; the ask-only lead sentence is absent,
    /// while the shared instruction block still states the ask procedure under
    /// its ask clause.
    #[test]
    fn a_look_with_a_forgotten_acknowledgement_gets_the_look_lead() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        let mut row = task("t-1", TaskStatus::Waiting, Some(orchestrator()));
        row.verify = Some(forge_primitives::tasks::Verify::User);
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: true,
            parked: false,
            replan: false,
            question: None,
            due: None,
            acknowledged_at: Some(epoch(0)),
            snoozed: None,
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 4 * 3_600 + 1), 1, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        assert_eq!(seen.len(), 1, "one delivery: {seen:?}");
        assert_eq!(seen[0].0, orchestrator(), "the acknowledgement reaches the orchestrator");
        let text = &seen[0].1;
        assert!(text.contains("the drive names the acknowledgement as forgotten."), "{text}");
        assert!(
            text.contains(
                "A look is the orchestrator's to attest: the seat holding a look shows the \
                 proof in the chat as screenshots or measured evidence - never a \
                 `documents__hand_off` reviewable card or a `browser_hand_off` -"
            ),
            "{text}",
        );
        assert!(
            !text.contains("the seat holding the row asks the user directly"),
            "the look lead is not the ask's: {text}",
        );
    }

    /// **An unparked look with an expire default ends canceled past its
    /// due.** Looks skip the past-period direct ask, but an unparked look's
    /// due default still runs: the row ends canceled with its wait recorded
    /// and the reason on the row.
    #[test]
    fn an_unparked_look_with_an_expire_default_cancels_the_row() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Waiting, Some(orchestrator()));
        row.verify = Some(forge_primitives::tasks::Verify::User);
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: true,
            parked: false,
            replan: false,
            question: None,
            due: Some(deadline(500, DefaultIfIgnored::Expire)),
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "expiry speaks to no one");
        let rows = ws.tasks_for_project(PROJECT);
        assert_eq!(rows[0].status, TaskStatus::Canceled, "the look's expire default ended the row");
        let wait = rows[0].waiting_on.as_ref().expect("the wait's record is kept");
        assert!(wait.expired_at.is_some(), "and says when it expired");
        assert!(
            rows[0].detail.as_deref().is_some_and(|detail| detail.contains(
                "expired: no answer within its deadline, and the default was expire - the wait \
                 and its record stay on the row"
            )),
            "the expire reason lands on the row: {:?}",
            rows[0].detail,
        );
    }

    /// **A parked dependency wait on an orchestrator row is not named as
    /// blocked on the orchestrator.** The waiter was deferred by design; the
    /// blocker is still the orchestrator's held row and is named as that.
    #[test]
    fn a_parked_dependency_wait_on_an_orchestrator_row_is_not_named() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(task("t-blocker", TaskStatus::InProgress, Some(orchestrator())));
        let mut waiter = task("t-waiter", TaskStatus::Waiting, None);
        waiter.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: None,
            on: vec![TaskId::from("t-blocker")],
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
        ws.seed_test_task(waiter);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "the held row still claims the orchestrator");
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("1 row you hold in progress"), "{text}");
        assert!(
            !text.contains("waiting on yours"),
            "a parked waiter is not named as blocked on the orchestrator: {text}",
        );
    }

    /// **A wait on the user is a claim.** A decision left for the user and a
    /// look owed are both named, with the ask's named default, so the
    /// orchestrator re-surfaces each or says why it stays.
    #[test]
    fn a_wait_on_the_user_drives_the_orchestrator() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut decision = task("t-1", TaskStatus::Waiting, Some(orchestrator()));
        decision.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: Some("which shape".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: Some(deadline(5_000, DefaultIfIgnored::Escalate)),
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(decision);
        let mut look = task("t-2", TaskStatus::Waiting, Some(orchestrator()));
        look.verify = Some(forge_primitives::tasks::Verify::User);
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
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("2 rows waiting on the user"), "{text}");
        assert!(text.contains("\"subject t-1\" (ask, default: escalate)"), "{text}");
        assert!(text.contains("\"subject t-2\" (look)"), "{text}");
    }

    /// **An unparked, unsnoozed look past its due is still named in
    /// `waiting_on_user` as a look.** Its own due never moves it out of
    /// that bucket.
    #[test]
    fn an_unparked_look_past_its_due_is_named_in_the_waiting_set() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let mut row = task("t-1", TaskStatus::Waiting, Some(orchestrator()));
        row.verify = Some(forge_primitives::tasks::Verify::User);
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: true,
            parked: false,
            replan: false,
            question: None,
            due: Some(deadline(500, DefaultIfIgnored::Escalate)),
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        ws.seed_test_task(row);

        let claims = ws.claims_on(&orchestrator(), epoch(1_000), &HashSet::new());
        assert_eq!(claims.waiting_on_user.len(), 1, "{:?}", claims.waiting_on_user);
        assert!(claims.waiting_on_user[0].look, "{:?}", claims.waiting_on_user);
    }

    /// **A snoozed user wait is quiet.** The person's deferral is not a claim
    /// on the orchestrator: the drive leaves it until the snooze passes.
    #[test]
    fn a_snoozed_user_wait_is_not_named() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(ask(
            "t-1",
            forge_primitives::tasks::AskKind::Decision,
            None,
            None,
            Some(forge_primitives::tasks::Snooze {
                until: forge_primitives::tasks::SnoozeUntil::At(epoch(2_000)),
                since: epoch(0),
            }),
        ));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "a deferral is quiet");
        assert!(
            !deliver.seen.lock().iter().any(|(_, text)| text.contains("waiting on the user")),
            "{:?}",
            deliver.seen.lock(),
        );
    }

    /// **A snoozed look is named once the snooze lapses.** The snooze keeps
    /// the look quiet while it holds, and the waiting set names it as a look
    /// after it passes.
    #[test]
    fn a_snoozed_look_is_named_once_the_snooze_lapses() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Waiting, Some(orchestrator()));
        row.verify = Some(forge_primitives::tasks::Verify::User);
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
            snoozed: Some(Snooze { until: SnoozeUntil::At(epoch(2_000)), since: epoch(0) }),
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "{:?}", deliver.seen.lock());
        assert!(deliver.seen.lock().is_empty(), "{:?}", deliver.seen.lock());

        assert_eq!(pass(&ws, &deliver, 2_001), 1, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        assert_eq!(seen.len(), 1, "one nudge: {seen:?}");
        assert_eq!(seen[0].0, orchestrator(), "the nudge reaches the orchestrator");
        let text = &seen[0].1;
        assert!(text.contains("waiting on the user"), "{text}");
        assert!(text.contains("\"subject t-1\""), "{text}");
        assert!(text.contains("(look)"), "{text}");
    }

    /// **A thread-owned user wait names its holder**, so the orchestrator
    /// knows whom to reach; a thread with no live seat is not nudged itself.
    #[test]
    fn a_thread_owned_user_wait_fact_names_its_holder() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut row = task(
            "t-1",
            TaskStatus::Waiting,
            Some(SessionSlot::thread("TestOrg", PROJECT, "w-gone")),
        );
        row.waiting_on = Some(Waiting {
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
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("\"subject t-1\" (ask, held by w-gone)"), "{text}");
    }

    /// A row waiting on the user, held by the orchestrator: `parked` is the orchestrator's
    /// own deferral of the ask.
    fn waiting_on_user(ws: &Workspace, id: &str, parked: bool, parent: Option<&str>) {
        let mut row = task(id, TaskStatus::Waiting, Some(orchestrator()));
        row.parent = parent.map(TaskId::from);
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
        ws.seed_test_task(row);
    }

    /// A row waiting on another row, `on`.
    fn waiting_on_row(
        ws: &Workspace,
        id: &str,
        owner: Option<SessionSlot>,
        on: &str,
        parent: Option<&str>,
    ) {
        let mut row = task(id, TaskStatus::Waiting, owner);
        row.parent = parent.map(TaskId::from);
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
        ws.seed_test_task(row);
    }

    /// **A dependency wait onto a wait on the user drives for the user row.**
    /// The chain ends on the user, so the dependency row is not named as
    /// waiting on another row; the user wait is named on its own account.
    #[test]
    fn a_dependency_wait_on_a_user_wait_drives_for_the_user_row() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        waiting_on_user(&ws, "t-user", false, None);
        waiting_on_row(&ws, "t-dep", None, "t-user", None);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("1 row waiting on the user (\"subject t-user\""), "{text}");
        assert!(
            !text.contains("waiting on another row"),
            "the chain ends on the user, so the dependency row is not named: {text}",
        );
    }

    /// The same when the orchestrator has parked the user wait by design: a
    /// deferral is still the user's to answer, never the orchestrator's.
    #[test]
    fn a_dependency_wait_on_a_parked_user_wait_never_drives_the_orchestrator() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        waiting_on_user(&ws, "t-user", true, None);
        waiting_on_row(&ws, "t-dep", None, "t-user", None);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "{:?}", deliver.seen.lock());
        assert!(deliver.seen.lock().is_empty(), "a parked ask is still the user's");
    }

    /// **The chain is walked to its end.** A row waiting on a row that
    /// waits on the user: the user row is named on its own account, and no
    /// link in the chain is named as waiting on another row.
    #[test]
    fn a_two_deep_dependency_chain_onto_a_user_wait_drives_for_the_user_row() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        waiting_on_user(&ws, "t-user", false, None);
        waiting_on_row(&ws, "t-mid", Some(orchestrator()), "t-user", None);
        waiting_on_row(&ws, "t-dep", None, "t-mid", None);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("\"subject t-user\""), "{text}");
        assert!(!text.contains("waiting on another row"), "{text}");
    }

    /// A row waiting on another thread's row and a row waiting on a resource
    /// are named by kind, each with the thread holding it, so the orchestrator
    /// makes each move and knows whom to reach.
    #[test]
    fn a_stopped_orchestrator_names_dependency_and_resource_waits() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _wrx = ws.install_testing_stub(&thread);
        let blocker = task("t-blocker", TaskStatus::InProgress, Some(thread.clone()));
        ws.seed_test_task(blocker);
        waiting_on_row(&ws, "t-dep", Some(thread.clone()), "t-blocker", None);
        let mut resource = task("t-res", TaskStatus::Waiting, Some(thread));
        resource.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Resource),
            detail: Some("the CI box".to_owned()),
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
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let text = &deliver.seen.lock()[0].1;
        assert!(
            text.contains(
                "1 row waiting on another row (\"subject t-dep\" on \"subject t-blocker\" \
                 (held by w-1))"
            ),
            "{text}",
        );
        assert!(
            text.contains("1 row waiting on a resource (\"subject t-res\" (held by w-1))"),
            "{text}",
        );
    }

    /// **Each fact names [`DRIVE_NAMES`] subjects and counts the rest**, so
    /// a long queue stays one screen: four of each fact kind, three named.
    #[test]
    fn four_waits_are_named_three_and_counted() {
        type Case = (&'static str, fn(&Workspace), u64, &'static str, &'static str);
        let cases: [Case; 4] = [
            (
                "user",
                |ws: &Workspace| {
                    for index in 1..=4 {
                        waiting_on_user(ws, &format!("t-{index}"), false, None);
                    }
                },
                1_000,
                "4 rows waiting on the user",
                "t",
            ),
            (
                "dependency",
                |ws: &Workspace| {
                    for index in 1..=4 {
                        ws.seed_test_task(task(&format!("b-{index}"), TaskStatus::Completed, None));
                        waiting_on_row(
                            ws,
                            &format!("d-{index}"),
                            None,
                            &format!("b-{index}"),
                            None,
                        );
                    }
                },
                1_000,
                "4 rows waiting on another row",
                "d",
            ),
            (
                "resource",
                |ws: &Workspace| {
                    for index in 1..=4 {
                        let mut row = task(&format!("r-{index}"), TaskStatus::Waiting, None);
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
                            since: None,
                            raised_at: None,
                        });
                        ws.seed_test_task(row);
                    }
                },
                1_000,
                "4 rows waiting on a resource",
                "r",
            ),
            (
                "unmoved",
                |ws: &Workspace| {
                    for index in 1..=4 {
                        let mut held = task(
                            &format!("t-{index}"),
                            TaskStatus::Pending,
                            Some(SessionSlot::thread("TestOrg", PROJECT, "w-gone")),
                        );
                        held.updated_at = epoch(1_000);
                        ws.seed_test_task(held);
                    }
                },
                1_000 + crate::board::STALLED_THREAD_SECS + 60,
                "4 rows in flight and not moving",
                "t",
            ),
        ];

        for (name, seed, now, marker, prefix) in cases {
            let dir = tempdir().expect("tempdir");
            let ws = fixture(dir.path());
            let _rx = live_orchestrator(&ws);
            seed(&ws);
            let deliver = Recording::default();

            assert_eq!(pass(&ws, &deliver, now), 1, "{name}: {:?}", deliver.seen.lock());
            let text = &deliver.seen.lock()[0].1;
            assert!(text.contains(marker), "{name}: {text}");
            for index in 1..=3 {
                assert!(
                    text.contains(&format!("\"subject {prefix}-{index}\"")),
                    "{name}: named: {text}",
                );
            }
            assert!(text.contains("and 1 more"), "{name}: {text}");
            assert!(
                !text.contains(&format!("\"subject {prefix}-4\"")),
                "{name}: the fourth is counted, not named: {text}",
            );
        }
    }

    /// **A live thread holding an orchestrator wait is nudged directly**, so
    /// it reaches out with its own tools rather than sitting idle.
    #[test]
    fn a_live_thread_holding_an_orchestrator_wait_is_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = task("t-1", TaskStatus::Waiting, Some(thread.clone()));
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Orchestrator),
            detail: None,
            question: Some("ship it?".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        assert_eq!(seen[0].0, thread, "the nudge reaches the thread holding the row");
        assert!(
            seen[0].1.contains("\"subject t-1\" waits on your orchestrator's answer"),
            "{}",
            seen[0].1,
        );
        assert!(seen[0].1.contains("`agents__send_message`"), "{}", seen[0].1);
        assert!(
            seen[0].1.contains("Run forge-board-sweep to work the board."),
            "the prompt names the board-sweep skill: {}",
            seen[0].1,
        );
    }

    /// A live thread holding a user ask past its waiting period is nudged to
    /// put the question to the user directly, record the answer on its own
    /// row, and message its orchestrator the outcome.
    #[test]
    fn a_live_thread_holding_a_user_ask_past_its_period_is_nudged_to_ask_directly() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = task("t-1", TaskStatus::Waiting, Some(thread));
        let mut due = deadline(500, DefaultIfIgnored::Escalate);
        due.ran_at = Some(epoch(0));
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: Some(due),
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        assert_eq!(
            seen[0].0,
            SessionSlot::thread("TestOrg", PROJECT, "w-1"),
            "the nudge reaches the thread holding the row",
        );
        let text = &seen[0].1;
        assert!(text.contains("is past its waiting period"), "{text}");
        assert!(
            text.contains("Put the question to the user directly with `AskUserQuestion`"),
            "{text}",
        );
        assert!(
            text.contains("record the answer on the row yourself with `tasks__answer`"),
            "{text}",
        );
        assert!(text.contains("message your orchestrator the outcome"), "{text}");
        assert!(
            text.contains("Run forge-board-sweep to work the board."),
            "the prompt names the board-sweep skill: {text}",
        );
    }

    /// **A user ask inside its waiting period gets no direct-ask reach-out.**
    /// The board re-surfaces it with `tasks__raise` until the period passes.
    #[test]
    fn an_unparked_user_ask_before_its_period_is_not_nudged_directly() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = task("t-1", TaskStatus::Waiting, Some(thread));
        let mut due = deadline(3_000, DefaultIfIgnored::Escalate);
        due.ran_at = Some(epoch(0));
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: Some(due),
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "{:?}", deliver.seen.lock());
        assert!(deliver.seen.lock().is_empty(), "{:?}", deliver.seen.lock());
    }

    /// **A live thread holding a parked user wait is not nudged.** The
    /// orchestrator parked the ask by design and its waiting period has not
    /// passed, so the holder's turn would be wasted.
    #[test]
    fn a_live_thread_holding_a_parked_user_wait_is_not_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = task("t-1", TaskStatus::Waiting, Some(thread));
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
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
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "a parked wait is not driven");
        assert!(deliver.seen.lock().is_empty(), "{:?}", deliver.seen.lock());
    }

    /// **A live thread holding a parked user ask past its waiting period is
    /// nudged to ask directly.** The park no longer exempts the ask once its
    /// `due` has passed.
    #[test]
    fn a_live_thread_holding_a_parked_user_ask_past_its_period_is_nudged_to_ask_directly() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = task("t-1", TaskStatus::Waiting, Some(thread));
        let mut due = deadline(500, DefaultIfIgnored::Escalate);
        due.ran_at = Some(epoch(0));
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: false,
            parked: true,
            replan: false,
            question: None,
            due: Some(due),
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        assert_eq!(
            seen[0].0,
            SessionSlot::thread("TestOrg", PROJECT, "w-1"),
            "the nudge reaches the thread holding the row",
        );
        let text = &seen[0].1;
        assert!(text.contains("is past its waiting period"), "{text}");
        assert!(
            text.contains("Put the question to the user directly with `AskUserQuestion`"),
            "{text}",
        );
        assert!(
            text.contains("record the answer on the row yourself with `tasks__answer`"),
            "{text}",
        );
        assert!(text.contains("message your orchestrator the outcome"), "{text}");
    }

    /// **A snoozed user wait is named again once the snooze lapses.** The
    /// quiet is the person's deferral, not the wait's end: past it the
    /// orchestrator hears the wait like any other.
    #[test]
    fn a_snoozed_user_wait_is_named_again_once_the_snooze_lapses() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(ask(
            "t-1",
            forge_primitives::tasks::AskKind::Decision,
            None,
            None,
            Some(Snooze { until: SnoozeUntil::At(epoch(2_000)), since: epoch(0) }),
        ));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "the snooze keeps the wait quiet");
        assert_eq!(pass(&ws, &deliver, 2_001), 1, "past the snooze the wait is named");
    }

    /// **A snoozed user ask inside its waiting period is not nudged.** The
    /// snooze quiets the reach-out while it holds, and once it lapses the ask
    /// still waits out its period before the holder is told to ask directly.
    #[test]
    fn a_snoozed_user_ask_inside_its_period_is_not_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = task("t-1", TaskStatus::Waiting, Some(thread));
        let mut due = deadline(3_000, DefaultIfIgnored::Escalate);
        due.ran_at = Some(epoch(0));
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: Some(due),
            acknowledged_at: None,
            snoozed: Some(Snooze { until: SnoozeUntil::At(epoch(2_000)), since: epoch(0) }),
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "a snoozed wait is quiet");
        assert_eq!(pass(&ws, &deliver, 2_001), 0, "the snooze lapsed, the period has not");
        assert_eq!(pass(&ws, &deliver, 3_001), 1, "past the period, the holder asks directly");
        let seen = deliver.seen.lock();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(seen[0].1.contains("is past its waiting period"), "{}", seen[0].1);
    }

    /// **A snoozed user ask past its waiting period is nudged to ask
    /// directly.** The snooze quiets attention but its `due` keeps running,
    /// so once the period passes the holder is told to ask even while
    /// snoozed.
    #[test]
    fn a_snoozed_user_ask_past_its_period_is_nudged_to_ask_directly() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = task("t-1", TaskStatus::Waiting, Some(thread));
        let mut due = deadline(500, DefaultIfIgnored::Escalate);
        due.ran_at = Some(epoch(0));
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: Some(due),
            acknowledged_at: None,
            snoozed: Some(Snooze { until: SnoozeUntil::At(epoch(2_000)), since: epoch(0) }),
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        assert_eq!(
            seen[0].0,
            SessionSlot::thread("TestOrg", PROJECT, "w-1"),
            "the nudge reaches the thread holding the row",
        );
        let text = &seen[0].1;
        assert!(text.contains("is past its waiting period"), "{text}");
        assert!(
            text.contains("Put the question to the user directly with `AskUserQuestion`"),
            "{text}",
        );
        assert!(
            text.contains("record the answer on the row yourself with `tasks__answer`"),
            "{text}",
        );
        assert!(text.contains("message your orchestrator the outcome"), "{text}");
    }

    /// **A snoozed orchestrator-held ask past its due is named in the waiting
    /// set.** The snooze quiets attention, not the waiting-period fact: past
    /// its due the ask is named with its default.
    #[test]
    fn a_snoozed_orchestrator_ask_past_its_due_is_named_in_the_waiting_set() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut row = ask(
            "t-1",
            forge_primitives::tasks::AskKind::Decision,
            Some(deadline(500, DefaultIfIgnored::Escalate)),
            None,
            Some(Snooze { until: SnoozeUntil::At(epoch(2_000)), since: epoch(0) }),
        );
        row.waiting_on.as_mut().expect("a wait").due.as_mut().expect("a due").ran_at =
            Some(epoch(0));
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let text = &deliver.seen.lock()[0].1;
        assert!(
            text.contains("\"subject t-1\" (ask, default: escalate)"),
            "the waiting set names the snoozed ask past its due: {text}",
        );
    }

    /// **A parked ask at exactly its due is driven.** The boundary counts as
    /// past the waiting period: the default runs and the waiting set names
    /// the ask; a second earlier the park still exempts it.
    #[test]
    fn a_parked_ask_at_exactly_its_due_is_driven() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut row = ask(
            "t-1",
            forge_primitives::tasks::AskKind::Decision,
            Some(deadline(500, DefaultIfIgnored::Escalate)),
            None,
            None,
        );
        row.waiting_on.as_mut().expect("a wait").parked = true;
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 499), 0, "before its due the park is exempt");
        assert_eq!(
            pass(&ws, &deliver, 500),
            2,
            "at exactly its due the parked ask runs its default and is named: {:?}",
            deliver.seen.lock(),
        );
        let seen = deliver.seen.lock();
        assert!(
            seen.iter().any(|(slot, text)| *slot == orchestrator()
                && text.contains("default is escalate")),
            "{seen:?}",
        );
        assert!(
            seen.iter().any(|(slot, text)| *slot == orchestrator()
                && text.contains("waiting on the user")
                && text.contains("\"subject t-1\" (ask, default: escalate)")),
            "{seen:?}",
        );
    }

    /// **A live thread holding a forgotten-acknowledgement ask is nudged
    /// directly.** With no due passed, the forgotten acknowledgement alone
    /// sends the holding thread the direct-ask instruction.
    #[test]
    fn a_live_thread_holding_a_forgotten_acknowledgement_is_nudged_directly() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let row = user_ask_wait("t-1", thread.clone(), None, Some(epoch(0)), None);
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 4 * 3_600 + 1), 2, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        assert!(
            seen.iter().any(|(slot, text)| *slot == thread
                && text.contains("the drive names an acknowledgement as forgotten")
                && text.contains("Put the question to the user directly with `AskUserQuestion`")),
            "the holding thread is nudged directly: {seen:?}",
        );
        drop(seen);
        // A newer acknowledgement is a fresh forgotten-acknowledgement claim
        // once it is forgotten too.
        ws.with_tasks_mut(|tasks| {
            if let Some(existing) = tasks.iter_mut().find(|task| task.id.as_str() == "t-1")
                && let Some(wait) = existing.waiting_on.as_mut()
            {
                wait.acknowledged_at = Some(epoch(5_000));
            }
        });
        let later = 5_000 + 4 * 3_600 + 1;
        assert_eq!(pass(&ws, &deliver, later), 2, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        assert_eq!(
            seen.iter().filter(|(slot, _)| *slot == thread).count(),
            2,
            "the later forgotten acknowledgement nudges the thread again: {seen:?}",
        );
    }

    /// **A forgotten acknowledgement is quiet while the snooze holds and
    /// nudges its thread once the snooze lapses.** The ask carries no due;
    /// the snooze alone keeps it quiet, and its lapse lets the drive name
    /// the acknowledgement and the thread ask directly.
    #[test]
    fn a_snoozed_forgotten_acknowledgement_is_quiet_until_the_snooze_lapses() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let row = user_ask_wait(
            "t-1",
            thread.clone(),
            None,
            Some(epoch(0)),
            Some(Snooze { until: SnoozeUntil::At(epoch(20_000)), since: epoch(0) }),
        );
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(
            pass(&ws, &deliver, 4 * 3_600 + 1),
            0,
            "the snooze keeps the forgotten ack quiet: {:?}",
            deliver.seen.lock(),
        );
        assert_eq!(
            pass(&ws, &deliver, 20_001),
            2,
            "after the lapse the drive names the ack and nudges the thread: {:?}",
            deliver.seen.lock(),
        );
        let seen = deliver.seen.lock();
        assert_eq!(
            seen.iter().filter(|(slot, _)| *slot == thread).count(),
            1,
            "the holding thread is nudged once: {seen:?}",
        );
    }

    /// **An acknowledgement at exactly the forgotten boundary is named once.**
    /// One second short stays quiet; at `FORGOTTEN_ACK_SECS` the drive names
    /// the forgotten acknowledgement and delivers the direct-ask text.
    #[test]
    fn an_acknowledgement_at_exactly_the_forgotten_boundary_is_named() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        ws.seed_test_task(ask(
            "t-1",
            forge_primitives::tasks::AskKind::Decision,
            None,
            Some(epoch(0)),
            None,
        ));
        let deliver = Recording::default();

        assert_eq!(
            pass(&ws, &deliver, FORGOTTEN_ACK_SECS - 1),
            0,
            "one second short of the boundary is quiet",
        );
        assert_eq!(
            pass(&ws, &deliver, FORGOTTEN_ACK_SECS),
            1,
            "at the boundary the acknowledgement is named forgotten",
        );
        assert!(
            deliver.seen.lock()[0].1.contains("the drive names the acknowledgement as forgotten"),
            "{}",
            deliver.seen.lock()[0].1,
        );
    }

    /// **A live thread holding a hand-over wait is not nudged.** Custody of
    /// the cut is the orchestrator's, so the holder has nothing to reach out
    /// about; the orchestrator is mid-turn, so this pass's only possible
    /// delivery is the thread reach-out the guard withholds.
    #[test]
    fn a_live_thread_holding_a_hand_over_wait_is_not_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = task("t-1", TaskStatus::Waiting, Some(thread));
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
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "custody is not a question");
        assert!(deliver.seen.lock().is_empty(), "{:?}", deliver.seen.lock());
    }

    /// **A live thread holding a look is nudged to show the proof and put the
    /// look to the user directly**, not the ask: the row waits on the person's
    /// own review.
    #[test]
    fn a_live_thread_holding_a_look_is_nudged_to_re_surface_the_look() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = task("t-1", TaskStatus::Waiting, Some(thread));
        row.verify = Some(forge_primitives::tasks::Verify::User);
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
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        assert_eq!(
            seen[0].0,
            SessionSlot::thread("TestOrg", PROJECT, "w-1"),
            "the nudge reaches the thread holding the row",
        );
        let text = &seen[0].1;
        assert!(text.contains("waits on the user's look"), "{text}");
        assert!(
            text.contains(
                "Show the proof in the chat as screenshots or measured evidence - never a \
                 `documents__hand_off` reviewable card or a `browser_hand_off` - and put the \
                 look to the user directly with `AskUserQuestion` (approve or send back), then \
                 message the outcome to your orchestrator with `agents__send_message`"
            ),
            "{text}",
        );
        assert!(
            text.contains("Run forge-board-sweep to work the board."),
            "the prompt names the board-sweep skill: {text}",
        );
    }

    /// **A live thread holding a stale park is nudged to clear it.** A
    /// verification wait under no `verify: user` gate is a stale park, not a
    /// look, so the holder is told to have its orchestrator clear it.
    #[test]
    fn a_live_thread_holding_a_stale_park_is_nudged_to_clear_it() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = task("t-1", TaskStatus::Waiting, Some(thread));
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
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        assert_eq!(
            seen[0].0,
            SessionSlot::thread("TestOrg", PROJECT, "w-1"),
            "the nudge reaches the thread holding the row",
        );
        let text = &seen[0].1;
        assert!(text.contains("waits on a stale park"), "{text}");
        assert!(text.contains("so it clears the stale park"), "{text}");
        assert!(
            text.contains("Run forge-board-sweep to work the board."),
            "the prompt names the board-sweep skill: {text}",
        );
    }

    /// **A verification wait under no gate is a stale park, not a look.**
    /// The orchestrator's fact names it, so the stale park is cleared rather
    /// than mistaken for a look the row owes.
    #[test]
    fn a_stale_park_is_named_and_not_called_a_look() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut row = task("t-1", TaskStatus::Waiting, Some(orchestrator()));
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
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("\"subject t-1\" (stale park)"), "{text}");
        assert!(!text.contains("(look)"), "a stale park is never called a look: {text}");
    }

    /// A thread's multi-row reach-out is one screen: it names up to
    /// [`DRIVE_NAMES`] subjects and counts the rest, like the
    /// orchestrator's own facts.
    #[test]
    fn a_multi_row_thread_message_is_one_screen() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        for index in 1..=4 {
            ws.seed_test_task(answer_wait(&format!("t-{index}"), thread.clone()));
        }
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "one message, not one per row");
        let seen = deliver.seen.lock();
        assert_eq!(seen.len(), 1, "one message for the thread");
        assert_eq!(seen[0].0, thread, "the nudge reaches the thread holding the rows");
        let text = &seen[0].1;
        assert!(text.contains("4 rows of yours are waiting"), "{text}");
        assert!(text.contains("\"subject t-1\", \"subject t-2\", \"subject t-3\""), "{text}");
        assert!(text.contains("and 1 more"), "{text}");
        assert!(!text.contains("\"subject t-4\""), "the fourth is counted, not named: {text}");
        assert!(
            text.contains(
                "For a user ask past its waiting period with a default that initiates the \
                 direct ask or whose acknowledgement the drive names as forgotten, put the \
                 question to the user directly with `AskUserQuestion` now, record the answer \
                 on the row yourself with `tasks__answer`, and message your orchestrator the \
                 outcome with `agents__send_message`"
            ),
            "the multi-row message carries the direct-ask instruction: {text}",
        );
        assert!(
            text.contains(
                "for a look, show the proof in the chat as screenshots or measured evidence - \
                 never a `documents__hand_off` reviewable card or a `browser_hand_off` - and \
                 put it to the user directly with `AskUserQuestion` (approve or send back), \
                 then message the outcome to your orchestrator with `agents__send_message`"
            ),
            "the multi-row message carries the look procedure: {text}",
        );
        assert!(
            text.contains("Run forge-board-sweep to work the board."),
            "the prompt names the board-sweep skill: {text}",
        );
    }

    /// A burst of waiting threads is served [`DRIVE_THREAD_NUDGES_PER_PASS`]
    /// at a time: the rest go on the next tick rather than starving behind
    /// the same first few.
    #[test]
    fn a_thread_nudge_burst_is_bounded_per_pass() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        let deliver = Recording::default();
        let mut receivers = Vec::new();
        for index in 1..=4 {
            let label = format!("w-{index}");
            live_thread(&ws, &label);
            let thread = SessionSlot::thread("TestOrg", PROJECT, &label);
            receivers.push(ws.install_testing_stub(&thread));
            ws.seed_test_task(answer_wait(&format!("t-{index}"), thread));
        }

        assert_eq!(pass(&ws, &deliver, 1_000), DRIVE_THREAD_NUDGES_PER_PASS);
        assert_eq!(pass(&ws, &deliver, 1_060), 1, "the fourth goes on the next tick");
        assert_eq!(pass(&ws, &deliver, 1_120), 0, "and the burst is spent");
    }

    /// A thread mid-turn is working, not sitting idle.
    #[test]
    fn a_thread_mid_turn_is_not_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = task("t-1", TaskStatus::Waiting, Some(thread.clone()));
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Orchestrator),
            detail: None,
            question: Some("ship it?".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(row);
        ws.domain_session_for(&thread).expect("domain").lock().commit_turn();
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "a running thread is not idle");
    }

    /// A thread whose only work is background work is working too: the one
    /// live predicate counts it, so the nudge stays its hand.
    #[test]
    fn a_thread_with_background_work_is_not_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = task("t-1", TaskStatus::Waiting, Some(thread.clone()));
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Orchestrator),
            detail: None,
            question: Some("ship it?".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(row);
        ws.domain_session_for(&thread).expect("domain").lock().background_work = true;
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "a background-working thread is not idle");
    }

    /// One outstanding reach-out per claim: a held wait is not re-sent.
    #[test]
    fn a_live_thread_is_nudged_once_per_claim() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = task("t-1", TaskStatus::Waiting, Some(thread));
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Orchestrator),
            detail: None,
            question: Some("ship it?".to_owned()),
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        assert_eq!(
            pass(&ws, &deliver, 1_060),
            0,
            "the same claim is already on the thread's record"
        );
        assert_eq!(
            pass(&ws, &deliver, 1_060 + DRIVE_MIN_GAP_SECS),
            0,
            "and the gap does not re-open it",
        );
        assert_eq!(deliver.seen.lock().len(), 1);
    }

    /// **A thread's cleared claim drops its clock**: a new wait speaks at
    /// once rather than waiting out the last one's gap.
    #[test]
    fn a_threads_cleared_clock_starts_a_fresh_claim() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.seed_test_task(answer_wait("t-1", thread.clone()));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);

        // The thread finished the row: nothing waits on it any more.
        ws.with_tasks_mut(|tasks| tasks.retain(|task| task.id.as_str() != "t-1"));
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "nothing claims the thread; the clock clears");

        ws.seed_test_task(answer_wait("t-2", thread));
        assert_eq!(pass(&ws, &deliver, 1_120), 1, "a fresh claim speaks at once");
    }

    /// A changed thread claim waits out the gap, exactly as the
    /// orchestrator's own does.
    #[test]
    fn a_threads_changed_claim_waits_out_the_gap() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.seed_test_task(answer_wait("t-1", thread.clone()));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);

        // The row is restated under a new subject: a changed claim.
        let mut changed = answer_wait("t-1", thread);
        changed.subject = "subject t-1b".to_owned();
        ws.with_tasks_mut(|tasks| {
            if let Some(existing) = tasks.iter_mut().find(|task| task.id.as_str() == "t-1") {
                *existing = changed;
            }
        });
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "inside the gap");
        assert_eq!(
            pass(&ws, &deliver, 1_000 + DRIVE_MIN_GAP_SECS),
            1,
            "the changed claim speaks once the gap is spent",
        );
    }

    /// **A thread's changed wait kind is a new claim.** The same subject
    /// waiting on a different kind is a change, and it still waits out the
    /// gap like any other.
    #[test]
    fn a_threads_changed_kind_is_a_new_claim() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut asked = task("t-1", TaskStatus::Waiting, Some(thread.clone()));
        let mut due = deadline(500, DefaultIfIgnored::Escalate);
        due.ran_at = Some(epoch(0));
        asked.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            due: Some(due),
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        ws.seed_test_task(asked);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);

        // The same subject, now an orchestrator answer wait: a changed kind.
        let changed = answer_wait("t-1", thread);
        ws.with_tasks_mut(|tasks| {
            if let Some(existing) = tasks.iter_mut().find(|task| task.id.as_str() == "t-1") {
                *existing = changed;
            }
        });
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "inside the gap");
        assert_eq!(
            pass(&ws, &deliver, 1_000 + DRIVE_MIN_GAP_SECS),
            1,
            "the changed kind speaks once the gap is spent",
        );
    }

    /// **A message-orchestrator reach-out waits for a pooled orchestrator
    /// session.** These holder instructions are to message their orchestrator;
    /// with none to receive the outcome or message the turn is wasted, so the
    /// clocks wait for the orchestrator's next start. A user ask past its period
    /// is nudged without one.
    #[test]
    fn a_thread_wait_is_not_nudged_without_a_pooled_orchestrator() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.seed_test_task(answer_wait("t-1", thread));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "no orchestrator session receives it");
        assert!(deliver.seen.lock().is_empty(), "the holder is not sent a wasted turn");

        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        assert_eq!(pass(&ws, &deliver, 1_060), 1, "the pooled orchestrator lets the holder speak");
    }

    /// **A thread holding a user ask past its period is nudged without a
    /// pooled orchestrator.** The direct ask and its own recording need no
    /// orchestrator session; a look still waits for one to receive the
    /// holder's message.
    #[test]
    fn a_live_thread_holding_a_user_ask_past_its_period_is_nudged_without_a_pooled_orchestrator() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        live_thread(&ws, "w-1");
        live_thread(&ws, "w-2");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let look_holder = SessionSlot::thread("TestOrg", PROJECT, "w-2");
        let _lrx = ws.install_testing_stub(&look_holder);
        let mut due = deadline(500, DefaultIfIgnored::Escalate);
        due.ran_at = Some(epoch(0));
        ws.seed_test_task(user_ask_wait("t-1", thread.clone(), Some(due), None, None));
        let mut look = task("t-2", TaskStatus::Waiting, Some(look_holder.clone()));
        look.verify = Some(forge_primitives::tasks::Verify::User);
        let mut look_due = deadline(500, DefaultIfIgnored::Escalate);
        look_due.ran_at = Some(epoch(0));
        look.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: true,
            parked: false,
            replan: false,
            question: None,
            due: Some(look_due),
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: Some(epoch(0)),
            raised_at: None,
        });
        ws.seed_test_task(look);
        let deliver = Recording::default();

        assert_eq!(
            pass(&ws, &deliver, 1_000),
            1,
            "the direct-ask nudge needs no orchestrator session: {:?}",
            deliver.seen.lock(),
        );
        let seen = deliver.seen.lock();
        assert_eq!(seen[0].0, thread, "the holder of the ask is nudged");
        assert!(
            seen[0].1.contains("Put the question to the user directly with `AskUserQuestion`"),
            "{}",
            seen[0].1,
        );
        assert!(
            seen.iter().all(|(slot, _)| *slot != look_holder),
            "the look still waits for a pooled orchestrator: {seen:?}",
        );
        drop(seen);
        assert_eq!(
            pass(&ws, &deliver, 1_060),
            0,
            "the same claim is already on the holder's record: {:?}",
            deliver.seen.lock(),
        );
        assert_eq!(
            pass(&ws, &deliver, 1_000 + DRIVE_MIN_GAP_SECS),
            0,
            "the holder's clock survives the unpooled prune: {:?}",
            deliver.seen.lock(),
        );
    }

    /// **A thread's clock is dropped with the orchestrator session.** With no
    /// pooled orchestrator the reach-out is not sent, and the clock that
    /// recorded the last one goes too; the orchestrator's next start begins a
    /// fresh claim.
    #[test]
    fn a_thread_clock_clears_when_the_orchestrator_session_is_gone() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.seed_test_task(answer_wait("t-1", thread));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        let pooled = ws.pool.lock().remove(&orchestrator()).expect("the pooled orchestrator");
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "no orchestrator session receives it");
        ws.pool.lock().insert(orchestrator(), pooled);
        assert_eq!(pass(&ws, &deliver, 1_120), 1, "the clock was dropped, so the claim is fresh");
    }

    /// **A settled, unrun held prompt clears the seat's board clock.** The
    /// hold will not run in any successor, so the drive must not treat the
    /// seat as carrying the claim: its next pass speaks again.
    #[test]
    fn a_settled_unrun_held_prompt_clears_the_board_clock() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.seed_test_task(answer_wait("t-1", thread.clone()));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "the holder is nudged");
        let uuid = ws
            .drive_clocks
            .lock()
            .get(&thread)
            .and_then(|clock| clock.last_uuid.clone())
            .expect("the clock records its prompt id");
        ws.settle_held_prompt(&thread, &uuid, None);
        assert_eq!(pass(&ws, &deliver, 1_060), 1, "the clock is gone, so the claim is fresh");
    }

    /// **A settle of another prompt leaves the board clock.** The uuid names
    /// the held prompt being ended; one the clock never carried changes
    /// nothing, so the outstanding nudge stays quiet.
    #[test]
    fn an_unrelated_settle_keeps_the_board_clock() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.seed_test_task(answer_wait("t-1", thread.clone()));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "the holder is nudged");
        ws.settle_held_prompt(&thread, "not-the-drive", None);
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "the clock still holds its prompt");
    }

    /// **A new occupant is nudged for the same claim.** A `/new` or a resume
    /// lands a new session id; the new occupant has not seen the claim the
    /// old one was sent, so the same claim speaks again.
    #[test]
    fn a_new_occupant_is_nudged_for_the_same_claim() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.domain_session_for(&thread).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-1".to_owned()));
        ws.seed_test_task(answer_wait("t-1", thread.clone()));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        ws.domain_session_for(&thread).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-2".to_owned()));
        assert_eq!(pass(&ws, &deliver, 1_060), 1, "the same claim speaks to the new occupant");
    }

    /// **The first Connected is not a new occupant.** It stamps the id of the
    /// occupant that ran the nudge already, so the clock adopts it rather
    /// than re-arming the claim.
    #[test]
    fn a_first_connected_occupant_is_not_nudged_for_the_same_claim() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.seed_test_task(answer_wait("t-1", thread.clone()));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        ws.domain_session_for(&thread).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-1".to_owned()));
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "the occupant that ran it is adopted");
        assert_eq!(pass(&ws, &deliver, 1_120), 0);
    }

    /// **A held delivery is not re-sent to the successor.** `Delivery::Held`
    /// means the successor already carries the words, so the session id that
    /// lands after the hold must not re-arm the claim.
    #[test]
    fn a_held_delivery_is_not_resent_to_the_successor() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.domain_session_for(&thread).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-1".to_owned()));
        ws.seed_test_task(answer_wait("t-1", thread.clone()));
        let deliver = HeldDouble::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "the held nudge is accepted");
        ws.domain_session_for(&thread).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-2".to_owned()));
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "the successor carries it already");
        assert_eq!(pass(&ws, &deliver, 1_120), 0);
        assert_eq!(deliver.seen.lock().len(), 1, "and nothing was sent again");
    }

    /// A delivery that connects the seat's successor mid-delivery and holds
    /// the words for it.
    struct HeldAfterConnect {
        ws: Arc<Workspace>,
        thread: SessionSlot,
        seen: Mutex<Vec<(SessionSlot, String)>>,
    }

    impl Deliver for HeldAfterConnect {
        fn to_seat(&self, slot: &SessionSlot, text: &str) -> Delivery {
            if slot == &self.thread {
                self.ws.domain_session_for(&self.thread).expect("domain").lock().session_id =
                    Some(forge_primitives::SessionId::new("occupant-2".to_owned()));
            }
            self.seen.lock().push((slot.clone(), text.to_owned()));
            Delivery::Held
        }
    }

    /// **A hold drained by a mid-delivery connect is not flagged.** The
    /// successor connected inside the delivery and took the held words, so
    /// its id is not a carrier to adopt later: the next occupant's own change
    /// speaks again.
    #[test]
    fn a_held_delivery_with_a_mid_delivery_connect_is_not_flagged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.domain_session_for(&thread).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-1".to_owned()));
        ws.seed_test_task(answer_wait("t-1", thread.clone()));
        let deliver = HeldAfterConnect {
            ws: Arc::clone(&ws),
            thread: thread.clone(),
            seen: Mutex::new(Vec::new()),
        };

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "the held nudge is accepted");
        let uuid = ws
            .drive_clocks
            .lock()
            .get(&thread)
            .and_then(|clock| clock.last_uuid.clone())
            .expect("the clock records its prompt id");
        ws.held_prompt_carried(&thread, &uuid);
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "the connected carrier's change is drained");
        ws.domain_session_for(&thread).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-3".to_owned()));
        assert_eq!(pass(&ws, &deliver, 1_060), 1, "the next occupant's change speaks again");
        assert_eq!(deliver.seen.lock().len(), 2, "one delivery per accepted pass");
    }

    /// A delivery that carries the hold to a successor inside the delivery
    /// itself: the successor connects and the prompt is drained before the
    /// accepted write runs.
    struct CarriesInsideDelivery {
        ws: Arc<Workspace>,
        thread: SessionSlot,
        seen: Mutex<Vec<(SessionSlot, String)>>,
    }

    impl Deliver for CarriesInsideDelivery {
        fn to_seat(&self, slot: &SessionSlot, text: &str) -> Delivery {
            self.seen.lock().push((slot.clone(), text.to_owned()));
            Delivery::Held
        }

        fn to_seat_with_id(&self, slot: &SessionSlot, text: &str, uuid: &str) -> Delivery {
            if slot == &self.thread {
                self.ws.domain_session_for(&self.thread).expect("domain").lock().session_id =
                    Some(forge_primitives::SessionId::new("occupant-2".to_owned()));
                self.ws.held_prompt_carried(&self.thread, uuid);
            }
            self.seen.lock().push((slot.clone(), text.to_owned()));
            Delivery::Held
        }
    }

    /// **A hold drained inside the delivery stays answered.** The successor
    /// connected and took the prompt before the accepted write ran; the
    /// clock's merge must keep the carrier's occupant and the answered hold
    /// rather than overwrite them with the delivery's own snapshot. The
    /// pre-stamped id is what lets the drain find the clock at all.
    #[test]
    fn a_mid_delivery_carry_keeps_the_hold_answered() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.domain_session_for(&thread).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-1".to_owned()));
        ws.seed_test_task(answer_wait("t-1", thread.clone()));
        let deliver = CarriesInsideDelivery {
            ws: Arc::clone(&ws),
            thread: thread.clone(),
            seen: Mutex::new(Vec::new()),
        };

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "the held nudge is accepted");
        let (held, occupant) = {
            let clocks = ws.drive_clocks.lock();
            let clock = clocks.get(&thread).expect("the thread's clock");
            (clock.last_delivery_held, clock.last_occupant.clone())
        };
        assert!(!held, "the mid-delivery drain answered the hold");
        assert_eq!(
            occupant.as_ref().map(forge_primitives::SessionId::as_str),
            Some("occupant-2"),
            "the carrier's occupant, not the pre-delivery one, is recorded",
        );
        ws.domain_session_for(&thread).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-3".to_owned()));
        assert_eq!(pass(&ws, &deliver, 1_060), 1, "the later occupant's change is a real one");
    }

    /// **A carried id the clock never held leaves it alone.** The drain names
    /// the prompt it carries, so an id the clock did not record is a
    /// different prompt: the outstanding hold stays held and the next pass
    /// stays quiet.
    #[test]
    fn a_carried_uuid_that_does_not_match_leaves_the_clock() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.seed_test_task(answer_wait("t-1", thread.clone()));
        let deliver = HeldDouble::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "the held nudge is accepted");
        assert!(
            ws.drive_clocks.lock().get(&thread).is_some_and(|clock| clock.last_delivery_held),
            "the accepted hold is on the clock",
        );
        ws.held_prompt_carried(&thread, "not-the-drive");
        assert!(
            ws.drive_clocks.lock().get(&thread).is_some_and(|clock| clock.last_delivery_held),
            "a drain of another prompt leaves the hold standing",
        );
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "so the same claim stays quiet");
    }

    /// **A drain then a real successor re-arms.** The successor that took
    /// the held words answered the hold, not the claim: when a different
    /// occupant lands after it, the words it carries are not that occupant's
    /// and the claim speaks again.
    #[test]
    fn a_same_id_drain_then_a_new_occupant_rearms() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.domain_session_for(&thread).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-1".to_owned()));
        ws.seed_test_task(answer_wait("t-1", thread.clone()));
        let deliver = HeldDouble::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "the held nudge is accepted");
        let uuid = ws
            .drive_clocks
            .lock()
            .get(&thread)
            .and_then(|clock| clock.last_uuid.clone())
            .expect("the clock records its prompt id");
        ws.held_prompt_carried(&thread, &uuid);
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "the carrier already has the claim");
        ws.domain_session_for(&thread).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-2".to_owned()));
        assert_eq!(pass(&ws, &deliver, 1_060), 1, "the next occupant's change speaks again");
    }

    /// A delivery that records the prompt id it is handed: only
    /// `to_seat_with_id` records, so a caller that reached `to_seat` would
    /// leave the record empty.
    #[derive(Default)]
    struct RecordsId {
        seen: Mutex<Vec<String>>,
    }

    impl Deliver for RecordsId {
        fn to_seat(&self, _slot: &SessionSlot, _text: &str) -> Delivery {
            Delivery::Delivered
        }

        fn to_seat_with_id(&self, _slot: &SessionSlot, _text: &str, uuid: &str) -> Delivery {
            self.seen.lock().push(uuid.to_owned());
            Delivery::Delivered
        }
    }

    /// **The thread nudge reaches the delivery through its stamped id.** The
    /// clock records the id it stamped before delivering, and the delivery
    /// is handed that same id through `to_seat_with_id` - not the id-less
    /// `to_seat` - so a settle or drain can recognise the prompt later.
    #[test]
    fn a_thread_nudge_carries_its_stamped_prompt_id() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.seed_test_task(answer_wait("t-1", thread.clone()));
        let deliver = RecordsId::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "the holder is nudged");
        let recorded = deliver.seen.lock().clone();
        assert_eq!(recorded.len(), 1, "the nudge took the id-carrying delivery");
        let uuid = ws
            .drive_clocks
            .lock()
            .get(&thread)
            .and_then(|clock| clock.last_uuid.clone())
            .expect("the clock records its prompt id");
        assert_eq!(recorded[0], uuid, "the delivery was handed the id the clock stamps");
    }

    /// A delivery that finds the seat's session id gone mid-dispatch: the
    /// occupant is cleared while the prompt is in flight.
    struct ClearsOccupant {
        ws: Arc<Workspace>,
        seat: SessionSlot,
    }

    impl Deliver for ClearsOccupant {
        fn to_seat(&self, slot: &SessionSlot, _text: &str) -> Delivery {
            if slot == &self.seat {
                self.ws.domain_session_for(&self.seat).expect("domain").lock().session_id = None;
            }
            Delivery::Delivered
        }
    }

    /// **A seat that loses its id mid-delivery still names the occupant that
    /// ran it.** The clock falls back to the pre-delivery occupant, so the
    /// session id that lands next is a real successor change and speaks
    /// again rather than reading as a first connect.
    #[test]
    fn a_delivery_whose_seat_loses_its_id_mid_flight_rearms_the_successor() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.domain_session_for(&thread).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-1".to_owned()));
        ws.seed_test_task(answer_wait("t-1", thread.clone()));
        let deliver = ClearsOccupant { ws: Arc::clone(&ws), seat: thread.clone() };

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "the holder is nudged");
        ws.domain_session_for(&thread).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-2".to_owned()));
        assert_eq!(
            pass(&ws, &deliver, 1_060),
            1,
            "the successor that lands after the cleared id is a real change",
        );
    }

    /// **The orchestrator's own seat lost its id mid-delivery.** The thread's
    /// case on the orchestrator slot: the clock falls back to the
    /// pre-delivery occupant, so the id that lands next speaks again.
    #[test]
    fn an_orchestrator_seat_losing_its_id_mid_flight_rearms_the_successor() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.domain_session_for(&orchestrator()).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-1".to_owned()));
        ws.seed_test_task(task("t-1", TaskStatus::InProgress, Some(orchestrator())));
        let deliver = ClearsOccupant { ws: Arc::clone(&ws), seat: orchestrator() };

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "the orchestrator is nudged");
        ws.domain_session_for(&orchestrator()).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-2".to_owned()));
        assert_eq!(
            pass(&ws, &deliver, 1_060),
            1,
            "the successor that lands after the cleared id is a real change",
        );
    }

    /// **A real occupant swap re-arms the claim at once.** A delivered (not
    /// held) nudge was run by the old occupant, so the successor has not seen
    /// it and the same claim speaks on the next pass.
    #[test]
    fn an_orchestrators_new_occupant_is_nudged_for_the_same_claim() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.domain_session_for(&orchestrator()).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-1".to_owned()));
        ws.seed_test_task(task("t-1", TaskStatus::InProgress, Some(orchestrator())));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        ws.domain_session_for(&orchestrator()).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-2".to_owned()));
        assert_eq!(pass(&ws, &deliver, 1_060), 1, "the new occupant is nudged at once");
    }

    /// **An orchestrator delivery records the id it was made under.** The
    /// clock is settled by that id, so a settle of it clears the outstanding
    /// claim and the next pass speaks afresh.
    #[test]
    fn an_orchestrator_delivery_records_its_uuid() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(task("t-1", TaskStatus::InProgress, Some(orchestrator())));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        let uuid = ws
            .drive_clocks
            .lock()
            .get(&orchestrator())
            .and_then(|clock| clock.last_uuid.clone())
            .expect("the clock records its prompt id");
        ws.settle_held_prompt(&orchestrator(), &uuid, None);
        assert_eq!(pass(&ws, &deliver, 1_060), 1, "the clock is gone, so the claim is fresh");
    }

    /// **An orchestrator's held nudge is not re-sent to the successor.** The
    /// successor the hold names already carries the words, so the session id
    /// that lands after it must not re-arm the claim.
    #[test]
    fn an_orchestrators_held_delivery_is_not_resent_to_the_successor() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.domain_session_for(&orchestrator()).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-1".to_owned()));
        ws.seed_test_task(task("t-1", TaskStatus::InProgress, Some(orchestrator())));
        let deliver = HeldDouble::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "the held nudge is accepted");
        ws.domain_session_for(&orchestrator()).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-2".to_owned()));
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "the successor carries it already");
        assert_eq!(pass(&ws, &deliver, 1_120), 0);
        assert_eq!(deliver.seen.lock().len(), 1, "and nothing was sent again");
    }

    /// **An orchestrator's first Connected is not a new occupant.** It stamps
    /// the id of the occupant that ran the nudge already, so the clock adopts
    /// it rather than re-arming the claim.
    #[test]
    fn an_orchestrators_first_connected_occupant_is_not_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(task("t-1", TaskStatus::InProgress, Some(orchestrator())));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        ws.domain_session_for(&orchestrator()).expect("domain").lock().session_id =
            Some(forge_primitives::SessionId::new("occupant-1".to_owned()));
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "the occupant that ran it is adopted");
        assert_eq!(pass(&ws, &deliver, 1_120), 0);
    }

    /// **A row in flight with no live owner is named.** A despawned thread's
    /// in-progress row reads as progress on the board while nobody is working
    /// it; the drive is the surface that says so.
    #[test]
    fn a_stopped_orchestrator_names_an_in_flight_row_with_no_live_owner() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut held = task(
            "t-1",
            TaskStatus::InProgress,
            Some(SessionSlot::thread("TestOrg", PROJECT, "w-gone")),
        );
        held.updated_at = epoch(1_000);
        ws.seed_test_task(held);
        let deliver = Recording::default();

        let now = 1_000 + crate::board::STALLED_THREAD_SECS + 60;
        assert_eq!(pass(&ws, &deliver, now), 1, "{:?}", deliver.seen.lock());
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("1 row in flight and not moving (\"subject t-1\")"), "{text}");
    }

    /// A Pending row held by a thread with no registry entry at all is the
    /// same in-flight row: nobody will move it, so the drive names it.
    #[test]
    fn a_stopped_orchestrator_names_a_dead_threads_pending_row() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut held = task(
            "t-1",
            TaskStatus::Pending,
            Some(SessionSlot::thread("TestOrg", PROJECT, "w-gone")),
        );
        held.updated_at = epoch(1_000);
        ws.seed_test_task(held);
        let deliver = Recording::default();

        let now = 1_000 + crate::board::STALLED_THREAD_SECS + 60;
        assert_eq!(pass(&ws, &deliver, now), 1, "{:?}", deliver.seen.lock());
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("1 row in flight and not moving (\"subject t-1\")"), "{text}");
    }

    /// An in-progress row owned by nobody is in flight with no one to move
    /// it, so the drive names it too.
    #[test]
    fn a_stopped_orchestrator_names_an_unowned_row_in_progress() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut held = task("t-1", TaskStatus::InProgress, None);
        held.updated_at = epoch(1_000);
        ws.seed_test_task(held);
        let deliver = Recording::default();

        let now = 1_000 + crate::board::STALLED_THREAD_SECS + 60;
        assert_eq!(pass(&ws, &deliver, now), 1, "{:?}", deliver.seen.lock());
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("1 row in flight and not moving (\"subject t-1\")"), "{text}");
    }

    /// A row that moved inside the window is between steps: naming it would
    /// cost a look per step, so the drive says nothing.
    #[test]
    fn an_in_flight_row_inside_the_window_is_not_named() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let now = 1_000 + crate::board::STALLED_THREAD_SECS + 60;
        let mut held = task(
            "t-1",
            TaskStatus::Pending,
            Some(SessionSlot::thread("TestOrg", PROJECT, "w-gone")),
        );
        held.updated_at = epoch(now - 60);
        ws.seed_test_task(held);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, now), 0, "a moved row is not in flight and stuck");
        assert!(
            !deliver.seen.lock().iter().any(|(_, text)| text.contains("in flight and not moving")),
            "the fact never renders: {:?}",
            deliver.seen.lock(),
        );
    }

    /// **A row exactly at the window is still moving.** The threshold is
    /// strict: a touch exactly the window ago has not stalled.
    #[test]
    fn an_in_flight_row_at_exactly_the_window_is_not_named() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let now = 1_000 + crate::board::STALLED_THREAD_SECS + 60;
        let mut held = task(
            "t-1",
            TaskStatus::Pending,
            Some(SessionSlot::thread("TestOrg", PROJECT, "w-gone")),
        );
        held.updated_at = epoch(now - crate::board::STALLED_THREAD_SECS);
        ws.seed_test_task(held);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, now), 0, "exactly at the window is not past it");
        assert!(
            !deliver.seen.lock().iter().any(|(_, text)| text.contains("in flight and not moving")),
            "{:?}",
            deliver.seen.lock(),
        );
    }

    /// **A waiting row owned by an absent thread is not in flight.** Its
    /// status is the wait, and nobody is asked to move it as a stalled row.
    #[test]
    fn a_waiting_row_owned_by_an_absent_thread_is_not_named() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut held = task(
            "t-1",
            TaskStatus::Waiting,
            Some(SessionSlot::thread("TestOrg", PROJECT, "w-gone")),
        );
        held.updated_at = epoch(1_000);
        ws.seed_test_task(held);
        let deliver = Recording::default();

        let now = 1_000 + crate::board::STALLED_THREAD_SECS + 60;
        assert_eq!(pass(&ws, &deliver, now), 0, "{:?}", deliver.seen.lock());
    }

    /// A pick reserved for the user is the user's: the drive leaves it.
    #[test]
    fn a_reserved_row_is_not_named_as_in_flight() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut held = Task {
            reserved: Some(forge_primitives::tasks::ReservedBy::User),
            ..task(
                "t-1",
                TaskStatus::Pending,
                Some(SessionSlot::thread("TestOrg", PROJECT, "w-gone")),
            )
        };
        held.updated_at = epoch(1_000);
        ws.seed_test_task(held);
        let deliver = Recording::default();

        let now = 1_000 + crate::board::STALLED_THREAD_SECS + 60;
        assert_eq!(pass(&ws, &deliver, now), 0, "a reserved pick is the user's");
        assert!(
            !deliver.seen.lock().iter().any(|(_, text)| text.contains("in flight and not moving")),
            "{:?}",
            deliver.seen.lock(),
        );
    }

    /// A `Restarting` thread's row is not in flight and stuck: the heal is
    /// resuming it, so it will move.
    #[test]
    fn a_restarting_threads_row_is_not_named_as_in_flight() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        insert_live_thread(&ws, "w-1", forge_primitives::ThreadLiveness::Restarting);
        let mut held = task(
            "t-1",
            TaskStatus::InProgress,
            Some(SessionSlot::thread("TestOrg", PROJECT, "w-1")),
        );
        held.updated_at = epoch(1_000);
        ws.seed_test_task(held);
        let deliver = Recording::default();

        let now = 1_000 + crate::board::STALLED_THREAD_SECS + 60;
        assert_eq!(pass(&ws, &deliver, now), 0, "the heal is resuming the thread");
        assert!(
            !deliver.seen.lock().iter().any(|(_, text)| text.contains("in flight and not moving")),
            "{:?}",
            deliver.seen.lock(),
        );
    }

    /// A `Failed` thread's row is in flight with no live owner: its registry
    /// entry says it will not run, so the drive names it.
    #[test]
    fn a_failed_threads_row_is_named_as_in_flight() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        insert_live_thread(&ws, "w-1", forge_primitives::ThreadLiveness::Failed);
        let mut held = task(
            "t-1",
            TaskStatus::InProgress,
            Some(SessionSlot::thread("TestOrg", PROJECT, "w-1")),
        );
        held.updated_at = epoch(1_000);
        ws.seed_test_task(held);
        let deliver = Recording::default();

        let now = 1_000 + crate::board::STALLED_THREAD_SECS + 60;
        assert_eq!(pass(&ws, &deliver, now), 1, "{:?}", deliver.seen.lock());
        let text = &deliver.seen.lock()[0].1;
        assert!(text.contains("1 row in flight and not moving (\"subject t-1\")"), "{text}");
    }

    #[test]
    fn a_running_turn_is_not_a_stop() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(task("t-1", TaskStatus::InProgress, Some(orchestrator())));
        ws.domain_session_for(&orchestrator()).expect("domain").lock().commit_turn();
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "an orchestrator mid-turn has not stopped");
    }

    /// One outstanding nudge per project: the SAME claim is never re-sent,
    /// however long it holds; a changed claim is the one that speaks again,
    /// and not inside the gap.
    #[test]
    fn one_outstanding_nudge_per_claim() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(task("t-1", TaskStatus::Pending, None));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "inside the gap");
        assert_eq!(
            pass(&ws, &deliver, 1_000 + DRIVE_MIN_GAP_SECS),
            0,
            "the same claim is already outstanding; the gap does not re-open it",
        );

        // A changed board is a new fact, and the gap still bounds it.
        ws.seed_test_task(task("t-2", TaskStatus::Pending, None));
        assert_eq!(
            pass(&ws, &deliver, 1_000 + DRIVE_MIN_GAP_SECS + 60),
            1,
            "a changed claim speaks once the gap is spent",
        );
        assert_eq!(
            pass(&ws, &deliver, 4_000 + DRIVE_MIN_GAP_SECS),
            0,
            "and then it holds like any other claim",
        );
        assert_eq!(deliver.seen.lock().len(), 2);
    }

    /// The claim clearing drops the clock: a fresh claim is nudged at once
    /// rather than waiting out the old gap.
    #[test]
    fn a_cleared_claim_starts_a_fresh_clock() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(task("t-1", TaskStatus::Pending, None));
        let deliver = Recording::default();
        assert_eq!(pass(&ws, &deliver, 1_000), 1);

        // The orchestrator took the row and ended it: nothing claims the orchestrator any more.
        ws.update_task(PROJECT, &TaskId::from("t-1"), forge_primitives::tasks::By::User, |task| {
            task.status = TaskStatus::Canceled;
            task.detail = Some("moot".to_owned());
        })
        .expect("no refusal");
        assert_eq!(
            pass(&ws, &deliver, 1_030),
            0,
            "nothing claims the orchestrator; the clock clears"
        );

        ws.seed_test_task(task("t-2", TaskStatus::Pending, None));
        assert_eq!(pass(&ws, &deliver, 1_060), 1, "a fresh claim speaks at once");
    }

    #[test]
    fn a_sleeping_orchestrator_is_never_woken() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(task("t-1", TaskStatus::Pending, None));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0);
        assert!(deliver.seen.lock().is_empty(), "a sleeping orchestrator is never woken");
    }

    #[test]
    fn an_orchestrator_that_slept_mid_claim_is_skipped() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(task("t-1", TaskStatus::Pending, None));
        let deliver = Recording::default();
        assert_eq!(pass(&ws, &deliver, 1_000), 1);

        sleep(&ws);
        assert_eq!(pass(&ws, &deliver, 1_000 + DRIVE_MIN_GAP_SECS + 60), 0);
        assert_eq!(deliver.seen.lock().len(), 1);
    }

    /// A failed delivery is not a nudge: the clock stays open, so the next
    /// tick tries again, and the failure episode logs once.
    #[test]
    fn a_failed_delivery_retries_and_logs_once() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(task("t-1", TaskStatus::Pending, None));
        let deliver = Flaky::default();
        let caught = Caught::default();
        let subscriber = tracing_subscriber::layer::SubscriberExt::with(
            tracing_subscriber::Registry::default(),
            caught.clone(),
        );

        tracing::subscriber::with_default(subscriber, || {
            assert_eq!(pass(&ws, &deliver, 1_000), 0, "nothing landed");
            assert_eq!(pass(&ws, &deliver, 1_060), 0, "and it retries each tick");
        });
        assert_eq!(*deliver.seen.lock(), 2, "two attempts");
        assert_eq!(warnings(&caught).len(), 1, "one warning for the episode");

        let landed = Caught::default();
        let subscriber = tracing_subscriber::layer::SubscriberExt::with(
            tracing_subscriber::Registry::default(),
            landed.clone(),
        );
        deliver.open.store(true, std::sync::atomic::Ordering::SeqCst);
        tracing::subscriber::with_default(subscriber, || {
            assert_eq!(pass(&ws, &deliver, 1_120), 1, "the retry lands");
        });
        assert_eq!(
            recoveries(&landed).len(),
            1,
            "the recovery is noted once: {:?}",
            recoveries(&landed),
        );
    }

    /// A failed thread nudge is retried each tick and logs the episode
    /// once, exactly as the orchestrator path does.
    #[test]
    fn a_failed_thread_delivery_retries_and_logs_once() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.seed_test_task(answer_wait("t-1", thread));
        let deliver = Flaky::default();
        let caught = Caught::default();
        let subscriber = tracing_subscriber::layer::SubscriberExt::with(
            tracing_subscriber::Registry::default(),
            caught.clone(),
        );

        tracing::subscriber::with_default(subscriber, || {
            assert_eq!(pass(&ws, &deliver, 1_000), 0, "nothing landed");
            assert_eq!(pass(&ws, &deliver, 1_060), 0, "and it retries each tick");
        });
        assert_eq!(*deliver.seen.lock(), 2, "two attempts");
        assert_eq!(warnings(&caught).len(), 1, "one warning for the episode");

        let landed = Caught::default();
        let subscriber = tracing_subscriber::layer::SubscriberExt::with(
            tracing_subscriber::Registry::default(),
            landed.clone(),
        );
        deliver.open.store(true, std::sync::atomic::Ordering::SeqCst);
        tracing::subscriber::with_default(subscriber, || {
            assert_eq!(pass(&ws, &deliver, 1_120), 1, "the retry lands");
        });
        assert_eq!(
            recoveries(&landed).len(),
            1,
            "the thread's recovery is noted once: {:?}",
            recoveries(&landed),
        );
    }

    /// **A failed thread's waiting row is not nudged.** Its registry entry
    /// says it will not run, so the turn would never be read; the orchestrator
    /// is mid-turn, so nothing else delivers.
    #[test]
    fn a_failed_threads_wait_is_not_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        insert_live_thread(&ws, "w-1", forge_primitives::ThreadLiveness::Failed);
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        ws.seed_test_task(answer_wait("t-1", thread));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "a failed thread is not prompted");
        assert!(deliver.seen.lock().is_empty(), "{:?}", deliver.seen.lock());
    }

    /// **A registry row with no session behind it is not prompted.** A thread
    /// between spawn and connect has a registry row but nothing a prompt can
    /// reach; the orchestrator is mid-turn, so nothing else delivers.
    #[test]
    fn a_registry_running_thread_with_no_session_is_not_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        ws.seed_test_task(answer_wait("t-1", SessionSlot::thread("TestOrg", PROJECT, "w-1")));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "a bare registry row is not a seat");
        assert!(deliver.seen.lock().is_empty(), "{:?}", deliver.seen.lock());
    }

    /// A waiting ask on the person, with the item fields the lifecycle
    /// reads.
    fn ask(
        id: &str,
        kind: forge_primitives::tasks::AskKind,
        due: Option<forge_primitives::tasks::Deadline>,
        acknowledged_at: Option<SystemTime>,
        snoozed: Option<forge_primitives::tasks::Snooze>,
    ) -> Task {
        let mut task = task(id, TaskStatus::Waiting, Some(orchestrator()));
        task.request = Some(forge_primitives::tasks::Request {
            kind,
            question: format!("question {id}"),
            options: Vec::new(),
            class: None,
            answer: None,
        });
        task.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: None,
            since: Some(epoch(0)),
            raised_at: None,
            due,
            acknowledged_at,
            snoozed,
            expired_at: None,
        });
        task
    }

    fn deadline(at: u64, default: DefaultIfIgnored) -> forge_primitives::tasks::Deadline {
        forge_primitives::tasks::Deadline {
            at: epoch(at),
            default,
            ran_at: None,
            period_secs: None,
        }
    }

    /// **The expire default ends the row and keeps its record** - the
    /// person's silence is not approval, and the ask stays readable.
    #[test]
    fn an_expired_ask_ends_canceled_with_its_record() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(ask(
            "t-1",
            forge_primitives::tasks::AskKind::Clarification,
            Some(deadline(500, DefaultIfIgnored::Expire)),
            None,
            None,
        ));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "expiry speaks to no one");
        let rows = ws.tasks_for_project(PROJECT);
        assert_eq!(rows[0].status, TaskStatus::Canceled, "the row ended canceled");
        let wait = rows[0].waiting_on.as_ref().expect("the wait's record is kept");
        assert!(wait.expired_at.is_some(), "and says when it expired");
        assert!(rows[0].request.is_some(), "the ask itself is kept");
    }

    /// **The escalate default names the ask once**, leaves it waiting, and
    /// does not repeat on the next pass.
    #[test]
    fn an_escalated_ask_is_named_once_and_stays_waiting() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut row = ask(
            "t-1",
            forge_primitives::tasks::AskKind::Decision,
            Some(deadline(500, DefaultIfIgnored::Escalate)),
            None,
            None,
        );
        row.version = 3;
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(
            pass(&ws, &deliver, 1_000),
            2,
            "the escalation lands, and the drive names the wait",
        );
        let seen = deliver.seen.lock();
        assert_eq!(seen[0].0, orchestrator());
        assert!(seen[0].1.contains("went unanswered"), "{}", seen[0].1);
        for clause in [
            "default is escalate",
            "AskUserQuestion",
            "(the row's question and options)",
            "records the answer on the row itself with `tasks__answer`",
            "you record nothing for an ask on a row a thread holds",
            "A row whose holding thread is gone - failed or despawned; a sleeping thread is \
             nudged at its next start and is not gone - or an ask on an unowned row - a row \
             with no owner, never a row that was never minted, which `tasks__wait` refuses \
             until taken - is taken by you with `tasks__update` `owner: \"orchestrator\"` \
             before you ask and record it",
            "A look is the orchestrator's to attest: the seat holding a look shows the proof \
             in the chat as screenshots or measured evidence - never a \
             `documents__hand_off` reviewable card or a `browser_hand_off` -",
            "a send-back: the row's existing detail with the user's words composed onto it, \
             re-sent whole (`tasks__get` first) as the row moves back to in_progress with \
             `tasks__update`, then the owner told to resume with `agents__send_message`",
            "never a report line alone",
            "Run forge-board-sweep to work the board.",
        ] {
            assert!(seen[0].1.contains(clause), "missing {clause:?}: {}", seen[0].1);
        }
        drop(seen);
        let rows = ws.tasks_for_project(PROJECT);
        assert_eq!(rows[0].status, TaskStatus::Waiting, "escalate keeps the ask waiting");
        // **The delivered run is recorded on the wait**, which is what the
        // read hands back as `ran_at`: the row stays waiting, so without the
        // field a consumer could not tell a fired escalation from one ahead.
        let due = rows[0].waiting_on.as_ref().and_then(|wait| wait.due).expect("a deadline");
        assert_eq!(due.ran_at, Some(epoch(1_000)), "the escalation's run is recorded");
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "and never repeats");
    }

    /// **The reask default re-arms the deadline** one period out, so the
    /// ask keeps its own clock rather than expiring by accident.
    #[test]
    fn a_reask_default_rearms_the_deadline() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut row = ask(
            "t-1",
            forge_primitives::tasks::AskKind::Clarification,
            Some(deadline(500, DefaultIfIgnored::Reask)),
            None,
            None,
        );
        row.version = 3;
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 2, "the reask lands, and the drive names the wait");
        let seen = deliver.seen.lock();
        assert_eq!(seen[0].0, orchestrator(), "the nudge reaches the orchestrator");
        for clause in [
            "default is reask",
            "ask the user again",
            "AskUserQuestion",
            "(the row's question and options)",
            "records the answer on the row itself with `tasks__answer`",
            "you record nothing for an ask on a row a thread holds",
            "A row whose holding thread is gone - failed or despawned; a sleeping thread is \
             nudged at its next start and is not gone - or an ask on an unowned row - a row \
             with no owner, never a row that was never minted, which `tasks__wait` refuses \
             until taken - is taken by you with `tasks__update` `owner: \"orchestrator\"` \
             before you ask and record it",
            "A look is the orchestrator's to attest: the seat holding a look shows the proof \
             in the chat as screenshots or measured evidence - never a \
             `documents__hand_off` reviewable card or a `browser_hand_off` -",
            "a send-back: the row's existing detail with the user's words composed onto it, \
             re-sent whole (`tasks__get` first) as the row moves back to in_progress with \
             `tasks__update`, then the owner told to resume with `agents__send_message`",
            "never a report line alone",
            "Run forge-board-sweep to work the board.",
        ] {
            assert!(seen[0].1.contains(clause), "missing {clause:?}: {}", seen[0].1);
        }
        drop(seen);
        let rows = ws.tasks_for_project(PROJECT);
        assert_eq!(rows[0].status, TaskStatus::Waiting, "the ask stays");
        let due = rows[0].waiting_on.as_ref().and_then(|wait| wait.due).expect("a deadline");
        assert!(due.at > epoch(1_000), "re-armed ahead of now");
        assert_eq!(due.ran_at, None, "and armed again");
    }

    /// **A reask re-arms by the deadline's own period**, not by the wait's
    /// age: a deadline added to an old wait must not buy the next period
    /// with the wait's whole life.
    #[test]
    fn a_reask_rearms_by_the_deadlines_period_not_the_waits_age() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(ask(
            "t-1",
            forge_primitives::tasks::AskKind::Clarification,
            Some(forge_primitives::tasks::Deadline {
                at: epoch(500),
                default: DefaultIfIgnored::Reask,
                ran_at: None,
                period_secs: Some(600),
            }),
            None,
            None,
        ));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 2, "the reask lands, and the drive names the wait");
        let due = ws.tasks_for_project(PROJECT)[0]
            .waiting_on
            .as_ref()
            .and_then(|wait| wait.due)
            .expect("a deadline");
        assert_eq!(
            due.at,
            epoch(1_000) + Duration::from_secs(600),
            "the stated period re-arms it, not the 500s the wait had already run",
        );
    }

    /// **A thread-held reask ask is nudged on the pass its due fires.** The
    /// default re-arms the deadline ahead of now, and the pass still sees the
    /// asked row as past its period: the thread gets the direct-ask nudge
    /// and the orchestrator gets the reask text.
    #[test]
    fn a_thread_holding_a_reask_ask_with_an_unfired_due_is_nudged_to_ask_directly() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let row = user_ask_wait(
            "t-1",
            thread.clone(),
            Some(deadline(500, DefaultIfIgnored::Reask)),
            None,
            None,
        );
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 2, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        assert!(
            seen.iter().any(|(slot, text)| *slot == thread
                && text.contains("is past its waiting period")
                && text.contains("Put the question to the user directly with `AskUserQuestion`")),
            "the holding thread is nudged directly: {seen:?}",
        );
        assert!(
            seen.iter().any(|(slot, text)| *slot == orchestrator()
                && text.contains("default is reask")
                && text.contains("ask the user again")),
            "the orchestrator is told the default reasked: {seen:?}",
        );
    }

    /// **A parked thread-held reask ask is nudged on its firing pass.** The
    /// re-armed deadline is ahead of now, and the thread still hears the
    /// direct-ask nudge the same pass the default ran.
    #[test]
    fn a_parked_thread_holding_a_reask_ask_is_nudged_on_the_firing_pass() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = user_ask_wait(
            "t-1",
            thread.clone(),
            Some(deadline(500, DefaultIfIgnored::Reask)),
            None,
            None,
        );
        row.waiting_on.as_mut().expect("a wait").parked = true;
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 2, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        assert!(
            seen.iter().any(|(slot, text)| *slot == thread
                && text.contains("Put the question to the user directly with `AskUserQuestion`")),
            "the parked thread-held ask still nudges its thread: {seen:?}",
        );
        assert!(
            seen.iter()
                .any(|(slot, text)| *slot == orchestrator() && text.contains("default is reask")),
            "the orchestrator is told the default reasked: {seen:?}",
        );
    }

    /// **A parked orchestrator-held reask ask is named in the waiting set on
    /// its firing pass.** Its re-armed deadline is ahead of now, and the
    /// waiting-set fact still names the parked ask the default just fired on.
    #[test]
    fn a_parked_orchestrator_holding_a_reask_ask_is_named_on_the_firing_pass() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        let mut row = ask(
            "t-1",
            forge_primitives::tasks::AskKind::Decision,
            Some(deadline(500, DefaultIfIgnored::Reask)),
            None,
            None,
        );
        row.waiting_on.as_mut().expect("a wait").parked = true;
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 2, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        assert!(
            seen.iter()
                .any(|(slot, text)| *slot == orchestrator() && text.contains("default is reask")),
            "the reask text reaches the orchestrator: {seen:?}",
        );
        assert!(
            seen.iter().any(|(slot, text)| *slot == orchestrator()
                && text.contains("waiting on the user")
                && text.contains("\"subject t-1\" (ask, default: reask)")),
            "the waiting set names the parked reask ask: {seen:?}",
        );
    }

    /// **An expire past its due cancels the row and nudges no one directly.**
    /// The default ends the ask; it does not initiate a direct ask.
    #[test]
    fn an_expiring_ask_past_its_due_is_canceled_without_a_direct_ask_nudge() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row =
            user_ask_wait("t-1", thread, Some(deadline(500, DefaultIfIgnored::Expire)), None, None);
        row.waiting_on.as_mut().expect("a wait").parked = true;
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 0, "{:?}", deliver.seen.lock());
        assert!(
            deliver.seen.lock().is_empty(),
            "an expiry nudges no one directly: {:?}",
            deliver.seen.lock(),
        );
        assert_eq!(
            ws.tasks_for_project(PROJECT)[0].status,
            TaskStatus::Canceled,
            "the expire default ended the row",
        );
    }

    /// **A snoozed ask stays quiet, and its deadline still runs**: a
    /// deferral is about attention, not about time, so the named default
    /// lands on schedule rather than waiting for the person's snooze.
    #[test]
    fn a_snoozed_ask_stays_quiet_and_its_deadline_still_runs() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(ask(
            "t-1",
            forge_primitives::tasks::AskKind::Decision,
            Some(deadline(500, DefaultIfIgnored::Expire)),
            Some(epoch(100)),
            Some(forge_primitives::tasks::Snooze {
                until: forge_primitives::tasks::SnoozeUntil::At(epoch(9_999)),
                since: epoch(0),
            }),
        ));
        let deliver = Recording::default();

        assert_eq!(
            pass(&ws, &deliver, 1_000),
            0,
            "a deferral is quiet, and an expiry speaks to no one",
        );
        assert!(deliver.seen.lock().is_empty(), "no forgotten nudge while the deferral holds");
        assert_eq!(
            ws.tasks_for_project(PROJECT)[0].status,
            TaskStatus::Canceled,
            "the deadline ran ahead of the deferral",
        );
    }

    /// **An acknowledged ask standing unanswered is named once**: seen is
    /// not answered, and a forgotten acknowledgement is the person's own
    /// gap made visible to the orchestrator.
    #[test]
    fn a_forgotten_acknowledgement_is_named_once() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(ask(
            "t-1",
            forge_primitives::tasks::AskKind::Decision,
            None,
            Some(epoch(0)),
            None,
        ));
        let deliver = Recording::default();

        assert_eq!(
            pass(&ws, &deliver, 4 * 3_600 + 1),
            2,
            "the forgetting lands, and the drive names the wait",
        );
        let seen = deliver.seen.lock();
        assert_eq!(seen[0].0, orchestrator(), "the nudge reaches the orchestrator");
        assert!(seen[0].1.contains("acknowledged"), "{}", seen[0].1);
        for clause in [
            "was acknowledged",
            "AskUserQuestion",
            "(the row's question and options)",
            "records the answer on the row itself with `tasks__answer`",
            "you record nothing for an ask on a row a thread holds",
            "A row whose holding thread is gone - failed or despawned; a sleeping thread is \
             nudged at its next start and is not gone - or an ask on an unowned row - a row \
             with no owner, never a row that was never minted, which `tasks__wait` refuses \
             until taken - is taken by you with `tasks__update` `owner: \"orchestrator\"` \
             before you ask and record it",
            "A look is the orchestrator's to attest: the seat holding a look shows the proof \
             in the chat as screenshots or measured evidence - never a \
             `documents__hand_off` reviewable card or a `browser_hand_off` -",
            "a send-back: the row's existing detail with the user's words composed onto it, \
             re-sent whole (`tasks__get` first) as the row moves back to in_progress with \
             `tasks__update`, then the owner told to resume with `agents__send_message`",
            "never a report line alone",
            "Run forge-board-sweep to work the board.",
        ] {
            assert!(seen[0].1.contains(clause), "missing {clause:?}: {}", seen[0].1);
        }
        drop(seen);
        assert_eq!(pass(&ws, &deliver, 4 * 3_600 + 60), 0, "and not every pass");
    }

    /// **A policy-settled ask's forgotten acknowledgement nudges no thread.**
    /// The policy note is the answer, so the lifecycle skips the class and
    /// the thread reach-out skips it the same way.
    #[test]
    fn a_settled_class_ask_with_a_forgotten_acknowledgement_is_not_nudged() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = user_ask_wait("t-1", thread, None, Some(epoch(0)), None);
        row.request = Some(forge_primitives::tasks::Request {
            kind: forge_primitives::tasks::AskKind::Teaching,
            question: "how should a flaky check retry?".to_owned(),
            options: Vec::new(),
            class: Some("ci-flake".to_owned()),
            answer: None,
        });
        ws.seed_test_task(row);
        ws.settle_policy(PROJECT, "ci-flake", "never retry a flake twice", &TaskId::from("t-1"))
            .expect("the policy note lands");
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 4 * 3_600 + 1), 0, "{:?}", deliver.seen.lock());
        assert!(
            deliver.seen.lock().is_empty(),
            "a settled class is already answered: {:?}",
            deliver.seen.lock(),
        );
    }

    /// **A settled class still runs its escalating due on the firing pass.**
    /// The escalation text lands and, because the firing pass initiated the
    /// direct ask, the settled skip does not suppress the thread nudge.
    #[test]
    fn a_settled_class_ask_runs_its_escalating_due_on_the_firing_pass() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = user_ask_wait(
            "t-1",
            thread.clone(),
            Some(deadline(500, DefaultIfIgnored::Escalate)),
            None,
            None,
        );
        row.request = Some(forge_primitives::tasks::Request {
            kind: forge_primitives::tasks::AskKind::Teaching,
            question: "how should a flaky check retry?".to_owned(),
            options: Vec::new(),
            class: Some("ci-flake".to_owned()),
            answer: None,
        });
        ws.seed_test_task(row);
        ws.settle_policy(PROJECT, "ci-flake", "never retry a flake twice", &TaskId::from("t-1"))
            .expect("the policy note lands");
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 2, "{:?}", deliver.seen.lock());
        let seen = deliver.seen.lock();
        assert!(
            seen.iter().any(|(slot, text)| *slot == orchestrator()
                && text.contains("default is escalate")),
            "the escalation text reaches the orchestrator: {seen:?}",
        );
        assert!(
            seen.iter().any(|(slot, text)| *slot == thread
                && text.contains("is past its waiting period")
                && text.contains("Put the question to the user directly with `AskUserQuestion`")
                && text.contains("record the answer on the row yourself with `tasks__answer`")),
            "the settled skip does not suppress the firing pass's thread nudge: {seen:?}",
        );
    }

    /// **A later forgotten acknowledgement after a past-due nudge is a fresh
    /// claim.** The reach-out identity carries the trigger and the
    /// acknowledgement stamp, so the thread is nudged again once the
    /// acknowledgement is forgotten.
    #[test]
    fn a_forgotten_acknowledgement_after_a_past_due_nudge_is_nudged_again() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        orchestrator_in_turn(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _trx = ws.install_testing_stub(&thread);
        let mut row = user_ask_wait("t-1", thread.clone(), None, None, None);
        let mut due = deadline(500, DefaultIfIgnored::Escalate);
        due.ran_at = Some(epoch(0));
        row.waiting_on.as_mut().expect("a wait").due = Some(due);
        ws.seed_test_task(row);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let thread_nudges = |deliver: &Recording| {
            deliver.seen.lock().iter().filter(|(slot, _)| *slot == thread).count()
        };
        assert_eq!(thread_nudges(&deliver), 1, "the past-due nudge reached the thread");

        // The person acknowledges the ask after the nudge, then forgets it.
        ws.with_tasks_mut(|tasks| {
            if let Some(existing) = tasks.iter_mut().find(|task| task.id.as_str() == "t-1")
                && let Some(wait) = existing.waiting_on.as_mut()
            {
                wait.acknowledged_at = Some(epoch(1_000));
            }
        });
        assert_eq!(
            pass(&ws, &deliver, 1_000 + 4 * 3_600 + 1),
            2,
            "the forgetting lands and the thread is nudged again: {:?}",
            deliver.seen.lock(),
        );
        assert_eq!(thread_nudges(&deliver), 2, "the later forgotten ack is a fresh delivery");
    }

    /// **A sub-second acknowledgement is still named once.** The store keeps
    /// the stamp to whole seconds, so the row's `acknowledged_at` is
    /// truncated before it is compared - otherwise the stored and live
    /// values never match and the nudge repeats every pass.
    #[test]
    fn a_sub_second_acknowledgement_is_named_once() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(ask(
            "t-1",
            forge_primitives::tasks::AskKind::Decision,
            None,
            Some(epoch(0) + Duration::from_millis(500)),
            None,
        ));
        let deliver = Recording::default();

        assert_eq!(
            pass(&ws, &deliver, 4 * 3_600 + 1),
            2,
            "the forgetting lands, and the drive names the wait",
        );
        assert_eq!(pass(&ws, &deliver, 4 * 3_600 + 60), 0, "and not every pass");
    }

    /// A deliver that finds no session behind the orchestrator, watching what it was
    /// asked to send.
    #[derive(Default)]
    struct Offline {
        attempts: Mutex<Vec<(SessionSlot, String)>>,
    }

    impl Deliver for Offline {
        fn to_seat(&self, slot: &SessionSlot, text: &str) -> Delivery {
            self.attempts.lock().push((slot.clone(), text.to_owned()));
            Delivery::NoSession("no session behind the orchestrator".to_owned())
        }
    }

    /// **A default that reached no session is not spent**: the orchestrator hears
    /// the escalation on the next pass, when it has one, rather than the
    /// deadline being marked run against an empty room.
    #[test]
    fn an_escalation_with_no_live_session_is_not_spent() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(ask(
            "t-1",
            forge_primitives::tasks::AskKind::Decision,
            Some(deadline(500, DefaultIfIgnored::Escalate)),
            None,
            None,
        ));
        let offline = Offline::default();
        assert_eq!(pass(&ws, &offline, 1_000), 0, "nothing was delivered");
        let due = ws.tasks_for_project(PROJECT)[0]
            .waiting_on
            .as_ref()
            .and_then(|wait| wait.due)
            .expect("a deadline");
        assert!(due.ran_at.is_none(), "the escalation is still owed");

        let _rx = live_orchestrator(&ws);
        let deliver = Recording::default();
        assert_eq!(pass(&ws, &deliver, 1_060), 2, "the next pass says it, and names the wait");
    }

    /// A delivery whose seat is swapping its occupant: the words are held
    /// for the successor, which the seat accepts.
    #[derive(Default)]
    struct HeldDouble {
        seen: Mutex<Vec<(SessionSlot, String)>>,
    }

    impl Deliver for HeldDouble {
        fn to_seat(&self, slot: &SessionSlot, text: &str) -> Delivery {
            self.seen.lock().push((slot.clone(), text.to_owned()));
            Delivery::Held
        }
    }

    /// **A held escalation is spent like a delivered one.** The orchestrator's seat
    /// was swapping its occupant and held the words for the successor that
    /// runs them; a caller that reads Held as a failure re-sends the
    /// escalation on every tick.
    #[test]
    fn an_escalation_held_for_a_swap_is_spent_once() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(ask(
            "t-1",
            forge_primitives::tasks::AskKind::Decision,
            Some(deadline(500, DefaultIfIgnored::Escalate)),
            None,
            None,
        ));
        let deliver = HeldDouble::default();

        assert_eq!(
            pass(&ws, &deliver, 1_000),
            2,
            "the held words are accepted, and the wait named",
        );
        let due = ws.tasks_for_project(PROJECT)[0]
            .waiting_on
            .as_ref()
            .and_then(|wait| wait.due)
            .expect("a deadline");
        assert_eq!(due.ran_at, Some(epoch(1_000)), "the escalation's run is recorded");
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "and every tick does not re-send it");
        assert_eq!(
            deliver.seen.lock().len(),
            2,
            "the escalation held once, and the wait named once",
        );
    }

    /// A held reask moves the ask's own clock exactly as a delivered one:
    /// the deadline is re-armed rather than left due for a re-send.
    #[test]
    fn a_reask_held_for_a_swap_is_rearmed() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(ask(
            "t-1",
            forge_primitives::tasks::AskKind::Clarification,
            Some(deadline(500, DefaultIfIgnored::Reask)),
            None,
            None,
        ));
        let deliver = HeldDouble::default();

        assert_eq!(
            pass(&ws, &deliver, 1_000),
            2,
            "the held words are accepted, and the wait named",
        );
        let due = ws.tasks_for_project(PROJECT)[0]
            .waiting_on
            .as_ref()
            .and_then(|wait| wait.due)
            .expect("a deadline");
        assert!(due.at > epoch(1_000), "re-armed ahead of now");
        assert_eq!(due.ran_at, None, "and armed again");
    }

    /// A held forgetting nudge is named once: the acknowledgement is marked
    /// against the held message so the next pass stays quiet.
    #[test]
    fn a_forgotten_acknowledgement_held_for_a_swap_is_named_once() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(ask(
            "t-1",
            forge_primitives::tasks::AskKind::Decision,
            None,
            Some(epoch(0)),
            None,
        ));
        let deliver = HeldDouble::default();

        assert_eq!(
            pass(&ws, &deliver, 4 * 3_600 + 1),
            2,
            "the held words are accepted, and the wait named",
        );
        assert_eq!(pass(&ws, &deliver, 4 * 3_600 + 60), 0, "and not every pass");
        assert_eq!(
            deliver.seen.lock().len(),
            2,
            "the forgetting held once, and the wait named once",
        );
    }

    /// **A held nudge marks the clock.** The orchestrator's seat took the words for
    /// its successor, so the claim is on its record and the next tick sends
    /// nothing.
    #[test]
    fn a_nudge_held_for_a_swap_marks_the_clock() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(task("t-1", TaskStatus::InProgress, Some(orchestrator())));
        let deliver = HeldDouble::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1);
        assert_eq!(deliver.seen.lock().len(), 1);
        assert_eq!(pass(&ws, &deliver, 1_060), 0, "the same claim is on the orchestrator's record");
        assert_eq!(deliver.seen.lock().len(), 1, "so nothing was sent again");
    }

    /// A reask default is re-armed only once its message reached the orchestrator: an
    /// offline pass leaves the deadline due, so the reask is not moved a
    /// period into the future against nobody.
    #[test]
    fn a_reask_with_no_live_session_is_not_rearmed() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        ws.seed_test_task(ask(
            "t-1",
            forge_primitives::tasks::AskKind::Clarification,
            Some(deadline(500, DefaultIfIgnored::Reask)),
            None,
            None,
        ));
        let offline = Offline::default();
        assert_eq!(pass(&ws, &offline, 1_000), 0, "nothing was delivered");
        let due = ws.tasks_for_project(PROJECT)[0]
            .waiting_on
            .as_ref()
            .and_then(|wait| wait.due)
            .expect("a deadline");
        assert_eq!(due.at, epoch(500), "the deadline is where it was");
        assert!(due.ran_at.is_none(), "and still owed");

        let _rx = live_orchestrator(&ws);
        let deliver = Recording::default();
        assert_eq!(pass(&ws, &deliver, 1_060), 2, "the next pass says it, and names the wait");
        let due = ws.tasks_for_project(PROJECT)[0]
            .waiting_on
            .as_ref()
            .and_then(|wait| wait.due)
            .expect("a deadline");
        assert!(due.at > epoch(1_060), "and re-armed ahead of now");
    }

    /// A row waiting on a set of rows, `on`.
    fn waiting_on_rows(
        ws: &Workspace,
        id: &str,
        owner: Option<SessionSlot>,
        on: &[&str],
        parked: bool,
    ) {
        let mut row = task(id, TaskStatus::Waiting, owner);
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
            since: None,
            raised_at: None,
        });
        ws.seed_test_task(row);
    }

    /// A dependency wait over a set drives each chaseable blocker: one pair
    /// per thread-owned blocker, one pair per live orchestrator-owned row,
    /// while a blocker whose chain ends on the user is named on the user's
    /// own account instead.
    #[test]
    fn a_multi_blocker_wait_drives_each_chaseable_blocker() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        for (id, label) in [("b-1", "w-1"), ("b-2", "w-2")] {
            live_thread(&ws, label);
            let slot = SessionSlot::thread("TestOrg", PROJECT, label);
            let _slot_rx = ws.install_testing_stub(&slot);
            ws.seed_test_task(task(id, TaskStatus::InProgress, Some(slot)));
        }
        ws.seed_test_task(task("o-1", TaskStatus::InProgress, Some(orchestrator())));
        ws.seed_test_task(task("o-2", TaskStatus::InProgress, Some(orchestrator())));
        waiting_on_user(&ws, "u-1", false, None);
        waiting_on_rows(&ws, "t-w", None, &["b-1", "b-2", "o-1", "o-2", "u-1"], false);

        let claims = ws.claims_on(&orchestrator(), epoch(1_000), &HashSet::new());
        let dependency_blockers: Vec<&str> =
            claims.waiting_on_dependency.iter().map(|wait| wait.blocker.as_str()).collect();
        assert_eq!(
            dependency_blockers,
            vec!["subject b-1", "subject b-2"],
            "one dependency claim per chaseable non-orchestrator blocker",
        );
        let orchestrator_blockers: Vec<&str> = claims
            .blocked_on_orchestrator
            .iter()
            .filter_map(|blocked| match blocked {
                BlockedOnOrchestrator::Row { blocker, .. } => Some(blocker.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            orchestrator_blockers,
            vec!["subject o-1", "subject o-2"],
            "one blocked-on-yours claim per live orchestrator-owned blocker",
        );
        assert!(
            !claims.blocked_on_orchestrator.iter().any(|blocked| matches!(
                blocked,
                BlockedOnOrchestrator::Row { blocker, .. } if blocker.contains("u-1")
            )),
            "the user-chained blocker is never the orchestrator's to end",
        );

        let deliver = Recording::default();
        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let text = &deliver.seen.lock()[0].1;
        assert!(
            text.contains(
                "1 row waiting on another row (\"subject t-w\" on \"subject b-1\", \
                 \"subject b-2\")"
            ),
            "both chaseable thread blockers are named on the one waiting row: {text}",
        );
        assert!(
            text.contains(
                "1 row(s) waiting on yours (\"subject t-w\" on \"subject o-1\", \
                 \"subject o-2\")"
            ),
            "both orchestrator-owned blockers are grouped on the one waiting row: {text}",
        );
        assert!(
            !text.contains("\"subject t-w\" on \"subject u-1\""),
            "the user-chained blocker is not named as a dependency or orchestrator row: {text}",
        );
    }

    /// A multi-blocker dependency row is named once with every blocker in
    /// its phrase, and the count is rows rather than pairs.
    #[test]
    fn a_multi_blocker_dependency_nudge_names_every_blocker_and_counts_one_row() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _thread_rx = ws.install_testing_stub(&thread);
        for id in ["b-1", "b-2", "b-3"] {
            ws.seed_test_task(task(id, TaskStatus::Completed, None));
        }
        waiting_on_rows(&ws, "t-w", Some(thread), &["b-1", "b-2", "b-3"], false);
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let text = &deliver.seen.lock()[0].1;
        assert!(
            text.contains(
                "1 row waiting on another row (\"subject t-w\" on \"subject b-1\", \
                 \"subject b-2\", \"subject b-3\" (held by w-1))"
            ),
            "every blocker is named and the row is counted once: {text}",
        );
        assert!(!text.contains("3 rows waiting on another row"), "{text}");
    }

    /// A dependency wait row on one blocker.
    fn same_subject_wait(
        id: &str,
        subject: &str,
        owner: Option<SessionSlot>,
        blocker: &str,
    ) -> Task {
        let mut row = task(id, TaskStatus::Waiting, owner);
        row.subject = subject.to_owned();
        row.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: None,
            on: vec![TaskId::from(blocker)],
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
        row
    }

    /// Two distinct waiting rows that share a subject and holder are two
    /// rows: the nudge names both and counts two, in the dependency list
    /// and in the blocked-on-yours list alike.
    #[test]
    fn two_waiting_rows_sharing_a_subject_are_counted_twice() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        live_thread(&ws, "w-1");
        let thread = SessionSlot::thread("TestOrg", PROJECT, "w-1");
        let _thread_rx = ws.install_testing_stub(&thread);
        for id in ["b-1", "b-2"] {
            ws.seed_test_task(task(id, TaskStatus::InProgress, None));
        }
        ws.seed_test_task(same_subject_wait("t-a", "fix tests", Some(thread.clone()), "b-1"));
        ws.seed_test_task(same_subject_wait("t-b", "fix tests", Some(thread), "b-2"));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let text = &deliver.seen.lock()[0].1;
        assert!(
            text.contains(
                "2 rows waiting on another row (\"fix tests\" on \"subject b-1\" (held by \
                 w-1), \"fix tests\" on \"subject b-2\" (held by w-1))"
            ),
            "two rows sharing a subject are two rows, each with its own blocker: {text}",
        );
        assert!(!text.contains("1 row waiting on another row"), "{text}");

        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        for id in ["o-1", "o-2"] {
            ws.seed_test_task(task(id, TaskStatus::InProgress, Some(orchestrator())));
        }
        ws.seed_test_task(same_subject_wait("t-a", "fix tests", None, "o-1"));
        ws.seed_test_task(same_subject_wait("t-b", "fix tests", None, "o-2"));
        let deliver = Recording::default();

        assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        let text = &deliver.seen.lock()[0].1;
        assert!(
            text.contains(
                "2 row(s) waiting on yours (\"fix tests\" on \"subject o-1\", \"fix tests\" on \
                 \"subject o-2\")"
            ),
            "two rows sharing a subject are two blocked-on-yours rows: {text}",
        );
        assert!(!text.contains("1 row(s) waiting on yours"), "{text}");
    }

    /// The claim identity stays byte-identical for one blocker and moves
    /// when a blocker is added or removed, so an unchanged single-blocker
    /// wait keeps its stamp and a changed set speaks again.
    #[test]
    fn dependency_claim_identity_holds_for_one_blocker_and_moves_with_the_set() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        ws.seed_test_task(task("b-1", TaskStatus::InProgress, None));
        ws.seed_test_task(task("b-2", TaskStatus::InProgress, None));
        waiting_on_rows(&ws, "t-w", None, &["b-1"], false);
        let only_dependencies = |identity: String| {
            identity
                .lines()
                .filter(|line| line.starts_with("waiting-dependency:"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let single = only_dependencies(
            ws.claims_on(&orchestrator(), epoch(1_000), &HashSet::new()).identity(),
        );
        assert_eq!(
            single, "waiting-dependency:subject t-w:subject b-1:None",
            "the single-blocker identity is the pre-upgrade string byte for byte",
        );
        assert_eq!(
            only_dependencies(
                ws.claims_on(&orchestrator(), epoch(2_000), &HashSet::new()).identity()
            ),
            single,
            "the same single-blocker wait keeps its identity across passes",
        );
        let dependency_wait = |blocker: &str| DependencyWait {
            waiting_id: TaskId::from("t-w"),
            waiting: "subject t-w".to_owned(),
            blocker: blocker.to_owned(),
            holder: None,
        };
        let grown = Claims {
            waiting_on_dependency: vec![
                dependency_wait("subject b-1"),
                dependency_wait("subject b-2"),
            ],
            ..Claims::default()
        };
        assert_ne!(grown.identity(), single, "adding a blocker moves the identity");
        assert!(
            grown.identity().contains("waiting-dependency:subject t-w:subject b-2:None"),
            "the added blocker is its own claim pair: {}",
            grown.identity(),
        );
        assert_eq!(
            Claims {
                waiting_on_dependency: vec![dependency_wait("subject b-1")],
                ..Claims::default()
            }
            .identity(),
            single,
            "removing the added blocker returns to the single-blocker identity",
        );
    }

    /// The `drive_nudged` debug record counts grouped waiting rows like the
    /// nudge text, not blocker pairs.
    #[test]
    fn a_single_row_multi_blocker_wait_logs_one_dependency_row() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        for id in ["b-1", "b-2"] {
            ws.seed_test_task(task(id, TaskStatus::InProgress, None));
        }
        waiting_on_rows(&ws, "t-w", None, &["b-1", "b-2"], false);
        let deliver = Recording::default();
        let caught = Caught::default();
        let subscriber = tracing_subscriber::layer::SubscriberExt::with(
            tracing_subscriber::Registry::default(),
            caught.clone(),
        );
        tracing::subscriber::with_default(subscriber, || {
            assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        });
        let nudged: Vec<_> = caught
            .0
            .lock()
            .expect("capture")
            .iter()
            .filter(|(level, target, fields)| {
                *level == tracing::Level::DEBUG
                    && target == "forge_workspace::drive"
                    && fields.contains("nudged a stopped orchestrator")
            })
            .cloned()
            .collect();
        assert_eq!(nudged.len(), 1, "one drive_nudged record: {nudged:?}");
        assert!(
            nudged[0].2.contains("waiting_on_dependency=1"),
            "the log counts the grouped row, not the blocker pairs: {}",
            nudged[0].2,
        );
    }

    /// The `drive_nudged` debug record counts grouped blocked-on-yours rows
    /// like the nudge text, not orchestrator blocker pairs.
    #[test]
    fn a_single_row_multi_orchestrator_blocker_wait_logs_one_blocked_row() {
        let dir = tempdir().expect("tempdir");
        let ws = fixture(dir.path());
        let _rx = live_orchestrator(&ws);
        for id in ["o-1", "o-2"] {
            ws.seed_test_task(task(id, TaskStatus::InProgress, Some(orchestrator())));
        }
        waiting_on_rows(&ws, "t-w", None, &["o-1", "o-2"], false);
        let deliver = Recording::default();
        let caught = Caught::default();
        let subscriber = tracing_subscriber::layer::SubscriberExt::with(
            tracing_subscriber::Registry::default(),
            caught.clone(),
        );
        tracing::subscriber::with_default(subscriber, || {
            assert_eq!(pass(&ws, &deliver, 1_000), 1, "{:?}", deliver.seen.lock());
        });
        let nudged: Vec<_> = caught
            .0
            .lock()
            .expect("capture")
            .iter()
            .filter(|(level, target, fields)| {
                *level == tracing::Level::DEBUG
                    && target == "forge_workspace::drive"
                    && fields.contains("nudged a stopped orchestrator")
            })
            .cloned()
            .collect();
        assert_eq!(nudged.len(), 1, "one drive_nudged record: {nudged:?}");
        assert!(
            nudged[0].2.contains("blocked_on_orchestrator=1"),
            "the log counts the grouped row, not the orchestrator blocker pairs: {}",
            nudged[0].2,
        );
    }
}
