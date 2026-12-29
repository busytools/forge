//! The task cluster on [`Workspace`]: the durable task store accessor
//! and its mutation helpers, a second `impl` block beside `crons.rs` so
//! every caller keeps its path.
//!
//! The core polices the moves here, so no caller can talk a row into an
//! impossible state: the verify gate lives in the transition into
//! completed, closing is completing a root, a claim is one atomic write,
//! a cancel of a row waiting on the user carries the reason it records,
//! and every status change lands in the history.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use forge_primitives::tasks::Verify;
use forge_primitives::tasks::{
    Answer, AnswerValue, AskKind, Attestation, By, ChaseRung, Deadline, DefaultIfIgnored,
    Disposition, Evidence, LinkKind, Request, ReservedBy, Task, TaskId, TaskStatus, TaskTransition,
    Waiting, WaitingKind,
};

use crate::SessionSlot;
use crate::protocol::RankMove;
use crate::protocol::SessionUpdate;
use crate::workspace::Workspace;

/// Why a claim was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ClaimError {
    /// No row carries the id.
    NotFound,
    /// The stated id matched more than one row, each named.
    Ambiguous(Vec<IdCandidate>),
    /// The row is held by a live seat, named.
    OwnedByLiveSeat(String),
    /// The row is reserved for the user: the sweep leaves it, and so does
    /// every caller's claim.
    Reserved,
    /// The row is not pending, so there is nothing to start.
    NotPending(TaskStatus),
    /// The row holds a wait: it is in play, not startable.
    Waiting,
    /// The caller read a version the row is no longer at: another writer
    /// got there first.
    VersionMismatch { expected: u64, current: u64 },
    /// The caller already has a row in progress.
    AlreadyWorking,
}

/// **An orchestrator wait is answered (or, for a hand-over wait, held), never
/// timed.** Both write doors - the wait tool and the update - refuse its timer
/// fields in one sentence, so a reword moves them together instead of drifting
/// apart.
pub(crate) const ORCHESTRATOR_WAIT_TIMER_REFUSAL: &str = "an orchestrator wait carries no `ask`, `due` or `default`: it is the orchestrator's to answer (or, for a hand-over wait, held to the cut's merge or close), not a timer's";
/// A dependency wait is ended by the rows it names, never by a deadline.
pub(crate) const DEPENDENCY_WAIT_TIMER_REFUSAL: &str =
    "a dependency wait carries no `due` or `default`: the tasks it names end it, not a timer";
/// A resource wait is ended by what it waits on, never by a deadline.
pub(crate) const RESOURCE_WAIT_TIMER_REFUSAL: &str =
    "a resource wait carries no `due` or `default`: what it waits on ends it, not a timer";
/// The most blockers a dependency wait may name: a wider set is refused and
/// pointed at one row that waits on the others, so one overdue wait cannot
/// fan out without bound.
pub(crate) const MAX_DEPENDENCY_BLOCKERS: usize = 16;

/// The status as a refusal spells it.
fn status_word(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Pending => "pending",
        TaskStatus::InProgress => "in progress",
        TaskStatus::Waiting => "waiting",
        TaskStatus::Completed => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Canceled => "canceled",
    }
}

/// The wait kind as a refusal spells it.
fn wait_kind_word(kind: WaitingKind) -> &'static str {
    match kind {
        WaitingKind::User => "user",
        WaitingKind::Dependency => "dependency",
        WaitingKind::Resource => "resource",
        WaitingKind::Orchestrator => "orchestrator",
    }
}

/// The refusal a non-dependency wait gets when it names blockers in `on`:
/// the tool, the facade and the engine all state it in one sentence.
pub(crate) fn blockers_need_a_dependency(kind: WaitingKind) -> String {
    format!(
        "a {} wait names no blockers in `on`: only a dependency wait names rows it waits on",
        wait_kind_word(kind)
    )
}

/// Why a move was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MoveError {
    /// Completing a root row while its children are open; cancel them
    /// first to abandon the epic. The children's own SUBJECTS ride it:
    /// "cancel them first" names nothing a reader can go and do.
    OpenChildren(Vec<String>),
    /// The caller does not own the row it is trying to wait.
    NotOwner,
    /// A seat other than the project orchestrator would change the owner of
    /// a row waiting on a user ask: the holder answers and records it, so a
    /// thread cannot take another's ask row; the orchestrator takes it with
    /// `owner: "orchestrator"` and then asks and records it.
    UserAskOwnerOrchestratorOnly,
    /// No row carries the id.
    NotFound,
    /// The stated id matched more than one row, each named.
    Ambiguous(Vec<IdCandidate>),
    /// The user's verdict landed on a row that is not waiting on their
    /// look.
    NotWaitingVerification,
    /// The user answered a row that is not waiting on a question.
    NotWaitingQuestion,
    /// A re-raise landed on a row that holds no wait on the person (or a
    /// stale verification park under no `verify: user` gate).
    RaiseNotUserWait,
    /// A re-raise landed on a wait the orchestrator parked by design.
    RaiseParkedWait,
    /// A re-raise landed on a wait the person snoozed, which stays quiet
    /// until the deferral passes.
    RaiseSnoozedWait,
    /// A re-raise came from a seat other than the project orchestrator.
    RaiseOrchestratorOnly,
    /// A completion landed on a row waiting on the user's own look: the
    /// look is what completes it.
    WaitingOnLook,
    /// A completion landed on a row already waiting on something else
    /// while the row's own completion waits on the user: the gate would
    /// trade the wait it holds for a look park and leave the status
    /// reading `waiting`, so the move is refused by name instead. The
    /// wait's own words ride it.
    CompletingWhileWaiting(String),
    /// A patch would clear the look gate a row is bound by: the user's
    /// own approve is what clears it.
    ClearingLookGate,
    /// A cancel landed on a row waiting on the user without the reason
    /// the withdraw records: the ask leaves with its why on the row,
    /// never silently.
    WithdrawNeedsReason,
    /// A delete would remove a row waiting on the user: the ask is what is
    /// pending, not the row's life, and the board's answer or approve is
    /// what settles it. The row's SUBJECT rides it so the refusal says
    /// which ask.
    DeletingLook(String),
    /// Closing a ROOT row would archive a row waiting on the user: removal
    /// by close is not a way to settle it either. The row's SUBJECT rides
    /// it, as the delete's does.
    ClosingLook(String),
    /// A delete would remove a row whose decision was answered: the record
    /// of what was asked and what was chosen is the only copy, and removal
    /// is not a way to erase it. The row's SUBJECT rides it.
    DeletingDecision(String),
    /// An attestation came from a session that is not the project's orchestrator:
    /// only the orchestrator may stand behind the user's recorded approval.
    AttestOrchestratorOnly,
    /// An attestation stated no quoted approval, so there is nothing to
    /// stand behind.
    AttestNeedsEvidence,
    /// A reopen named a row carrying no orchestrator attestation: there is no
    /// attested look to strike.
    NotAttested,
    /// A completion claim carries no evidence at all: absence is never
    /// success, so there is nothing for forge to check.
    EvidenceMissing,
    /// The same absence on a move no session authored - the board's own
    /// drag or a system pass. There is no session and no tool catalogue
    /// behind it, so the refusal names the row's owner to move it with a
    /// claim instead of talking about a catalogue to restart. The label
    /// is the owner's, absent when the row has none.
    EvidenceMissingBoard(Option<String>),
    /// The move carried an `evidence` object that named no claim: no
    /// commit and no path, so there is nothing for the gate to read. The
    /// block arrived, which is why this is its own refusal rather than
    /// the missing one.
    EvidenceClaimless,
    /// The same absence on the project orchestrator's own move. The refusal names
    /// `orchestrator_verified`, shows the exact object the call must carry, and
    /// scopes the stale-catalogue case to a resumed session whose
    /// catalogue predates the field (#3194: a fresh session always
    /// carries it, and the refusal used to say otherwise).
    EvidenceMissingOrchestrator,
    /// The same claimless object on the project orchestrator's own move; the
    /// block names none of the three claim forms, `orchestrator_verified`
    /// included.
    EvidenceClaimlessOrchestrator,
    /// The evidence names an artifact the repository it names does not
    /// hold, or the check could not run. The reason is the check's own.
    EvidenceUnverified(String),
    /// A completion moved by the project's own orchestrator failed the artifact
    /// check. The claim arrived, so no stale-catalogue hint applies - the
    /// refusal names `evidence.repo` and `orchestrator_verified` and leads with the
    /// the check's own reason.
    EvidenceUnverifiedOrchestrator(String),
    /// A row whose claim is the project orchestrator's verification was moved by
    /// a session that is not the project's orchestrator: only the orchestrator may
    /// complete it, or the user's own approve.
    OrchestratorVerificationOnly,
    /// A seat that is not the project's orchestrator would change an evidence
    /// block carrying the orchestrator's verification: only the orchestrator restates
    /// that claim, and the rule rides the one commit path so no door can
    /// replace it.
    OrchestratorVerificationRestate,
    /// An update named a version the row is not at: another writer got
    /// there first, and the caller is reading a stale record.
    VersionMismatch { expected: u64, current: u64 },
    /// A decision answer named a choice the row's options do not carry.
    NotAnOption(String),
    /// The answer's shape does not fit the ask's kind: a clarification
    /// takes text, an exception a disposition, a teaching its lesson. The
    /// kind's need rides it.
    AnswerShape(String),
    /// The ask's class is already settled by a project policy note. The
    /// class and the note's text ride it.
    PolicySettled { class: String, text: String },
    /// A wait was stated on the user with nothing to answer and no look to
    /// give: neither an ask nor a verification park, it would draw as a
    /// card with no door. Every park on the user is one or the other.
    BareUserWait,
    /// A status-only move into `waiting` states no wait: the approve and
    /// the answer both refuse a waiting row until one is stated, while an
    /// edit or owner write lands and the owner states the wait with
    /// `tasks__wait`. On a row bound `verify: user` and holding no wait
    /// the move mints the look park instead, and one that still holds its
    /// wait is revived with it; this refusal is the rows without the gate
    /// and holding no wait moving into waiting.
    DoorlessWait,
    /// A teaching's policy note could not be stored, so the answer was not
    /// recorded: a success that leaves the lesson on nothing is not one.
    /// The class rides it.
    PolicyWriteFailed(String),
    /// The archive could not be read, so the row it was asked about is
    /// unknown rather than absent. The read's own error rides it.
    ArchiveUnreadable(String),
    /// An orchestrator wait's question is longer than one screen can carry. Its
    /// length rides it, as a request's own bound does.
    OrchestratorWaitQuestionTooLong(usize),
    /// A question was attached to a wait that is not the orchestrator's: only an
    /// orchestrator wait carries its ask as data.
    QuestionNeedsAnOrchestratorWait,
    /// A stated deadline landed on a row holding no wait: a `due` and
    /// `default` ride a wait, and the drive would never run this one.
    TimerWithoutWait,
    /// A stated deadline landed on an orchestrator wait, which the orchestrator answers, or
    /// holds for a hand-over wait.
    TimerOnOrchestratorWait,
    /// A stated deadline landed on a dependency wait, which the row it
    /// names ends.
    TimerOnDependencyWait,
    /// A stated deadline landed on a resource wait, which what it waits
    /// on ends.
    TimerOnResourceWait,
    /// A stated deadline landed on a wait naming no kind, which the drive
    /// cannot time.
    TimerOnKindlessWait,
    /// A stated deadline landed on a parked wait, which keeps its minted
    /// due: a parked user ask is left alone within the waiting period and
    /// initiates past it, while a parked look stays exempt past its due
    /// and never runs a default; an unparked look's due default still runs
    /// (`escalate`/`reask` send the orchestrator a message and spend or
    /// re-arm the deadline; `expire` cancels the row) but the look never
    /// becomes a due-initiated direct ask and keeps its own approve/send-back
    /// path; a snoozed look is not named in the drive's nudge and no thread
    /// is nudged for it while its snooze holds.
    TimerOnParkedWait,
    /// A stated deadline landed on a write that does not keep the row's
    /// wait: the gate keys on the patch's stated status, and a completion
    /// that parks on the user's look replaces the wait, so a timer stated
    /// beside either cannot ride it.
    TimerOffWait,
    /// A dependency wait named no blocker: an all-of join over nothing has
    /// nothing to end and would never release.
    DependencyNeedsBlockers,
    /// A non-dependency wait named a blocker: only a dependency wait names
    /// rows in `on`.
    BlockersNeedADependency(WaitingKind),
    /// A dependency wait named the row itself as a blocker.
    DependencyWaitOnItself(TaskId),
    /// A dependency wait would close a cycle through stored dependency
    /// edges; the path starts and ends at the waiting row.
    DependencyCycle(Vec<TaskId>),
    /// A dependency wait named a blocker that has already ended: it cannot
    /// end again, so the row would wait forever.
    BlockerEnded { id: TaskId, status: TaskStatus },
    /// A dependency blocker id named no row in the project.
    BlockerNotFound(TaskId),
    /// A dependency wait named more blockers than the bounded set allows.
    TooManyBlockers { count: usize, max: usize },
}

/// How long a terminal tree stays in the live set before the retention
/// archives it. The bulk board hides terminal rows at once; this window is
/// only how long the row stays in the live set and its store, so a
/// just-finished row can be read, linked or reopened without a restore
/// first. A tree under a live epic waits for the epic, which closes it.
pub(crate) const RETENTION_SECS: u64 = 24 * 3_600;

/// How long a connector's check of a link stays fresh. The sweep refreshes
/// the stale ones, and a completion that rests on an older or failed check
/// is refused - a cached verdict is evidence only while it is current.
pub(crate) const CONNECTOR_REFRESH_SECS: u64 = 300;

/// The deadline a wait on the person carries when its asker names none:
/// **every item carries one**, and its named default is escalate - never
/// approve, because consent by inattention is not consent.
pub(crate) const USER_WAIT_DEADLINE_SECS: u64 = 24 * 3_600;

/// The bound on the question a wait carries - an ask on the person's, or
/// an orchestrator wait's - so the ask reads in one screen.
pub(crate) const MAX_QUESTION: usize = 280;

/// The deadline every wait on the person is minted with when the asker
/// names none. Its default is escalate: past due it tells the orchestrator
/// the ask went unanswered and initiates the holding seat's direct ask.
pub(crate) fn default_user_deadline(at: SystemTime) -> Deadline {
    Deadline {
        at: at + Duration::from_secs(USER_WAIT_DEADLINE_SECS),
        default: DefaultIfIgnored::Escalate,
        ran_at: None,
        period_secs: Some(USER_WAIT_DEADLINE_SECS),
    }
}

/// The look park a row bound `verify: user` lands: a completion's gate
/// parks it, a move of that row into `waiting` mints it, a reopen
/// re-arms it, and a row can be created on it. One shape for every door,
/// so the park the approve expects cannot drift between them (#3260).
pub(crate) fn look_park(at: SystemTime) -> Waiting {
    Waiting {
        kind: Some(WaitingKind::User),
        detail: None,
        on: Vec::new(),
        verification: true,
        parked: false,
        replan: false,
        question: None,
        due: Some(default_user_deadline(at)),
        acknowledged_at: None,
        snoozed: None,
        expired_at: None,
        since: Some(at),
        raised_at: None,
    }
}

/// Whether a row is parked on the user's own look - the verification wait
/// the gate lands a user-bound completion on. The completion guard reads
/// it: only the user's approve completes such a row. A row merely BOUND
/// by the gate, never parked on it, is work the caller may abandon.
///
/// The park belongs to the row's OWN gate (#2423): a verification wait a
/// row left behind while its gate was inherited from the epic stops
/// counting, so a seat can complete it rather than being refused by a
/// look nobody owes.
pub(crate) fn parked_on_look(task: &Task) -> bool {
    task.verify == Some(Verify::User)
        && task.waiting_on.as_ref().is_some_and(|wait| wait.verification)
}

/// Whether `by` is the project's own orchestrator seat: the one seat that may
/// stand behind an artifact the mechanical check cannot reach. Project
/// names are unique across orgs - `forge.toml` keys a project by the
/// name - so the name is the whole comparison. An orchestrator of another
/// project is not this project's orchestrator.
fn moved_by_orchestrator(by: &By, project_name: &str) -> bool {
    matches!(by, By::Seat(slot) if slot.is_orchestrator() && slot.project() == project_name)
}

/// Whether an evidence block carries the project orchestrator's verification,
/// read through the one seam that defines a blank quote as no claim.
fn carries_orchestrator_verification(evidence: Option<&Evidence>) -> bool {
    forge_primitives::tasks::orchestrator_verification(
        evidence.and_then(|evidence| evidence.orchestrator_verified.as_deref()),
    )
    .is_some()
}

/// Whether a row presents as waiting on the user: an ask on the user or a
/// verification park. The removal guards and the withdraw door read this
/// set - an ask on the user leaves by the user's own answer or approve,
/// or by a reasoned withdraw. The fleet count and the chase's user nudge
/// derive the same set from the stored fields.
///
/// A verification park is the user's only when the row carries its own
/// gate (#2423): the gate is minted on the row, never inherited from its
/// epic, so a park an inherited gate left behind is not an ask on the
/// user and a seat may move the row.
///
/// A dependency, resource or orchestrator wait is not this set's, however the rows
/// around it are gated: the wait is on the task, the outside world or the
/// orchestrator, not the user, and
/// `verify: user` gates a row's own completion rather than its wait. A
/// target that parks on the look has not ended, so the chain keeps
/// waiting, but the waiting row stays the caller's to move or remove
/// (#2415).
pub(crate) fn parked_on_user(task: &Task) -> bool {
    let Some(wait) = task.waiting_on.as_ref() else { return false };
    if wait.verification {
        return task.verify == Some(Verify::User);
    }
    wait.kind == Some(WaitingKind::User)
}

/// Whether `task`'s wait is a `kind: orchestrator` wait, in either shape: an
/// answer wait that states a question, or a questionless hand-over wait held
/// to its cut's merge or close. An orchestrator wait names no row; the chain
/// classification reads this, while the drive's direct claim and the chase's
/// orchestrator rung split the set through [`orchestrator_answer_wait`] and
/// [`orchestrator_hand_over_wait`], and each adds the orchestrator's own
/// `parked` deferral.
pub(crate) fn parked_on_orchestrator(task: &Task) -> bool {
    task.waiting_on.as_ref().is_some_and(|wait| wait.kind == Some(WaitingKind::Orchestrator))
}

/// Whether `task`'s wait is an orchestrator wait that states a question: the
/// answer shape, where the row waits for the orchestrator's reply. The drive's
/// direct claim and the chase's orchestrator rung render this as an answer.
pub(crate) fn orchestrator_answer_wait(task: &Task) -> bool {
    task.waiting_on.as_ref().is_some_and(|wait| {
        wait.kind == Some(WaitingKind::Orchestrator) && orchestrator_wait_asks(wait)
    })
}

/// Whether `task`'s wait is a questionless orchestrator wait: the hand-over
/// shape, a cut in the orchestrator's custody and held to its merge or close.
/// It is custody, not a question, so the drive and the chase never render it
/// as an answer claim.
pub(crate) fn orchestrator_hand_over_wait(task: &Task) -> bool {
    task.waiting_on.as_ref().is_some_and(|wait| {
        wait.kind == Some(WaitingKind::Orchestrator) && !orchestrator_wait_asks(wait)
    })
}

/// Whether an orchestrator wait states a question at all. Blank words read as
/// no question, the same reading [`orchestrator_question`] renders.
fn orchestrator_wait_asks(wait: &Waiting) -> bool {
    wait.question.as_deref().is_some_and(|question| !question.trim().is_empty())
}

/// An orchestrator wait's ask as a nudge renders it: the question, trimmed, or the
/// absence both the drive and the chase name the same way. A questionless
/// orchestrator wait is the hand-over shape, held to the cut's merge or
/// close, so a missing ask must read as missing, never as an empty quote.
pub(crate) fn orchestrator_question(wait: &Waiting) -> String {
    wait.question
        .as_deref()
        .map(str::trim)
        .filter(|question| !question.is_empty())
        .unwrap_or("no question stated")
        .to_owned()
}

/// Whether `task`'s wait chain ends at a wait on the user. A dependency
/// wait is followed through every blocker in `waiting.on`, however deep,
/// and the chain ends on the user when one of its rows is a wait on the
/// user - parked or not, because a deferral is still the user's to
/// answer. A row that is not waiting ends that branch without one, and so
/// does a cycle, a missing row, or a wait of another kind.
///
/// The drive's blocked-on-orchestrator claim and the chase's dependency rung both
/// read this: an agent is never sent to end something only the person can
/// end, and the claim's chain is the whole reason.
pub(crate) fn chain_waits_on_user<'a>(
    task: &'a Task,
    find: impl Fn(&TaskId) -> Option<&'a Task>,
) -> bool {
    chain_ends_on(task, find, parked_on_user)
}

/// Whether `task`'s dependency chain ends at a wait the project orchestrator
/// answers. Mirrors [`chain_waits_on_user`]: the chase's dependency rung
/// must not send a thread to end a row only the orchestrator can release.
pub(crate) fn chain_waits_on_orchestrator<'a>(
    task: &'a Task,
    find: impl Fn(&TaskId) -> Option<&'a Task>,
) -> bool {
    chain_ends_on(task, find, parked_on_orchestrator)
}

/// The walk both predicates share: follow every blocker in a dependency
/// set, iterative over a visited set, until a row `ends` names ends one
/// branch. A row that is not waiting stops it without one, and so do a
/// cycle, a missing row, a terminal row or a wait of another kind.
fn chain_ends_on<'a>(
    task: &'a Task,
    find: impl Fn(&TaskId) -> Option<&'a Task>,
    ends: impl Fn(&Task) -> bool,
) -> bool {
    let mut stack: Vec<&'a Task> = vec![task];
    let mut seen: HashSet<&TaskId> = HashSet::new();
    while let Some(current) = stack.pop() {
        if current.status != TaskStatus::Waiting {
            continue;
        }
        if ends(current) {
            return true;
        }
        if !seen.insert(&current.id) {
            continue;
        }
        let Some(wait) = current.waiting_on.as_ref() else { continue };
        if wait.kind != Some(WaitingKind::Dependency) {
            continue;
        }
        for id in &wait.on {
            if let Some(next) = find(id) {
                stack.push(next);
            }
        }
    }
    false
}

/// The words a refusal names a wait by: its kind, and the task or tasks it
/// waits on when the wait names any.
fn wait_words(wait: Option<&Waiting>) -> String {
    let Some(wait) = wait else { return "a wait".to_owned() };
    let what = match wait.kind {
        Some(WaitingKind::User) => "a question for the user",
        Some(WaitingKind::Orchestrator) => "a question for the orchestrator",
        Some(WaitingKind::Dependency) => "a dependency",
        Some(WaitingKind::Resource) => "a resource",
        None => "a wait",
    };
    match wait.on.as_slice() {
        [] => what.to_owned(),
        [id] => format!("{what} on {}", id.as_str()),
        ids => {
            format!("{what} on {}", ids.iter().map(TaskId::as_str).collect::<Vec<_>>().join(", "))
        }
    }
}

/// The dependency path from `from` to `target` through stored blocker
/// edges, or `None`. Iterative, visited-set bounded by the project's rows;
/// one predecessor map per search rebuilds the path once a target is
/// reached, so no path vector is cloned per edge.
fn dependency_path_from(
    tasks: &[Task],
    by_id: &HashMap<&TaskId, usize>,
    from: &TaskId,
    target: &TaskId,
) -> Option<Vec<TaskId>> {
    let mut stack: Vec<TaskId> = vec![from.clone()];
    let mut seen: HashSet<TaskId> = HashSet::new();
    let mut parent: HashMap<TaskId, TaskId> = HashMap::new();
    while let Some(current) = stack.pop() {
        if current == *target {
            let mut path = vec![current.clone()];
            let mut cursor = current;
            while let Some(previous) = parent.get(&cursor).cloned() {
                path.push(previous.clone());
                cursor = previous;
            }
            path.reverse();
            return Some(path);
        }
        if !seen.insert(current.clone()) {
            continue;
        }
        let Some(&task_index) = by_id.get(&current) else { continue };
        let task = &tasks[task_index];
        if task.status != TaskStatus::Waiting {
            continue;
        }
        let Some(wait) = task.waiting_on.as_ref() else { continue };
        if wait.kind != Some(WaitingKind::Dependency) {
            continue;
        }
        for next in wait.on.iter().rev() {
            if !seen.contains(next) && !parent.contains_key(next) {
                parent.insert(next.clone(), current.clone());
                stack.push(next.clone());
            }
        }
    }
    None
}

/// Whether the person's deferral still holds: until its time passes, or -
/// for an activity snooze - until the row moves.
pub(crate) fn snooze_active(wait: &Waiting, updated_at: SystemTime, now: SystemTime) -> bool {
    let Some(snooze) = wait.snoozed.as_ref() else { return false };
    match snooze.until {
        forge_primitives::tasks::SnoozeUntil::At(until) => now < until,
        forge_primitives::tasks::SnoozeUntil::Activity => updated_at <= snooze.since,
    }
}

/// What an ask of `kind` needs back, as a refusal states it.
fn answer_shape_need(kind: AskKind) -> String {
    match kind {
        AskKind::Decision => {
            "a decision takes `choice`: one of the options the row asks about".to_owned()
        }
        AskKind::Clarification => {
            "a clarification takes `text`: the fact the ask needs, in the person's words".to_owned()
        }
        AskKind::Exception => format!(
            "an exception takes `disposition`: one of {}",
            Disposition::ALL.map(Disposition::as_str).join(", "),
        ),
        AskKind::Teaching => {
            "a teaching takes `text`: the lesson, which becomes the project's policy note for \
             its class"
                .to_owned()
        }
    }
}

/// An answer value as one line, for a legacy row's detail fallback.
fn value_words(value: &AnswerValue) -> String {
    match value {
        AnswerValue::Choice(choice) => choice.clone(),
        AnswerValue::Text(text) => text.clone(),
        AnswerValue::Disposition(disposition) => disposition.as_str().to_owned(),
    }
}

/// Append the user's words to a row's detail, keeping what was there. A
/// blank append writes nothing - an empty detail is no detail, and a
/// `Some("")` left by a wordless send-back would read as an empty ask.
fn append_words(task: &mut Task, words: &str) {
    let words = words.trim();
    if words.is_empty() {
        return;
    }
    let prior = task.detail.take().unwrap_or_default();
    task.detail =
        Some(if prior.trim().is_empty() { words.to_owned() } else { format!("{prior}\n{words}") });
}

/// One connector read folded onto a link's stored check: the new check and
/// whether the answer differs from the last one. **A read that found the
/// same state, head, CI verdict and problem again moves `at` only** - the
/// check stays fresh, while the row's version and `changed_at` move only
/// for news. Otherwise every live agent's versioned write would be refused
/// every five minutes for a read that discovered nothing, and the chase's
/// new-input signal would re-fire on a steady connector.
fn merge_check(
    prior: Option<&forge_primitives::tasks::LinkCheck>,
    checked: &crate::env::git_diff::PullRequestState,
    now: SystemTime,
) -> (forge_primitives::tasks::LinkCheck, bool) {
    let same = prior.is_some_and(|old| {
        old.state == checked.state
            && old.head == checked.head
            && old.ci == checked.ci
            && old.problem == checked.problem
    });
    (
        forge_primitives::tasks::LinkCheck {
            at: now,
            changed_at: if same { prior.and_then(|old| old.changed_at) } else { Some(now) },
            state: checked.state.clone(),
            head: checked.head.clone(),
            ci: checked.ci.clone(),
            problem: checked.problem.clone(),
        },
        !same,
    )
}

impl std::fmt::Display for ClaimError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(f, "no such row"),
            Self::Ambiguous(candidates) => write!(f, "{}", ambiguous_words(candidates)),
            Self::OwnedByLiveSeat(label) => write!(f, "{label} holds this row"),
            Self::Reserved => write!(
                f,
                "this row is reserved for the user; it is their pick to start, not a claimable row"
            ),
            Self::NotPending(status) => {
                write!(f, "this row is {}; only a pending row can be claimed", status_word(*status))
            }
            Self::Waiting => write!(
                f,
                "this row is waiting on something; move it off waiting before claiming it"
            ),
            Self::VersionMismatch { expected, current } => write!(
                f,
                "the row moved since you read it: you named version {expected}, the row is at \
                 {current}"
            ),
            Self::AlreadyWorking => write!(f, "you already have a row in progress"),
        }
    }
}

impl std::fmt::Display for MoveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OpenChildren(open) => {
                // The first few by name, the rest counted: an epic with thirty
                // open children is one line on the board's service line, and a
                // thirty-subject sentence is not a sentence a reader reads.
                let named = open.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
                let rest = open.len().saturating_sub(3);
                let more = if rest == 0 { String::new() } else { format!(" and {rest} more") };
                if open.len() == 1 {
                    write!(
                        f,
                        "1 child is still open ({named}); cancel it first to abandon the epic"
                    )
                } else {
                    write!(
                        f,
                        "{} children are still open ({named}{more}); cancel them first to abandon the epic",
                        open.len()
                    )
                }
            }
            Self::NotOwner => write!(f, "you do not own this row"),
            Self::UserAskOwnerOrchestratorOnly => write!(
                f,
                "only the project orchestrator may change the owner of a row waiting on a user \
                 ask - it may take the row over with `owner: \"orchestrator\"` or reassign it; \
                 the row's holder asks the user directly and records the answer"
            ),
            Self::NotFound => write!(f, "no such row"),
            Self::Ambiguous(candidates) => write!(f, "{}", ambiguous_words(candidates)),
            Self::NotWaitingVerification => write!(f, "this row is not waiting on your look"),
            Self::NotWaitingQuestion => write!(f, "this row is not waiting on a question"),
            Self::RaiseNotUserWait => write!(
                f,
                "only a row waiting on the user can be re-raised: this row holds no wait on the \
                 person"
            ),
            Self::RaiseParkedWait => write!(
                f,
                "the wait is parked by the orchestrator's recorded deferral, which this verb \
                 does not re-raise; a parked user ask stays exempt only until its `due` \
                 passes, never past it, and a parked look stays exempt past its due and \
                 never runs a default; an unparked look's due default still runs \
                 (`escalate`/`reask` send the orchestrator a message and spend or re-arm the \
                 deadline; `expire` cancels the row) but the look never becomes a \
                 due-initiated direct ask and keeps its own approve/send-back path; a snoozed \
                 look is not named in the drive's nudge and no thread is nudged for it while \
                 its snooze holds"
            ),
            Self::RaiseSnoozedWait => write!(
                f,
                "the person snoozed this wait: it is not re-raised while the snooze holds"
            ),
            Self::RaiseOrchestratorOnly => write!(
                f,
                "only the project orchestrator re-raises a user wait; a thread hands the ask to \
                 its orchestrator"
            ),
            Self::WaitingOnLook => write!(
                f,
                "this row is waiting on the user's look; the board's approve completes it"
            ),
            Self::CompletingWhileWaiting(waited) => write!(
                f,
                "this row is waiting on {waited}; completing it here would park it on the \
                 user's look instead of completing it - move it off waiting first (a move to \
                 in_progress drops the wait), then complete it"
            ),
            Self::ClearingLookGate => write!(
                f,
                "this row's completion waits on the user's look; an update cannot take that away, \
                 and the board's approve completes it"
            ),
            Self::WithdrawNeedsReason => write!(
                f,
                "this row is waiting on the user; withdrawing it needs `detail`, the reason the \
                 ask is withdrawn, and a cancel stating none - or only what the row already \
                 says - is refused"
            ),
            Self::DeletingLook(subject) => write!(
                f,
                "\"{subject}\" is waiting on the user; the board's answer or approve settles it, \
                 and deleting the row cannot take the ask away"
            ),
            Self::ClosingLook(subject) => write!(
                f,
                "\"{subject}\" is waiting on the user; the board's answer or approve settles it, \
                 and closing the epic cannot take the ask away"
            ),
            Self::DeletingDecision(subject) => write!(
                f,
                "\"{subject}\" records an answered decision, and that record is the only copy; \
                 the row cannot be deleted - cancel it if the work is over, and the record stays \
                 readable"
            ),
            Self::AttestOrchestratorOnly => {
                write!(
                    f,
                    "only the project orchestrator may attest an approval; this session is a thread"
                )
            }
            Self::AttestNeedsEvidence => write!(
                f,
                "an attestation needs the approval quoted in `approval`, and it must not be empty"
            ),
            Self::NotAttested => {
                write!(f, "this row carries no orchestrator attestation to reopen")
            }
            Self::EvidenceMissing => write!(
                f,
                "this row names no evidence for its completion: the move stated no `evidence` \
                 object, so there is nothing for forge to check. Move the row again stating \
                 one, for example `\"evidence\": {{\"commit\": \"<sha>\", \"repo\": \"<absolute \
                 repository path>\", \"excerpt\": \"<a line of the check's output>\"}}`; `path` \
                 names a file that must exist at that commit, and `excerpt` is a sample, never \
                 the claim. If this session's catalogue does not offer `evidence` at all, it \
                 was resumed across the field's addition and resends the tool list its \
                 transcript recorded: the orchestrator can complete the row with the claim, or the \
                 user can restart the session to bring the current schema"
            ),
            Self::EvidenceMissingBoard(owner) => {
                let mover = match owner {
                    Some(owner) => format!("its owner `{owner}` moves it again with a claim"),
                    None => "the project orchestrator moves it again, since the row has no owner"
                        .to_owned(),
                };
                write!(
                    f,
                    "this row names no evidence for its completion: the move stated no \
                     `evidence` object, so there is nothing for forge to check, and a board \
                     move cannot state one; {mover}: a `commit` the repository holds, a `path` \
                     at that commit, or, from the project orchestrator, `orchestrator_verified`"
                )
            }
            Self::EvidenceClaimless => write!(
                f,
                "this row's `evidence` object named no claim: it carried no `commit` and no \
                 `path`, so there is nothing for forge to check. Move the row again with one, \
                 for example `\"evidence\": {{\"commit\": \"<sha>\", \"repo\": \"<absolute \
                 repository path>\", \"excerpt\": \"<a line of the check's output>\"}}`; `path` \
                 names a file that must exist at that commit, and `excerpt` is a sample, never \
                 the claim"
            ),
            Self::EvidenceUnverified(reason) => write!(
                f,
                "the completion's evidence did not verify: {reason}. Fix the artifact or the \
                 evidence and move the row again. If the artifact lives in another repository, \
                 state it in `evidence.repo` as an absolute path"
            ),
            Self::EvidenceMissingOrchestrator => write!(
                f,
                "this row names no evidence for its completion: the move stated no `evidence` \
                 object, so there is nothing for forge to check. Write the claim with \
                 `tasks__update` - the commit (sha), the path the work left, or \
                 `orchestrator_verified`, your own verification of an artifact the repository \
                 check cannot reach - for example `\"evidence\": {{\"commit\": \"<sha>\", \
                 \"repo\": \"<absolute repository path>\", \"excerpt\": \"<a line of the check's \
                 output>\"}}`, then move the row in that call; a row that owes the user's look \
                 is parked by that completion, and you then approve it with the version the \
                 call returned. If this session's catalogue does not offer \
                 `evidence` at all, \
                 it was resumed across the field's addition and resends the tool list its \
                 transcript recorded: have the user restart the session, then state it and move \
                 the row in that call; a row that owes the user's look is parked by that \
                 completion, and you then approve it with the version the call returned"
            ),
            Self::EvidenceClaimlessOrchestrator => write!(
                f,
                "this row's `evidence` object named no claim: it carried no `commit`, no `path` \
                 and no `orchestrator_verified`, so there is nothing for forge to check. Write the \
                 claim with `tasks__update` - the commit (sha), the path the work left, or \
                 `orchestrator_verified`, your own verification of an artifact the repository \
                 check cannot reach - for example `\"evidence\": {{\"commit\": \"<sha>\", \
                 \"repo\": \"<absolute repository path>\", \"excerpt\": \"<a line of the check's \
                 output>\"}}`, then move the row in that call; a row that owes the user's look \
                 is parked by that completion, and you then approve it with the version the \
                 call returned"
            ),
            Self::EvidenceUnverifiedOrchestrator(reason) => write!(
                f,
                "the completion's evidence did not verify: {reason}. Fix the artifact or the \
                 evidence, then write the claim with `tasks__update` - moving the row in that \
                 call; a row that owes the user's look is parked by that completion, and you \
                 then approve it with the version the call returned. If the artifact \
                 lives in another repository, state it in `evidence.repo` as an absolute path; \
                 an orchestrator's `orchestrator_verified` stands for an artifact the check \
                 cannot reach"
            ),
            Self::OrchestratorVerificationOnly => write!(
                f,
                "this row's claim is the project orchestrator's verification; only the orchestrator may \
                 complete it. Ask your orchestrator to complete it, or to restate the claim with the \
                 artifact"
            ),
            Self::OrchestratorVerificationRestate => write!(
                f,
                "this row's claim is the project orchestrator's verification, and only the orchestrator may \
                 restate it; ask your orchestrator to restate the claim with the artifact"
            ),
            Self::VersionMismatch { expected, current } => write!(
                f,
                "this row is at version {current} and you named {expected}: another write got \
                 there first. Read the row again (tasks__get) and restate the change"
            ),
            Self::NotAnOption(choice) if choice.trim().is_empty() => {
                write!(f, "an answer needs a choice: state the option the user picked")
            }
            Self::NotAnOption(choice) => write!(
                f,
                "\"{choice}\" is not one of the options this row asks about; answer with one of \
                 them, or state the choice the user gave"
            ),
            Self::AnswerShape(need) => write!(f, "{need}"),
            Self::PolicySettled { class, text } => write!(
                f,
                "\"{class}\" is settled by project policy (\"{text}\"), so this ask is not \
                 raised again; cite the note instead"
            ),
            Self::BareUserWait => write!(
                f,
                "a wait on the user states what they answer: pass `ask` with the kind and the \
                 question, or park a finished row on their look. A bare user wait has no door"
            ),
            Self::DoorlessWait => write!(
                f,
                "a row in `waiting` holds a wait, and a status-only move states none: no \
                 approve or answer accepts it until a wait is stated; an edit or owner write \
                 lands, and its owner states the wait with `tasks__wait` - a dependency names \
                 its rows in `on`; a resource carries its kind and `detail`; an answer wait \
                 carries its `question`; a hand-over wait carries its `detail` and no \
                 question; an ask on the user carries `ask` and `question`. A \
                 row minted `verify: \"user\"` and holding no wait needs no wait stated: a \
                 move into `waiting` parks it on the user's look, and `tasks__approve` \
                 records it; a row that still holds its wait is revived with it, not \
                 returned to the look"
            ),
            Self::PolicyWriteFailed(class) => write!(
                f,
                "the project's policy note for class \"{class}\" could not be stored, so the \
                 answer was not recorded and the row still waits. Retry once the store is \
                 writable"
            ),
            Self::OrchestratorWaitQuestionTooLong(len) => {
                write!(f, "the question is {len} characters; keep it to {MAX_QUESTION}")
            }
            Self::QuestionNeedsAnOrchestratorWait => write!(
                f,
                "`question` is an orchestrator wait's ask; a dependency names its rows in `on`, and a \
                 resource states what it waits for in `detail`"
            ),
            Self::ArchiveUnreadable(reason) => write!(
                f,
                "the task archive could not be read ({reason}), so this row is unknown rather \
                 than absent. Retry"
            ),
            Self::TimerWithoutWait => write!(
                f,
                "a `due` and `default` ride a wait on the person, and this row holds no wait: \
                 no deadline would run"
            ),
            Self::TimerOnOrchestratorWait => f.write_str(ORCHESTRATOR_WAIT_TIMER_REFUSAL),
            Self::TimerOnDependencyWait => f.write_str(DEPENDENCY_WAIT_TIMER_REFUSAL),
            Self::TimerOnResourceWait => f.write_str(RESOURCE_WAIT_TIMER_REFUSAL),
            Self::TimerOnKindlessWait => write!(
                f,
                "a `due` and `default` ride a wait on the person, and this row's wait names no \
                 kind: no deadline would run"
            ),
            Self::TimerOnParkedWait => write!(
                f,
                "a write that leaves the wait parked, or parks it in the same write, takes no \
                 new `due` or `default`: a parked wait keeps the `due` it holds. Only the \
                 project orchestrator can state a fresh period: it sends `parked: false` with \
                 the new `due` and `default` in the same write, then parks again"
            ),
            Self::TimerOffWait => write!(
                f,
                "a `due` and `default` ride a wait the write keeps, and this write does not \
                 keep one: the timer rides a wait only while the row's `status` stays \
                 `waiting`, so the write must state `status: \"waiting\"` to carry one (or \
                 leave a waiting row's status alone). A completion that parks on the user's \
                 look replaces the wait, so a stated timer cannot ride it. State the timer in \
                 a write that keeps the wait, or drop the timer and move the row"
            ),
            Self::DependencyNeedsBlockers => write!(
                f,
                "a dependency wait names at least one blocker in `on`: a wait on nothing has \
                 nothing to end"
            ),
            Self::BlockersNeedADependency(kind) => f.write_str(&blockers_need_a_dependency(*kind)),
            Self::DependencyWaitOnItself(id) => {
                write!(f, "a row cannot wait on itself: {} cannot be its own blocker", id.as_str())
            }
            Self::DependencyCycle(path) => {
                let path = path.iter().map(TaskId::as_str).collect::<Vec<_>>().join(" -> ");
                write!(
                    f,
                    "a dependency wait cannot close a cycle: {path}; the row would wait on \
                     itself indefinitely"
                )
            }
            Self::BlockerEnded { id, status } => write!(
                f,
                "blocker {} has already ended ({}); a dependency wait names open rows",
                id.as_str(),
                status_word(*status)
            ),
            Self::BlockerNotFound(id) => write!(f, "no such blocker row: {}", id.as_str()),
            Self::TooManyBlockers { count, max } => write!(
                f,
                "a dependency wait names {count} blockers; the limit is {max} - wait on one row \
                 that waits on the others, or split the wait"
            ),
        }
    }
}

/// One row an ambiguous id could have named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IdCandidate {
    pub id: TaskId,
    pub subject: String,
}

/// Why a stated id did not land on exactly one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IdError {
    /// No row carries the id, or any id it prefixes.
    NotFound,
    /// More than one row's id starts with it, each named.
    Ambiguous(Vec<IdCandidate>),
}

/// The rows an ambiguous id matched, as one line: each row's id and what
/// it is, so a caller picks one without going back to the board.
pub(crate) fn ambiguous_words(candidates: &[IdCandidate]) -> String {
    let named = candidates
        .iter()
        .map(|candidate| format!("{} ({})", candidate.id.as_str(), candidate.subject))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{} rows match: {named}; use a longer prefix", candidates.len())
}

impl std::fmt::Display for IdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(f, "no such row"),
            Self::Ambiguous(candidates) => write!(f, "{}", ambiguous_words(candidates)),
        }
    }
}

impl From<IdError> for ClaimError {
    fn from(error: IdError) -> Self {
        match error {
            IdError::NotFound => Self::NotFound,
            IdError::Ambiguous(candidates) => Self::Ambiguous(candidates),
        }
    }
}

impl From<IdError> for MoveError {
    fn from(error: IdError) -> Self {
        match error {
            IdError::NotFound => Self::NotFound,
            IdError::Ambiguous(candidates) => Self::Ambiguous(candidates),
        }
    }
}

/// Resolve a caller-stated id against a project's live rows: an exact id,
/// or a unique prefix of one, since a caller is often handed the short
/// form a person writes.
fn find_task_index(tasks: &[Task], project_name: &str, stated: &TaskId) -> Result<usize, IdError> {
    let scoped = || tasks.iter().enumerate().filter(|(_, task)| task.project_name == project_name);
    if let Some((index, _)) = scoped().find(|(_, task)| task.id == *stated) {
        return Ok(index);
    }
    // The empty string prefixes every id and names no row.
    if stated.as_str().is_empty() {
        return Err(IdError::NotFound);
    }
    let matched: Vec<usize> = scoped()
        .filter(|(_, task)| task.id.as_str().starts_with(stated.as_str()))
        .map(|(index, _)| index)
        .collect();
    match matched.as_slice() {
        [] => Err(IdError::NotFound),
        [index] => Ok(*index),
        several => Err(IdError::Ambiguous(
            several
                .iter()
                .map(|index| IdCandidate {
                    id: tasks[*index].id.clone(),
                    subject: tasks[*index].subject.clone(),
                })
                .collect(),
        )),
    }
}

/// The verify a row is bound by: the gate it was MINTED with, or none.
/// An epic's `verify: user` governs the epic's own completion, never its
/// children's (#2423) - a child that owes no look is not parked on one
/// because its epic carries the gate.
fn bound_verify(row: &Task) -> Verify {
    row.verify.unwrap_or(Verify::None)
}

/// The verify the row at `index` is bound by.
fn effective_verify(tasks: &[Task], index: usize) -> Verify {
    bound_verify(&tasks[index])
}

/// What removing a set of ended or deleted blocker ids from the waiting rows
/// did: the rows whose wait cleared and returned to pending, whether anything
/// changed at all, and every (waiter, blocker) pair that left a wait set.
#[derive(Debug, Default)]
struct WaitResolution {
    released: Vec<Task>,
    changed: bool,
    removed_pairs: Vec<(TaskId, TaskId)>,
}

impl Workspace {
    /// Lock the task list and apply `f`. Every mutation routes through here
    /// to take the lock, and the mutation site persists what it changed from
    /// inside its own closure - a row at a time, never the whole in-memory
    /// set. A boot read that failed leaves that set EMPTY while the db
    /// handle stays live, so a whole-set write would erase every durable
    /// row the read never loaded.
    pub(crate) fn with_tasks_mut<R>(&self, f: impl FnOnce(&mut Vec<Task>) -> R) -> R {
        let mut tasks = self.tasks.lock();
        f(&mut tasks)
    }

    /// Persist one task row, replacing any prior record for its id. Called
    /// from inside the mutation's lock.
    fn persist_task(&self, task: &Task) {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else { return };
        if let Err(error) = crate::store::tasks::upsert(db, task) {
            tracing::error!(
                target: "forge_workspace::tasks",
                task_id = %task.id.as_str(),
                %error,
                "persisting a task to the store failed; it may be lost on restart",
            );
        }
    }

    /// Delete one task row by project and id. Called from inside the
    /// mutation's lock.
    fn delete_stored_task(&self, project_name: &str, id: &TaskId) {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else { return };
        if let Err(error) = crate::store::tasks::delete(db, project_name, id) {
            tracing::error!(
                target: "forge_workspace::tasks",
                task_id = %id.as_str(),
                %error,
                "deleting a task from the store failed; it may come back on restart",
            );
        }
    }

    /// Resolve a caller-stated id to the row it names: an exact id, or a
    /// unique prefix of one. Backs the delete path, which resolves before
    /// it removes so an id naming nothing still removes nothing.
    pub(crate) fn resolve_task_id(
        &self,
        project_name: &str,
        stated: &TaskId,
    ) -> Result<TaskId, IdError> {
        let tasks = self.tasks.lock();
        let index = find_task_index(&tasks, project_name, stated)?;
        Ok(tasks[index].id.clone())
    }

    /// The project holding a row whose exact id is `stated`, when that row
    /// is outside `project_name`. Backs the refusal that keeps an id
    /// another project owns apart from one no project has; a stated prefix
    /// resolves only inside the caller's own project, so only a full id is
    /// classified here.
    pub(crate) fn task_project_outside(
        &self,
        project_name: &str,
        stated: &TaskId,
    ) -> Option<String> {
        let tasks = self.tasks.lock();
        tasks
            .iter()
            .find(|task| task.id == *stated && task.project_name != project_name)
            .map(|task| task.project_name.clone())
    }

    /// Append a task and persist, recording its creation in the history.
    /// Backs `tasks__create`.
    pub(crate) fn push_task(&self, task: Task) {
        let project_name = task.project_name.clone();
        let recorded = task.clone();
        self.with_tasks_mut(|tasks| {
            self.persist_task(&task);
            tasks.push(task);
        });
        self.record_transition(&project_name, &recorded.id, None, recorded.status, By::System);
        self.announce_tasks_changed(&project_name);
    }

    /// Apply `f` to the task `id` in `project_name`, persist, record the
    /// transition, and return the record as the write left it (`None`
    /// when no such task is there). Open to every session in the project.
    ///
    /// Rules ride on top of `f`, so no caller can forget them: a
    /// transition into `completed` on a row minted verify=user lands in
    /// `waiting` (the verify gate, never inherited from the epic); a
    /// patch cannot take a user-bound row's look gate away - clearing its
    /// verify is refused by name; a completion of a row already waiting on
    /// the user's look is refused by name; a cancel of a row waiting on
    /// the user is the withdraw door - it records the reason the caller
    /// states in `detail`, and a cancel without one is refused (#2340);
    /// a move off `waiting` drops the wait the row was holding, so a
    /// completion of any other waiting row applies and clears - except on
    /// a verify=user row, where a seat's completion is refused by name
    /// while the row waits: the gate would trade its wait for a look park
    /// and answer with the status unchanged (#2414). The user's own move
    /// off waiting to completed keeps that path and parks on the look. A
    /// move INTO waiting that would hold no wait is not left so: a
    /// verify=user row mints the look park the approve expects, and any
    /// other move into waiting from another state is refused by name
    /// (#3260); a row that already holds its wait is revived by the move,
    /// not refused, and an edit of a pre-fix waiting row lands. Completing
    /// a ROOT row closes it - the whole tree moves to the archive, refused
    /// while any child is still open or while any row in the tree is
    /// parked on the user (#2251).
    pub(crate) fn update_task(
        &self,
        project_name: &str,
        id: &TaskId,
        by: By,
        f: impl FnOnce(&mut Task),
    ) -> Result<Option<Task>, MoveError> {
        self.update_task_at_version(project_name, id, by, None, |task| {
            f(task);
            Ok(())
        })
    }

    /// [`Workspace::update_task`] with the version the caller read. A
    /// stated version the row is no longer at refuses the write, naming
    /// both, so a lost update is visible instead of silently overwriting
    /// another writer's work. `f` runs inside the move's lock and may
    /// refuse, so a rule that reads the row can never validate one row and
    /// land on another.
    pub(crate) fn update_task_at_version(
        &self,
        project_name: &str,
        id: &TaskId,
        by: By,
        expected_version: Option<u64>,
        f: impl FnOnce(&mut Task) -> Result<(), MoveError>,
    ) -> Result<Option<Task>, MoveError> {
        self.move_task(project_name, id, by, true, expected_version, f)
    }

    /// The one commit path every task move runs through. `gate` is the
    /// verify gate: it fires on a transition into `completed`, and the
    /// user's own approval is the one move that passes it (approving IS
    /// the verification). `f` may refuse before anything moves.
    fn move_task(
        &self,
        project_name: &str,
        id: &TaskId,
        by: By,
        gate: bool,
        expected_version: Option<u64>,
        f: impl FnOnce(&mut Task) -> Result<(), MoveError>,
    ) -> Result<Option<Task>, MoveError> {
        let at = SystemTime::now();
        let outcome = self.with_tasks_mut(|tasks| {
            let index = match find_task_index(tasks, project_name, id) {
                Ok(index) => index,
                // An id naming no row is the caller's own not-found answer;
                // one naming several is a refusal that names them.
                Err(IdError::NotFound) => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            if let Some(expected) = expected_version
                && tasks[index].version != expected
            {
                return Err(MoveError::VersionMismatch { expected, current: tasks[index].version });
            }
            // The wait the row held before the move ran: a terminal move drops
            // it, and the chase-log forget still needs the blockers it named.
            let held_wait = tasks[index].waiting_on.clone();
            let mut next = tasks[index].clone();
            let prior = next.status;
            f(&mut next)?;

            // A row whose claim is the project orchestrator's verification keeps
            // it: only the orchestrator restates that block. The rule rides the
            // one commit path - on the row this lock resolved, so a
            // stated prefix cannot slip past it - and runs before the
            // gate stamps anything. The user's own moves are the person,
            // not a seat restating a claim, so only a non-orchestrator seat is
            // refused.
            if !moved_by_orchestrator(&by, project_name)
                && !matches!(by, By::User)
                && carries_orchestrator_verification(tasks[index].evidence.as_ref())
                && next.evidence != tasks[index].evidence
            {
                return Err(MoveError::OrchestratorVerificationRestate);
            }
            // The look gate is the user's to clear: an update that would
            // clear a row's own gate is refused by name.
            if gate
                && effective_verify(tasks, index) == Verify::User
                && bound_verify(&next) != Verify::User
            {
                return Err(MoveError::ClearingLookGate);
            }
            // The look is what completes a row waiting on it: a
            // completion here is refused, naming the look.
            if next.status == TaskStatus::Completed && parked_on_look(&next) {
                return Err(MoveError::WaitingOnLook);
            }
            // The withdraw door (#2340): a seat cancelling a row waiting
            // on the user records the reason the same call states in
            // `detail`, appended to what the row already said - the ask
            // that goes away keeps its story. A cancel stating nothing is
            // refused, so the user's pending ask is never dropped silently.
            if matches!(by, By::Seat(_))
                && next.status == TaskStatus::Canceled
                && parked_on_user(&tasks[index])
            {
                let reason = next.detail.clone().unwrap_or_default();
                if reason.trim().is_empty() || next.detail == tasks[index].detail {
                    return Err(MoveError::WithdrawNeedsReason);
                }
                next.detail.clone_from(&tasks[index].detail);
                append_words(&mut next, &reason);
            }
            // The evidence gate: a claim of completion rests on an artifact
            // forge checks on this move, and a claim with nothing to check
            // refuses. It fires on a move INTO completed, or one that
            // restates the claim - an ordinary edit of a row already
            // completed is not a completion claim, and re-checking one
            // would refuse a thread's detail fix on a vouched row. It
            // fires before the look gate parks a verify=user row, so a
            // park carries verified evidence for the approve that follows.
            if next.status == TaskStatus::Completed
                && (prior != TaskStatus::Completed || next.evidence != tasks[index].evidence)
            {
                self.verify_completion_evidence(project_name, &mut next, &by)?;
            }
            // A move off `waiting` drops the wait the row was holding.
            let wait_cleared = prior == TaskStatus::Waiting && next.status != TaskStatus::Waiting;
            if wait_cleared {
                next.waiting_on = None;
            }
            // **A move INTO `waiting` re-arms the wait the row holds.** A
            // spent or quieted wait - expired after its default, seen or
            // snoozed by the person - comes back live: its spend and the
            // quieting markers do not survive beside a fresh deadline, and
            // its start is now, so a reask period counts from the revived
            // ask. A wait the move itself mints (the look park below)
            // arrives clean and is not touched.
            if prior != TaskStatus::Waiting
                && next.status == TaskStatus::Waiting
                && let Some(wait) = next.waiting_on.as_mut()
            {
                // **A spent deadline does not ride the revive.** A move
                // into `waiting` states no timer by itself, and a deadline
                // that already passed (or ran) would have the drive
                // re-decide the revived ask on its next pass, undoing the
                // revive. The write clears it unless it states a new one;
                // a caller that wants a timer states `due` with `default`,
                // which replaces the old deadline.
                let held = tasks[index].waiting_on.as_ref();
                let held_due = held.and_then(|wait| wait.due);
                let states_a_deadline = wait.due != held_due;
                let spent = held.is_some_and(|wait| wait.expired_at.is_some())
                    || held_due.is_some_and(|due| due.ran_at.is_some() || due.at <= at);
                if !states_a_deadline && spent {
                    wait.due = None;
                }
                wait.expired_at = None;
                wait.acknowledged_at = None;
                wait.snoozed = None;
                wait.since = Some(at);
                // A revived wait is a fresh start: it carries no prior raise
                // stamp, so the person's board does not read a stale raise.
                wait.raised_at = None;
            }
            // A chase park owes its wait detail to an overrun. A restated
            // estimate that covers the worked time retires that overrun, so
            // the drawn detail must stop claiming it.
            let estimate_moved = next.estimate.as_ref().map(|estimate| estimate.secs)
                != tasks[index].estimate.as_ref().map(|estimate| estimate.secs);
            let overrun_retired = estimate_moved
                && next.waiting_on.as_ref().is_some_and(|wait| wait.replan)
                && next.estimate.as_ref().is_some_and(|estimate| {
                    self.worked_secs_of(project_name, &next, at)
                        .is_some_and(|worked| worked <= estimate.secs)
                });
            if overrun_retired && let Some(wait) = next.waiting_on.as_mut() {
                wait.detail = None;
            }

            if gate
                && next.status == TaskStatus::Completed
                && effective_verify(tasks, index) == Verify::User
            {
                // A row already holding another wait would have that wait
                // traded for a look park, leaving the status reading
                // `waiting`: the caller sees success and no change.
                // Refused by name instead (#2414); the user's own moves
                // keep their path.
                if matches!(by, By::Seat(_)) && prior == TaskStatus::Waiting {
                    return Err(MoveError::CompletingWhileWaiting(wait_words(
                        tasks[index].waiting_on.as_ref(),
                    )));
                }
                // A look carries a deadline too, and its default
                // escalates: a look is never approved by a timer.
                next.waiting_on = Some(look_park(at));
                next.status = TaskStatus::Waiting;
            }
            // **A row in `waiting` holds a wait, and every wait has a
            // door.** A status-only move into `waiting` states neither:
            // no approve or answer accepts a waiting row whose wait is
            // unstated, and the row sits unusable until its owner states
            // one with `tasks__wait`. A row bound `verify: user` has one
            // wait its state can mean - the look - so the move mints the
            // same park a completion lands and the approve records; on
            // any other row the move is refused by name (#3260).
            //
            // The refusal keys on the TRANSITION: a store written before
            // the rule can already hold a `waiting` row with no wait (the
            // old drag dropped it for every move, the old create accepted
            // a waiting start), and edits or owner writes on that row must
            // land so its owner can reach `tasks__wait`. The verify=user
            // mint is every write's, repairing a pre-fix row in place.
            if next.status == TaskStatus::Waiting && next.waiting_on.is_none() {
                if bound_verify(&next) == Verify::User {
                    next.waiting_on = Some(look_park(at));
                } else if prior != TaskStatus::Waiting {
                    return Err(MoveError::DoorlessWait);
                }
            }

            let closing = next.parent.is_none() && next.status == TaskStatus::Completed;
            let mut removed: Vec<Task> = Vec::new();
            if closing {
                let open: Vec<String> = tasks
                    .iter()
                    .filter(|t| {
                        t.project_name == project_name
                            && t.parent.as_ref() == Some(&next.id)
                            && !t.status.is_terminal()
                    })
                    .map(|t| t.subject.clone())
                    .collect();
                if !open.is_empty() {
                    return Err(MoveError::OpenChildren(open));
                }
                next.archived_at = Some(at);
                // Collect the whole tree, deepest rows included.
                let mut doomed = vec![next.id.clone()];
                let mut cursor = 0;
                while cursor < doomed.len() {
                    let current = doomed[cursor].clone();
                    cursor += 1;
                    for task in tasks.iter() {
                        if task.project_name == project_name
                            && task.parent.as_ref() == Some(&current)
                            && !doomed.contains(&task.id)
                        {
                            doomed.push(task.id.clone());
                        }
                    }
                }
                // The ask a row is waiting on is not the close's to take
                // either (#2251's class, found reviewing the delete's
                // guard): the archive would settle it by removal. The
                // open-children check above sees direct children only, so
                // this one walks the whole cascade. The moved row is
                // exempt by id: its stale copy in `tasks` is not what
                // closes - `next` is, and the gate refuses a parked
                // completion (the user's own approve clears the wait).
                if let Some(task) = tasks.iter().find(|t| {
                    t.project_name == project_name
                        && t.id != next.id
                        && doomed.contains(&t.id)
                        && parked_on_user(t)
                }) {
                    return Err(MoveError::ClosingLook(task.subject.clone()));
                }
                removed = tasks
                    .iter()
                    .filter(|t| t.project_name == project_name && doomed.contains(&t.id))
                    .cloned()
                    .collect();
                for task in &mut removed {
                    task.archived_at = Some(at);
                    task.version = task.version.saturating_add(1);
                }
                tasks.retain(|t| !(t.project_name == project_name && doomed.contains(&t.id)));
            }

            next.version = next.version.saturating_add(1);
            next.updated_at = at;
            if removed.is_empty() {
                tasks[index] = next.clone();
                self.persist_task(&next);
            } else {
                if let Some(row) = removed.iter_mut().find(|t| t.id == next.id) {
                    *row = next.clone();
                }
                // The close took the tree out of the live set: each row
                // leaves the store with it.
                for task in &removed {
                    self.delete_stored_task(project_name, &task.id);
                }
            }
            // A blocker's end and its waiters' shrink or release land in one
            // critical section: no reopen or fresh wait can slip between the
            // terminal write and the resolve. A closing tree's removed rows
            // ended with it, so every id in `removed` is a blocker too.
            let resolution = if next.status.is_terminal() {
                let mut blockers: Vec<TaskId> = vec![next.id.clone()];
                blockers.extend(removed.iter().map(|held| held.id.clone()));
                let resolution = self.resolve_waiters_in(tasks, project_name, &blockers, at);
                // The release transition is recorded in the same critical
                // section that persisted the release, so no fresh wait can
                // land between the release and its history entry.
                for released in &resolution.released {
                    self.record_transition(
                        project_name,
                        &released.id,
                        Some(TaskStatus::Waiting),
                        TaskStatus::Pending,
                        By::System,
                    );
                }
                resolution
            } else {
                WaitResolution::default()
            };
            // The primary row's transition is recorded in the same critical
            // section that persisted the move, after any release transitions,
            // so no concurrent move can land its newer transition first and
            // leave the older one last in history.
            if prior != next.status {
                self.record_transition(project_name, &next.id, Some(prior), next.status, by);
            }
            Ok(Some((next, removed, resolution, held_wait, wait_cleared)))
        })?;

        let Some((task, removed, resolution, held_wait, wait_cleared)) = outcome else {
            return Ok(None);
        };
        // Test-only: a fresh wait can land right after the tasks lock drops;
        // the released rows' transitions and the row's own transition were
        // already recorded under the lock, so this window cannot interleave a
        // stale transition.
        #[cfg(any(test, feature = "testing"))]
        {
            let hook = self.move_interleave.lock().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        if !removed.is_empty()
            && let Some(db) = self.db.lock().as_ref()
            && let Err(error) = crate::store::task_archive::append(db, &removed)
        {
            tracing::error!(
                target: "forge_workspace::tasks",
                %error,
                "archiving a closed tree failed; the rows are gone from the live set",
            );
        }
        if task.status.is_terminal() {
            // The row's end answers its estimate asks: the log entries go
            // with it, so a reopen asks again rather than treating a stale
            // ask as still standing.
            self.forget_estimate_chases(project_name, &task.id);
        }
        if task.status.is_terminal() {
            let mut ended: Vec<(TaskId, Vec<TaskId>)> =
                vec![(task.id.clone(), held_wait.map(|wait| wait.on).unwrap_or_default())];
            for held in &removed {
                if held.id == task.id {
                    continue;
                }
                let on = held.waiting_on.as_ref().map(|wait| wait.on.clone()).unwrap_or_default();
                ended.push((held.id.clone(), on));
            }
            // A released waiter's legacy subject-less WaitStall entry belongs
            // to the wait the release cleared, so it goes with it.
            for released in &resolution.released {
                ended.push((released.id.clone(), Vec::new()));
            }
            self.forget_wait_stalls(project_name, &resolution.removed_pairs, &ended);
        } else if wait_cleared {
            // A move off waiting for a non-terminal status cleared the wait
            // the row held: its WaitStall entries go with the wait, as they
            // do for an ended row.
            let on = held_wait.map(|wait| wait.on).unwrap_or_default();
            self.forget_wait_stalls(
                project_name,
                &resolution.removed_pairs,
                &[(task.id.clone(), on)],
            );
        }
        self.announce_tasks_changed(project_name);
        Ok(Some(task))
    }

    /// Check a completion's claim on the move that lands it: a commit or a
    /// path must exist in the repository the claim names (the row's own
    /// project root when it names none), and the row keeps the stamp of
    /// that check with the repository it read. A claim naming nothing
    /// refuses, and a failed check refuses with the reason it found.
    ///
    /// `orchestrator_verified` is a claim form of its own: when it carries words,
    /// the project's orchestrator (or the user's own approve) may land the
    /// completion and the mechanical check is skipped - the orchestrator's word
    /// stands for an artifact the gate cannot reach, so the repository
    /// check does not run for that move. A thread cannot vouch for its own
    /// artifact.
    pub(crate) fn verify_completion_evidence(
        &self,
        project_name: &str,
        task: &mut Task,
        by: &By,
    ) -> Result<(), MoveError> {
        let orchestrator = moved_by_orchestrator(by, project_name);
        let Some(evidence) = task.evidence.as_mut() else {
            // No block at all: nothing arrived for the gate to read. Only
            // a seat-authored move has a session behind it, so only that
            // refusal talks about the tool catalogue (and the resumed
            // session whose recorded list predates the field); a board or
            // system move names the row's owner instead.
            return Err(if orchestrator {
                MoveError::EvidenceMissingOrchestrator
            } else if matches!(by, By::Seat(_)) {
                MoveError::EvidenceMissing
            } else {
                MoveError::EvidenceMissingBoard(
                    task.owner.as_ref().map(|owner| owner.label().to_owned()),
                )
            });
        };
        // A blank quote is no claim at all: the write seams drop it, and
        // a stored one reads the same here rather than failing
        // differently. The one seam reads it, the trimmed words are what
        // the block keeps.
        evidence.orchestrator_verified = forge_primitives::tasks::orchestrator_verification(
            evidence.orchestrator_verified.as_deref(),
        )
        .map(str::to_owned);
        if evidence.orchestrator_verified.is_some() {
            // The user's own approve is the verification its gate waits
            // on, so it needs no seat; the orchestrator's word is the seat's to
            // give.
            if !orchestrator && !matches!(by, By::User) {
                return Err(MoveError::OrchestratorVerificationOnly);
            }
            evidence.verified_at = Some(SystemTime::now());
            // The orchestrator's word stands for the artifact; no repository was
            // read on the move that lands it.
            evidence.verified_repo = None;
            evidence.problem = None;
        } else {
            let commit =
                evidence.commit.as_deref().map(str::trim).filter(|value| !value.is_empty());
            let path = evidence.path.as_deref().map(str::trim).filter(|value| !value.is_empty());
            if commit.is_none() && path.is_none() {
                // The block arrived and named no claim of its own - an
                // excerpt alone, a repo alone, an empty object - so the
                // refusal says that rather than claiming the object never
                // came. The orchestrator's version also names `orchestrator_verified`,
                // which "state the commit or the path" cannot offer for a
                // sibling-repo artifact.
                return Err(if orchestrator {
                    MoveError::EvidenceClaimlessOrchestrator
                } else {
                    MoveError::EvidenceClaimless
                });
            }
            // A claim that arrived and failed its check is never a
            // catalogue case: nothing was dropped, so the refusal carries
            // the check's reason alone.
            let refused = |reason: String| {
                if orchestrator {
                    MoveError::EvidenceUnverifiedOrchestrator(reason)
                } else {
                    MoveError::EvidenceUnverified(reason)
                }
            };
            // The claim's scope: the repository it names, or the row's own
            // project root, which keeps every earlier completion unchanged.
            // A relative path would resolve against the server's launch
            // directory, which forge never reads state from.
            let stated = evidence.repo.as_deref().map(str::trim).filter(|value| !value.is_empty());
            let repo = match stated {
                Some(stated) => {
                    let path = std::path::PathBuf::from(stated);
                    if !path.is_absolute() {
                        return Err(refused(format!(
                            "the evidence repo {stated} is not an absolute path; name the \
                             repository's absolute path, or omit `repo` to check the project's \
                             own repository"
                        )));
                    }
                    path
                }
                None => self
                    .list_projects()
                    .into_iter()
                    .find(|view| view.name == project_name)
                    .map(|view| view.path)
                    .ok_or_else(|| {
                        refused(format!(
                            "no project named {project_name} is loaded, so there is no repository \
                             to check the claim against"
                        ))
                    })?,
            };
            let verifier = std::sync::Arc::clone(&self.evidence_verifier.read());
            match verifier.verify(&repo, commit, path) {
                Ok(()) => {
                    evidence.verified_at = Some(SystemTime::now());
                    evidence.verified_repo = Some(repo.display().to_string());
                    evidence.problem = None;
                }
                Err(reason) => return Err(refused(reason)),
            }
        }
        // A project that opted into a connector also waits on its pull
        // requests: the head and CI the connector reports are the claim's
        // other half, and a check that is stale, failed or red is not a
        // verification. A project with no connector asks for nothing here.
        if self.project_connector(project_name).is_some() {
            let now = SystemTime::now();
            for link in task.links.iter().filter(|link| link.kind == LinkKind::Pr) {
                let fresh = link.last_check.as_ref().filter(|check| {
                    check.problem.is_none()
                        && now.duration_since(check.at).map_or(0, |age| age.as_secs())
                            <= CONNECTOR_REFRESH_SECS
                });
                let Some(check) = fresh else {
                    let why = link
                        .last_check
                        .as_ref()
                        .and_then(|check| check.problem.clone())
                        .unwrap_or_else(|| "it has not been checked recently".to_owned());
                    return Err(MoveError::EvidenceUnverified(format!(
                        "the project's connector cannot vouch for {}: {why}. It refreshes every \
                         five minutes; check the link and move the row again",
                        link.target,
                    )));
                };
                // Absence is never success: a pull request whose CI state
                // is unknown or not yet green cannot vouch for a completion.
                match check.ci.as_deref() {
                    Some("passing") => {}
                    Some("failing") => {
                        return Err(MoveError::EvidenceUnverified(format!(
                            "{} reports failing CI; a red pull request does not complete a row",
                            link.target,
                        )));
                    }
                    Some(elsewhere) => {
                        return Err(MoveError::EvidenceUnverified(format!(
                            "{} reports CI {elsewhere}; a pull request whose CI has not passed \
                             does not complete a row",
                            link.target,
                        )));
                    }
                    None => {
                        return Err(MoveError::EvidenceUnverified(format!(
                            "{} reports no CI verdict; an absent check is never a pass, so the \
                             pull request cannot vouch for this completion",
                            link.target,
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    /// A project's outward connector, when it opted into one. The
    /// test-only project overlay is read too, the way `list_projects`
    /// reads it, so a test can seed an opted-in project.
    fn project_connector(&self, project_name: &str) -> Option<crate::config::ConnectorKind> {
        let config = self.config_arc();
        if let Some(connector) = config
            .projects
            .iter()
            .find(|project| project.name == project_name)
            .and_then(|project| project.connector)
        {
            return Some(connector);
        }
        #[cfg(any(test, feature = "testing"))]
        {
            return self
                .test_extra_projects
                .lock()
                .iter()
                .find(|project| project.name == project_name)
                .and_then(|project| project.connector);
        }
        #[cfg(not(any(test, feature = "testing")))]
        None
    }

    /// Refresh every opted-in project's pull-request links through its
    /// connector, caching each check on the link with its timestamp.
    ///
    /// A project with no connector contributes nothing: no link is looked
    /// at and no child is spawned, which is what keeps the default board
    /// self-contained. Refreshes land on the row as a versioned write;
    /// `updated_at` is left alone, because a connector's read is not
    /// someone touching the row.
    pub async fn refresh_connectors(&self, now: SystemTime) {
        // The project list is taken and every lock released before the
        // first await: a guard held across a spawn would keep this future
        // off the supervisor's Send bound.
        let opted_in: Vec<(String, std::path::PathBuf, std::collections::HashMap<String, String>)> = {
            let config = self.config_arc();
            #[cfg(any(test, feature = "testing"))]
            let extra = self.test_extra_projects.lock();
            let projects: Box<dyn Iterator<Item = &crate::config::LoadedProject>> = {
                #[cfg(any(test, feature = "testing"))]
                {
                    Box::new(config.projects.iter().chain(extra.iter()))
                }
                #[cfg(not(any(test, feature = "testing")))]
                {
                    Box::new(config.projects.iter())
                }
            };
            projects
                .filter(|project| project.connector.is_some())
                .map(|project| (project.name.clone(), project.path.clone(), project.env.clone()))
                .collect()
        };
        for (project, path, env) in opted_in {
            let mut announced = false;
            for task in self.tasks_for_project(&project) {
                if task.status.is_terminal() {
                    continue;
                }
                let mut links = task.links.clone();
                let mut refreshed = false;
                let mut changed = false;
                for link in links.iter_mut().filter(|link| link.kind == LinkKind::Pr) {
                    let fresh = link.last_check.as_ref().is_some_and(|check| {
                        now.duration_since(check.at).map_or(0, |age| age.as_secs())
                            <= CONNECTOR_REFRESH_SECS
                    });
                    if fresh {
                        continue;
                    }
                    let checked =
                        crate::env::git_diff::check_pull_request(&path, &env, &link.target).await;
                    let (check, differs) = merge_check(link.last_check.as_ref(), &checked, now);
                    link.state.clone_from(&checked.state);
                    link.last_check = Some(check);
                    refreshed = true;
                    if differs {
                        changed = true;
                    }
                }
                if !refreshed {
                    continue;
                }
                let id = task.id.clone();
                let project_name = project.clone();
                self.with_tasks_mut(|tasks| {
                    if let Some(stored) = tasks
                        .iter_mut()
                        .find(|stored| stored.id == id && stored.project_name == project_name)
                    {
                        stored.links = links;
                        if changed {
                            stored.version = stored.version.saturating_add(1);
                        }
                        self.persist_task(stored);
                    }
                });
                if changed {
                    announced = true;
                }
            }
            if announced {
                self.announce_tasks_changed(&project);
            }
        }
    }

    /// The user moves a row's state directly - the drag across the board.
    /// A move to any state but `waiting` drops the wait the row was
    /// holding; a drag into `waiting` states no wait, so the commit path
    /// refuses it on a plain row, mints the look park on a `verify: user`
    /// row holding no wait, and keeps the wait a row already holds - the
    /// move revives it. The verify gate holds for the user's own drag
    /// too: a drag into `completed` on a verify=user row lands in waiting
    /// for a look, not done.
    pub(crate) fn user_move_task(
        &self,
        project_name: &str,
        id: &TaskId,
        to: TaskStatus,
    ) -> Result<Option<Task>, MoveError> {
        self.update_task(project_name, id, By::User, |task| {
            // A drag states no wait: a row already waiting keeps the wait
            // it holds - a same-state drag is a re-order, never a wait's
            // erasure.
            if to != TaskStatus::Waiting {
                task.waiting_on = None;
            }
            task.status = to;
        })
    }

    /// The orchestrator completes a row waiting on the user's look, recording the
    /// approval the user gave. Only an orchestrator attests, only a look wait is
    /// the look's to clear (a decision is the user's to answer), and the
    /// quoted evidence is required. The row completes as the user's own
    /// approve would, wearing the attestation the board draws.
    /// The unversioned door the tests drive; every production caller names
    /// the version it read.
    #[cfg(test)]
    pub(crate) fn attest_task(
        &self,
        project_name: &str,
        id: &TaskId,
        slot: &SessionSlot,
        evidence: &str,
    ) -> Result<Option<Task>, MoveError> {
        self.attest_task_at_version(project_name, id, slot, evidence, None)
    }

    /// `Workspace::attest_task` with the version the caller read.
    pub(crate) fn attest_task_at_version(
        &self,
        project_name: &str,
        id: &TaskId,
        slot: &SessionSlot,
        evidence: &str,
        expected: Option<u64>,
    ) -> Result<Option<Task>, MoveError> {
        if slot.label() != crate::ORCHESTRATOR_LABEL {
            return Err(MoveError::AttestOrchestratorOnly);
        }
        let quote = evidence.trim();
        if quote.is_empty() {
            return Err(MoveError::AttestNeedsEvidence);
        }
        let at = SystemTime::now();
        self.move_task(project_name, id, By::Seat(slot.clone()), false, expected, |task| {
            if task.status != TaskStatus::Waiting || !parked_on_look(task) {
                return Err(MoveError::NotWaitingVerification);
            }
            task.waiting_on = None;
            task.verify = Some(Verify::None);
            task.attested = Some(Attestation { evidence: quote.to_owned(), at });
            append_words(task, &format!("Orchestrator-attested look, quoted: \"{quote}\""));
            task.status = TaskStatus::Completed;
            Ok(())
        })
    }

    /// The user reserves a row's pick (or releases it): the sweep leaves a
    /// reserved row for them rather than dispatching it.
    pub(crate) fn reserve_task(
        &self,
        project_name: &str,
        id: &TaskId,
        reserved: bool,
    ) -> Result<Option<Task>, MoveError> {
        self.update_task(project_name, id, By::User, |task| {
            task.reserved = reserved.then_some(ReservedBy::User);
        })
    }

    /// The user strikes an orchestrator attestation: the look gate is re-minted
    /// and the row parks on the user again, recorded in the history.
    pub(crate) fn reopen_task(
        &self,
        project_name: &str,
        id: &TaskId,
    ) -> Result<Option<Task>, MoveError> {
        let at = SystemTime::now();
        self.move_task(project_name, id, By::User, false, None, |task| {
            if task.attested.is_none() {
                return Err(MoveError::NotAttested);
            }
            task.attested = None;
            task.verify = Some(Verify::User);
            task.waiting_on = Some(look_park(at));
            task.status = TaskStatus::Waiting;
            append_words(task, "Reopened by the user: the look is owed again.");
            Ok(())
        })
    }

    /// The person marked the ask seen without answering it: the acknowledged
    /// state is theirs, distinct from an answer, and the drive re-raises it
    /// if it stands unresolved too long.
    pub(crate) fn acknowledge_task(
        &self,
        project_name: &str,
        id: &TaskId,
    ) -> Result<Option<Task>, MoveError> {
        let at = SystemTime::now();
        self.move_task(project_name, id, By::User, false, None, |task| {
            let on_user =
                task.waiting_on.as_ref().is_some_and(|wait| wait.kind == Some(WaitingKind::User));
            if task.status != TaskStatus::Waiting || !on_user {
                return Err(MoveError::NotWaitingQuestion);
            }
            if let Some(wait) = task.waiting_on.as_mut() {
                wait.acknowledged_at = Some(at);
            }
            Ok(())
        })
    }

    /// The person deferred the ask: until a time they named, or until the
    /// row sees new activity. A snoozed ask is quiet on the board's chase
    /// and the drive's escalation, and it keeps its record either way.
    pub(crate) fn snooze_task(
        &self,
        project_name: &str,
        id: &TaskId,
        until: forge_primitives::tasks::SnoozeUntil,
    ) -> Result<Option<Task>, MoveError> {
        let at = SystemTime::now();
        // One clock value for the stamp and the row's touch: the snooze's
        // own write must not read as the activity that ends it.
        let outcome = self.with_tasks_mut(|tasks| {
            let index = match find_task_index(tasks, project_name, id) {
                Ok(index) => index,
                Err(IdError::NotFound) => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let on_user = tasks[index]
                .waiting_on
                .as_ref()
                .is_some_and(|wait| wait.kind == Some(WaitingKind::User));
            if tasks[index].status != TaskStatus::Waiting || !on_user {
                return Err(MoveError::NotWaitingQuestion);
            }
            if let Some(wait) = tasks[index].waiting_on.as_mut() {
                wait.snoozed = Some(forge_primitives::tasks::Snooze { until, since: at });
            }
            tasks[index].version = tasks[index].version.saturating_add(1);
            tasks[index].updated_at = at;
            self.persist_task(&tasks[index]);
            Ok(Some(tasks[index].clone()))
        })?;
        if outcome.is_some() {
            self.announce_tasks_changed(project_name);
        }
        Ok(outcome)
    }

    /// Run an ask's expiry default: the row ends canceled with the reason,
    /// and the ask's own record - the wait with `expired_at` and the
    /// request - stays on the row, because the archive keeps the only copy
    /// of what was asked.
    /// The unversioned expire the tests drive; the drive names the version
    /// it read.
    #[cfg(test)]
    pub(crate) fn expire_ask(
        &self,
        project_name: &str,
        id: &TaskId,
        now: SystemTime,
        reason: &str,
    ) -> Option<Task> {
        self.expire_ask_guarded(project_name, id, now, reason, None)
    }

    /// `expire_ask` for the drive's snapshot: the row is expired
    /// only when it is still at `expected_version`, still waiting on the
    /// person, and still carries an unspent due at or before `now`. A
    /// concurrent answer that cancelled or moved the row, or a retimed due,
    /// leaves the row as the other writer left it.
    pub(crate) fn expire_ask_at_version(
        &self,
        project_name: &str,
        id: &TaskId,
        now: SystemTime,
        reason: &str,
        expected_version: u64,
    ) -> Option<Task> {
        self.expire_ask_guarded(project_name, id, now, reason, Some(expected_version))
    }

    fn expire_ask_guarded(
        &self,
        project_name: &str,
        id: &TaskId,
        now: SystemTime,
        reason: &str,
        expected_version: Option<u64>,
    ) -> Option<Task> {
        let outcome = self.with_tasks_mut(|tasks| {
            let index = tasks
                .iter()
                .position(|task| task.project_name == project_name && task.id == *id)?;
            if let Some(expected) = expected_version {
                let task = &tasks[index];
                let still_due = task.version == expected
                    && task.status == TaskStatus::Waiting
                    && task.waiting_on.as_ref().is_some_and(|wait| {
                        wait.kind == Some(WaitingKind::User)
                            && wait
                                .due
                                .as_ref()
                                .is_some_and(|due| due.ran_at.is_none() && due.at <= now)
                    });
                if !still_due {
                    return None;
                }
            }
            let prior = tasks[index].status;
            let blocker = tasks[index].id.clone();
            {
                let task = &mut tasks[index];
                if let Some(wait) = task.waiting_on.as_mut() {
                    wait.expired_at = Some(now);
                }
                append_words(task, reason);
                task.status = TaskStatus::Canceled;
                task.version = task.version.saturating_add(1);
                task.updated_at = now;
                self.persist_task(task);
            }
            let resolution = self.resolve_waiters_in(tasks, project_name, &[blocker], now);
            for released in &resolution.released {
                self.record_transition(
                    project_name,
                    &released.id,
                    Some(TaskStatus::Waiting),
                    TaskStatus::Pending,
                    By::System,
                );
            }
            // The row's own transition is recorded in the same critical
            // section that persisted the expiry, after any release
            // transitions, so no concurrent move can land its newer
            // transition first and leave the older one last in history.
            self.record_transition(
                project_name,
                &tasks[index].id,
                Some(prior),
                tasks[index].status,
                By::System,
            );
            let wait_on =
                tasks[index].waiting_on.as_ref().map(|wait| wait.on.clone()).unwrap_or_default();
            Some((tasks[index].clone(), resolution, wait_on))
        })?;
        let (task, resolution, wait_on) = outcome;
        // Test-only: a fresh wait can land right after the tasks lock drops;
        // the released rows' transitions and the row's own transition were
        // already recorded under the lock, so this window cannot interleave a
        // stale transition.
        #[cfg(any(test, feature = "testing"))]
        {
            let hook = self.move_interleave.lock().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        // A deadline's cancel is a terminal move like any other: the row's
        // estimate asks ended with it, so a reopen asks again.
        self.forget_estimate_chases(project_name, &task.id);
        let mut ended: Vec<(TaskId, Vec<TaskId>)> = vec![(task.id.clone(), wait_on)];
        // A released waiter's legacy subject-less WaitStall entry belongs to
        // the wait the release cleared, so it goes with it.
        for released in &resolution.released {
            ended.push((released.id.clone(), Vec::new()));
        }
        self.forget_wait_stalls(project_name, &resolution.removed_pairs, &ended);
        self.announce_tasks_changed(project_name);
        Some(task)
    }

    /// Re-arm an ask's deadline one period out (the `reask` default). The
    /// drive names the version it read: a row that moved, was answered or
    /// was retimed since the snapshot is left untouched.
    pub(crate) fn rearm_ask(
        &self,
        project_name: &str,
        id: &TaskId,
        next_at: SystemTime,
        expected_version: u64,
    ) -> bool {
        let changed = self.with_tasks_mut(|tasks| {
            let Some(task) =
                tasks.iter_mut().find(|task| task.project_name == project_name && task.id == *id)
            else {
                return false;
            };
            if task.version != expected_version || task.status != TaskStatus::Waiting {
                return false;
            }
            let Some(due) = task.waiting_on.as_mut().and_then(|wait| {
                let due = wait.due.as_mut()?;
                (wait.kind == Some(WaitingKind::User) && due.ran_at.is_none()).then_some(due)
            }) else {
                return false;
            };
            due.at = next_at;
            due.ran_at = None;
            task.version = task.version.saturating_add(1);
            self.persist_task(task);
            true
        });
        // A client drawing `due at X` must hear the new deadline.
        if changed {
            self.announce_tasks_changed(project_name);
        }
        changed
    }

    /// Record that an ask's deadline default ran (the `escalate` default,
    /// which keeps the ask waiting). The drive names the version it read: a
    /// row that moved, was answered or was retimed since the snapshot is
    /// left untouched.
    pub(crate) fn mark_ask_default_ran(
        &self,
        project_name: &str,
        id: &TaskId,
        now: SystemTime,
        expected_version: u64,
    ) -> bool {
        let changed = self.with_tasks_mut(|tasks| {
            let Some(task) =
                tasks.iter_mut().find(|task| task.project_name == project_name && task.id == *id)
            else {
                return false;
            };
            if task.version != expected_version || task.status != TaskStatus::Waiting {
                return false;
            }
            let Some(due) = task.waiting_on.as_mut().and_then(|wait| {
                let due = wait.due.as_mut()?;
                (wait.kind == Some(WaitingKind::User) && due.ran_at.is_none()).then_some(due)
            }) else {
                return false;
            };
            due.ran_at = Some(now);
            task.version = task.version.saturating_add(1);
            self.persist_task(task);
            true
        });
        // The deadline moved to `ran`: a client drawing it must hear that.
        if changed {
            self.announce_tasks_changed(project_name);
        }
        changed
    }

    /// The user's approval of a row waiting on their look: the wait
    /// clears, the verify gate is satisfied, and the row completes - a
    /// root closing its tree like any completion.
    pub(crate) fn approve_task(
        &self,
        project_name: &str,
        id: &TaskId,
    ) -> Result<Option<Task>, MoveError> {
        self.move_task(project_name, id, By::User, false, None, |task| {
            if task.status != TaskStatus::Waiting
                || !task.waiting_on.as_ref().is_some_and(|wait| wait.verification)
            {
                return Err(MoveError::NotWaitingVerification);
            }
            task.waiting_on = None;
            task.verify = Some(Verify::None);
            task.status = TaskStatus::Completed;
            Ok(())
        })
    }

    /// Re-raise a row waiting on the user: stamp a fresh raise time so the
    /// person's wait notification fires again while the wait keeps its own
    /// start (`since`). No status transition and no history row are written.
    /// Parked waits, and waits with an active snooze, are the person's or
    /// the orchestrator's deferral and are refused; an expired snooze does
    /// not block a re-raise. A missing id answers `Ok(None)`, the
    /// mapping the board verbs share.
    /// The unversioned door the tests drive; every production caller names
    /// the version it read.
    #[cfg(test)]
    pub(crate) fn raise_user_wait(
        &self,
        project_name: &str,
        id: &TaskId,
        caller: &SessionSlot,
        now: SystemTime,
    ) -> Result<Option<Task>, MoveError> {
        self.raise_user_wait_at_version(project_name, id, caller, None, now)
    }

    /// `Workspace::raise_user_wait` with the version the caller read.
    pub(crate) fn raise_user_wait_at_version(
        &self,
        project_name: &str,
        id: &TaskId,
        caller: &SessionSlot,
        expected_version: Option<u64>,
        now: SystemTime,
    ) -> Result<Option<Task>, MoveError> {
        if caller.label() != crate::ORCHESTRATOR_LABEL {
            return Err(MoveError::RaiseOrchestratorOnly);
        }
        let outcome = self.with_tasks_mut(|tasks| {
            let index = match find_task_index(tasks, project_name, id) {
                Ok(index) => index,
                Err(IdError::NotFound) => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            if let Some(expected) = expected_version
                && tasks[index].version != expected
            {
                return Err(MoveError::VersionMismatch { expected, current: tasks[index].version });
            }
            let (parked, snoozed) = {
                let task = &tasks[index];
                if task.status != TaskStatus::Waiting || !parked_on_user(task) {
                    return Err(MoveError::RaiseNotUserWait);
                }
                let Some(wait) = task.waiting_on.as_ref() else {
                    return Err(MoveError::RaiseNotUserWait);
                };
                (wait.parked, snooze_active(wait, task.updated_at, now))
            };
            if parked {
                return Err(MoveError::RaiseParkedWait);
            }
            if snoozed {
                return Err(MoveError::RaiseSnoozedWait);
            }
            if let Some(wait) = tasks[index].waiting_on.as_mut() {
                wait.raised_at = Some(now);
            }
            tasks[index].version = tasks[index].version.saturating_add(1);
            tasks[index].updated_at = now;
            self.persist_task(&tasks[index]);
            Ok(Some(tasks[index].clone()))
        })?;
        if outcome.is_some() {
            self.announce_tasks_changed(project_name);
        }
        Ok(outcome)
    }

    /// The user sends a verified row back: it returns to its owner in
    /// progress, and the words land in the detail - the reason a row was
    /// sent back is the record, not a counter.
    pub(crate) fn send_back_task(
        &self,
        project_name: &str,
        id: &TaskId,
        words: &str,
    ) -> Result<Option<Task>, MoveError> {
        self.move_task(project_name, id, By::User, false, None, |task| {
            if task.status != TaskStatus::Waiting
                || !task.waiting_on.as_ref().is_some_and(|wait| wait.verification)
            {
                return Err(MoveError::NotWaitingVerification);
            }
            task.waiting_on = None;
            task.status = TaskStatus::InProgress;
            append_words(task, words);
            Ok(())
        })
    }

    /// Answer a row waiting on an ask: the value the kind needed, when, and
    /// the note the person left. The record is the row's own and nothing
    /// else is written to it; the row resumes in progress. A teaching's
    /// answer also writes the project policy note its class is settled by.
    pub(crate) fn answer_decision(
        &self,
        project_name: &str,
        id: &TaskId,
        by: By,
        value: AnswerValue,
        note: Option<&str>,
        lesson: Option<&str>,
    ) -> Result<Option<Task>, MoveError> {
        self.answer_decision_at_version(project_name, id, by, value, note, lesson, None)
    }

    /// `Workspace::answer_decision` with the version the caller read.
    pub(crate) fn answer_decision_at_version(
        &self,
        project_name: &str,
        id: &TaskId,
        by: By,
        value: AnswerValue,
        note: Option<&str>,
        lesson: Option<&str>,
        expected: Option<u64>,
    ) -> Result<Option<Task>, MoveError> {
        let at = SystemTime::now();
        let lesson = lesson.map(str::trim).filter(|lesson| !lesson.is_empty());
        let moved = self.move_task(project_name, id, by, false, expected, |task| {
            // An answer is the ask's own door: a resource or dependency
            // wait is resumed by an update, not by recording a value
            // nobody asked for.
            let on_user = task
                .waiting_on
                .as_ref()
                .is_some_and(|wait| !wait.verification && wait.kind == Some(WaitingKind::User));
            if task.status != TaskStatus::Waiting || !on_user {
                return Err(MoveError::NotWaitingQuestion);
            }
            match task.request.as_mut() {
                Some(request) => {
                    // A decision's choice is named against its own options
                    // first, so the refusal quotes the value the person gave
                    // rather than only the kind's shape.
                    if let (AskKind::Decision, AnswerValue::Choice(choice)) = (request.kind, &value)
                        && !request.options.is_empty()
                        && !request.options.iter().any(|option| option == choice)
                    {
                        return Err(MoveError::NotAnOption(choice.clone()));
                    }
                    // **The value must be the shape the kind needs**: an
                    // option list cannot answer a clarification, and a
                    // teaching without its lesson writes no policy. A
                    // teaching whose `text` arrived but whose `lesson` did
                    // not hears the lesson named, not the text it already
                    // gave.
                    if !request.answer_fits(&value, lesson) {
                        let need = if request.kind == AskKind::Teaching && lesson.is_none() {
                            "a teaching takes `lesson` as well as `text`: the lesson is the \
                             policy note its class is settled by"
                                .to_owned()
                        } else {
                            answer_shape_need(request.kind)
                        };
                        return Err(MoveError::AnswerShape(need));
                    }
                    // **A teaching's policy note lands before the row
                    // resumes**, so an answer that reports success has its
                    // note stored rather than only logged.
                    if request.kind == AskKind::Teaching
                        && let (Some(class), Some(lesson)) = (request.class.as_deref(), lesson)
                        && self.settle_policy(project_name, class, lesson, &task.id).is_none()
                    {
                        return Err(MoveError::PolicyWriteFailed(class.to_owned()));
                    }
                    // The record is the answer and nothing more: the value
                    // the kind returned, when, and the note. A second
                    // answer to the same ask is refused by the wait check
                    // above, because answering resumes the row.
                    request.answer = Some(Answer {
                        value,
                        note: note
                            .map(str::trim)
                            .filter(|note| !note.is_empty())
                            .map(str::to_owned),
                        lesson: lesson.map(str::to_owned),
                        at,
                    });
                }
                // A row written before the record: the words are the
                // answer, and they land in the detail as they always did.
                None => append_words(task, &value_words(&value)),
            }
            task.waiting_on = None;
            task.status = TaskStatus::InProgress;
            Ok(())
        })?;
        Ok(moved)
    }

    /// Stamp `project`'s board as looked at - the window's opening, or the
    /// person answering an ask. Server-side so every client agrees.
    pub(crate) fn record_board_seen(&self, project_name: &str, at: SystemTime) {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else { return };
        if let Err(error) = crate::store::board_seen::record(db, project_name, at) {
            tracing::error!(
                target: "forge_workspace::tasks",
                event_name = "board_seen_write_failed",
                project = %project_name,
                %error,
                "recording the board's last-look stamp failed",
            );
        }
    }

    /// When `project`'s board was last looked at.
    pub fn last_board_seen(&self, project_name: &str) -> Option<SystemTime> {
        let guard = self.db.lock();
        let db = guard.as_ref()?;
        match crate::store::board_seen::last_seen(db, project_name) {
            Ok(seen) => seen,
            Err(error) => {
                tracing::error!(
                    target: "forge_workspace::tasks",
                    event_name = "board_seen_read_failed",
                    project = %project_name,
                    %error,
                    "reading the board's last-look stamp failed; the digest reads as unread",
                );
                None
            }
        }
    }

    /// What changed on `project`'s board since `since`: rows that moved,
    /// rows that ended, asks that expired, and linked pull requests merged.
    /// The window's digest strip is one line each of these counts.
    pub fn board_delta(
        &self,
        project_name: &str,
        since: Option<SystemTime>,
    ) -> crate::board::BoardDelta {
        use crate::board::DeltaItem;
        let since = since.unwrap_or(SystemTime::UNIX_EPOCH);
        let mut tasks = self.tasks_for_project(project_name);
        // **A row the store archived is still a row that moved.** A tree
        // close archives its rows at once and retention takes the rest, so a
        // digest that read only the live set would report a finished epic as
        // nothing at all - the very absence the strip exists to disprove.
        let mut refused = None;
        match self.archived_tasks_for_project_checked(project_name) {
            Ok(archived) => {
                for task in archived {
                    if !tasks.iter().any(|live| live.id == task.id) {
                        tasks.push(task);
                    }
                }
            }
            Err(error) => {
                tracing::warn!(
                    target: "forge_workspace::tasks",
                    event_name = "board_delta_archive_read_failed",
                    project = %project_name,
                    %error,
                    "the archive could not be read; the digest counts the live rows only",
                );
                refused =
                    Some("the archive could not be read; the counts are live rows only".to_owned());
            }
        }
        let history = {
            let guard = self.db.lock();
            guard.as_ref().map_or_else(Vec::new, |db| {
                crate::store::task_history::list_for_project(db, project_name).unwrap_or_default()
            })
        };
        let after = |at: SystemTime| at > since;
        let find = |id: &TaskId| tasks.iter().find(|task| task.id == *id);
        // **One item per row**, newest first: the line that counts a move
        // opens onto the rows it counts, not onto every transition.
        let mut moved: Vec<DeltaItem> = Vec::new();
        let mut landed: Vec<DeltaItem> = Vec::new();
        let mut moved_seen: HashSet<TaskId> = HashSet::new();
        let mut landed_seen: HashSet<TaskId> = HashSet::new();
        for step in history.iter().rev().filter(|step| after(step.at)) {
            let Some(task) = find(&step.task_id) else { continue };
            if step.to.is_terminal() {
                if landed_seen.insert(step.task_id.clone()) {
                    landed.push(DeltaItem {
                        id: Some(step.task_id.as_str().to_owned()),
                        subject: task.subject.clone(),
                        word: status_word(step.to).to_owned(),
                        at: step.at,
                    });
                }
                continue;
            }
            if !moved_seen.insert(step.task_id.clone()) {
                continue;
            }
            // A resumed ask carries its answer: a resolved one draws as
            // answered, with the value it returned.
            let answered = task
                .request
                .as_ref()
                .and_then(|request| request.answer.as_ref())
                .filter(|answer| after(answer.at));
            let word = match answered {
                Some(answer) => format!("answered: {}", value_words(&answer.value)),
                None => format!("moved to {}", status_word(step.to)),
            };
            moved.push(DeltaItem {
                id: Some(step.task_id.as_str().to_owned()),
                subject: task.subject.clone(),
                word,
                at: step.at,
            });
        }
        // The asks whose deadline ended them keep their record and draw as
        // expired, never as a canceled row only.
        let expired: Vec<DeltaItem> = tasks
            .iter()
            .filter_map(|task| {
                let at = task
                    .waiting_on
                    .as_ref()
                    .and_then(|wait| wait.expired_at)
                    .filter(|at| after(*at))?;
                Some(DeltaItem {
                    id: Some(task.id.as_str().to_owned()),
                    subject: task.subject.clone(),
                    word: "expired: no answer by its deadline, and its record stays".to_owned(),
                    at,
                })
            })
            .collect();
        let merged: Vec<DeltaItem> = tasks
            .iter()
            .flat_map(|task| task.links.iter().map(move |link| (task, link)))
            .filter(|(_, link)| {
                link.kind == LinkKind::Pr && link.state.as_deref() == Some("merged")
            })
            .filter_map(|(task, link)| {
                let at = link
                    .last_check
                    .as_ref()
                    .and_then(|check| check.changed_at)
                    .filter(|at| after(*at))?;
                Some(DeltaItem {
                    id: Some(task.id.as_str().to_owned()),
                    subject: task.subject.clone(),
                    word: format!("{} merged", link.label.as_deref().unwrap_or(&link.target)),
                    at,
                })
            })
            .collect();
        crate::board::BoardDelta {
            moved: moved.len(),
            landed: landed.len(),
            expired: expired.len(),
            merged: merged.len(),
            moved_items: moved,
            landed_items: landed,
            expired_items: expired,
            merged_items: merged,
            refused,
        }
    }

    /// Whether a policy note settles `class` for `project`.
    pub(crate) fn policy_settles(&self, project_name: &str, class: &str) -> bool {
        self.policy_note(project_name, class).is_some()
    }

    /// The note `project` holds for `class`, when it has settled one.
    fn policy_note(
        &self,
        project_name: &str,
        class: &str,
    ) -> Option<crate::store::policy::PolicyNote> {
        let guard = self.db.lock();
        let db = guard.as_ref()?;
        match crate::store::policy::get_for_class(db, project_name, class) {
            Ok(note) => note,
            Err(error) => {
                tracing::error!(
                    target: "forge_workspace::tasks",
                    event_name = "policy_read_failed",
                    project = %project_name,
                    class = %class,
                    %error,
                    "reading a project's policy note failed; the class reads as unsettled",
                );
                None
            }
        }
    }

    /// Write the policy note that settles `class` - a teaching's answer, or
    /// the orchestrator's own `tasks__policy` write - and return it. A missing or
    /// failed store answers `None`, and the teaching's answer door refuses
    /// on it: a success that left the lesson on nothing is not one.
    pub(crate) fn settle_policy(
        &self,
        project_name: &str,
        class: &str,
        text: &str,
        source_task: &TaskId,
    ) -> Option<crate::store::policy::PolicyNote> {
        let guard = self.db.lock();
        let db = guard.as_ref()?;
        let note = crate::store::policy::PolicyNote {
            id: uuid::Uuid::new_v4().to_string(),
            project_name: project_name.to_owned(),
            class: class.to_owned(),
            text: text.to_owned(),
            source_task: source_task.as_str().to_owned(),
            at: SystemTime::now(),
        };
        match crate::store::policy::append(db, &note) {
            Ok(()) => Some(note),
            Err(error) => {
                tracing::error!(
                    target: "forge_workspace::tasks",
                    event_name = "policy_write_failed",
                    project = %project_name,
                    class = %class,
                    %error,
                    "writing the policy note failed; the teaching's answer is refused rather \
                     than stored without its note",
                );
                None
            }
        }
    }

    /// `project`'s settled policy notes, by class.
    ///
    /// A store that cannot be reached is an error, not an empty set: an
    /// empty set reads as "this project has no policy", a claim the caller
    /// cannot make when the store did not answer. The spawn path logs and
    /// continues without notes; the `tasks__policy` read surfaces the error.
    pub(crate) fn policy_notes_for_project(
        &self,
        project_name: &str,
    ) -> anyhow::Result<Vec<crate::store::policy::PolicyNote>> {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else {
            anyhow::bail!("the policy store is unavailable this run");
        };
        crate::store::policy::list_for_project(db, project_name)
    }

    /// Move a row in its queue: `Top` above everything, `Up` and `Down`
    /// one place, and `Before` where a drag landed - directly above the row
    /// it was dropped on, or the end of the queue when it names none. The
    /// whole queue is renumbered in one write, so the order a reader sees is
    /// the order the next read returns. The bool says whether the row's
    /// place changed: a pick-up-and-put-back lands the same position.
    pub(crate) fn rank_task(
        &self,
        project_name: &str,
        id: &TaskId,
        to: RankMove,
    ) -> Result<Option<(Task, bool)>, MoveError> {
        let at = SystemTime::now();
        let outcome = self.with_tasks_mut(|tasks| {
            let index = tasks.iter().position(|t| t.id == *id && t.project_name == project_name)?;
            // The queue: this project's rows in the order the board reads
            // them (rank, then creation).
            let mut queue: Vec<usize> = tasks
                .iter()
                .enumerate()
                .filter(|(_, t)| t.project_name == project_name)
                .map(|(i, _)| i)
                .collect();
            queue.sort_by_key(|i| (tasks[*i].rank.unwrap_or(i64::MAX), tasks[*i].created_at));
            let position = queue.iter().position(|i| *i == index)?;
            let moved = queue.remove(position);
            let target = match to {
                // A drag's drop position: the row to sit above, looked up in
                // the queue the removal leaves, so a drag downwards and one
                // upwards land alike.
                RankMove::Before(before) => before
                    .as_deref()
                    .and_then(|id| queue.iter().position(|i| tasks[*i].id.as_str() == id))
                    .unwrap_or(queue.len()),
                RankMove::Top => 0,
                RankMove::Up => position.saturating_sub(1),
                // The queue is one shorter for the row that just left it.
                RankMove::Down => (position + 1).min(queue.len()),
            };
            let changed = target != position;
            queue.insert(target, moved);
            for (rank, i) in queue.iter().enumerate() {
                tasks[*i].rank = Some(i64::try_from(rank).unwrap_or(i64::MAX));
                tasks[*i].version = tasks[*i].version.saturating_add(1);
            }
            tasks[index].updated_at = at;
            // The queue was renumbered: one write per row it holds.
            for i in &queue {
                self.persist_task(&tasks[*i]);
            }
            Some((tasks[index].clone(), changed))
        });
        if outcome.is_some() {
            self.announce_tasks_changed(project_name);
        }
        Ok(outcome)
    }

    /// Give a row an owner, or take it back. The returned record carries
    /// the owner it had before, read under the same lock as the write so a
    /// concurrent claim cannot slip between the two.
    pub(crate) fn assign_task(
        &self,
        project_name: &str,
        id: &TaskId,
        owner: Option<SessionSlot>,
    ) -> Result<Option<(Task, Option<SessionSlot>)>, MoveError> {
        let mut prior = None;
        let moved = self.move_task(project_name, id, By::User, false, None, |task| {
            prior.clone_from(&task.owner);
            task.owner = owner;
            Ok(())
        })?;
        Ok(moved.map(|task| (task, prior)))
    }

    /// Claim a row by id: owner and in_progress land in one write, and the
    /// claim is refused - by name - for a row a live seat holds, a row
    /// that is not ready (pending, nothing waiting on it, not reserved),
    /// or a caller already working another row. Epics are unchanged: a
    /// claim names the row it wants.
    /// The unversioned door the tests drive; every production caller names
    /// the version it read.
    #[cfg(test)]
    pub(crate) fn claim_task(
        &self,
        project_name: &str,
        slot: &SessionSlot,
        id: &TaskId,
    ) -> Result<Task, ClaimError> {
        self.claim_task_at_version(project_name, slot, id, None)
    }

    /// `Workspace::claim_task` with the version the caller read.
    pub(crate) fn claim_task_at_version(
        &self,
        project_name: &str,
        slot: &SessionSlot,
        id: &TaskId,
        expected: Option<u64>,
    ) -> Result<Task, ClaimError> {
        let outcome = self.with_tasks_mut(|tasks| {
            let already = tasks.iter().any(|t| {
                t.project_name == project_name
                    && t.status == TaskStatus::InProgress
                    && t.owner.as_ref().map(SessionSlot::label) == Some(slot.label())
            });
            if already {
                return Err(ClaimError::AlreadyWorking);
            }
            let index = find_task_index(tasks, project_name, id)?;
            if let Some(expected) = expected
                && tasks[index].version != expected
            {
                return Err(ClaimError::VersionMismatch {
                    expected,
                    current: tasks[index].version,
                });
            }
            // The three ways a row can be unclaimable are named apart: a
            // reserved pick is the user's, a row in another state is not
            // startable, and a waiting row is already in play.
            if tasks[index].reserved.is_some() {
                return Err(ClaimError::Reserved);
            }
            if tasks[index].waiting_on.is_some() {
                return Err(ClaimError::Waiting);
            }
            if !tasks[index].is_ready() {
                return Err(ClaimError::NotPending(tasks[index].status));
            }
            let holder = tasks[index].owner.clone();
            if let Some(holder) = holder
                && holder.label() != slot.label()
                && self.seat_is_live(&holder)
            {
                return Err(ClaimError::OwnedByLiveSeat(holder.label().to_owned()));
            }
            let prior = tasks[index].status;
            tasks[index].owner = Some(slot.clone());
            tasks[index].status = TaskStatus::InProgress;
            tasks[index].version = tasks[index].version.saturating_add(1);
            tasks[index].updated_at = SystemTime::now();
            self.persist_task(&tasks[index]);
            Ok((tasks[index].clone(), prior))
        });
        let (task, prior) = outcome?;
        self.record_transition(
            project_name,
            &task.id,
            Some(prior),
            task.status,
            By::Seat(slot.clone()),
        );
        self.announce_tasks_changed(project_name);
        Ok(task)
    }

    /// Put a row the caller owns into `waiting`, stating what it waits on.
    /// The unversioned door the tests drive; every production caller names
    /// the version it read.
    #[cfg(test)]
    pub(crate) fn wait_task(
        &self,
        project_name: &str,
        id: &TaskId,
        slot: &SessionSlot,
        kind: WaitingKind,
        detail: Option<String>,
        on: Option<&TaskId>,
    ) -> Result<Task, MoveError> {
        let blockers: Vec<TaskId> = on.cloned().into_iter().collect();
        self.wait_task_recording(
            project_name,
            id,
            slot,
            kind,
            detail,
            None,
            &blockers,
            None,
            None,
            None,
        )
    }

    /// The unversioned orchestrator-wait door the tests drive: the question is the
    /// ask, and the row is the caller's own.
    #[cfg(test)]
    pub(crate) fn wait_orchestrator_task(
        &self,
        project_name: &str,
        id: &TaskId,
        slot: &SessionSlot,
        question: Option<&str>,
        expected: Option<u64>,
    ) -> Result<Task, MoveError> {
        self.wait_task_at_version(
            project_name,
            id,
            slot,
            WaitingKind::Orchestrator,
            None,
            question.map(str::to_owned),
            &[],
            expected,
        )
    }

    /// `Workspace::wait_task` with the version the caller read.
    pub(crate) fn wait_task_at_version(
        &self,
        project_name: &str,
        id: &TaskId,
        slot: &SessionSlot,
        kind: WaitingKind,
        detail: Option<String>,
        question: Option<String>,
        on: &[TaskId],
        expected: Option<u64>,
    ) -> Result<Task, MoveError> {
        self.wait_task_recording(
            project_name,
            id,
            slot,
            kind,
            detail,
            question,
            on,
            None,
            None,
            expected,
        )
    }

    /// `Workspace::wait_request_task_at_version` for a decision, without a
    /// version: the unversioned door the tests drive.
    #[cfg(test)]
    pub(crate) fn wait_decision_task(
        &self,
        project_name: &str,
        id: &TaskId,
        slot: &SessionSlot,
        detail: Option<String>,
        question: String,
        options: Vec<String>,
    ) -> Result<Task, MoveError> {
        self.wait_request_task_at_version(
            project_name,
            id,
            slot,
            detail,
            Request { kind: AskKind::Decision, question, options, class: None, answer: None },
            None,
            None,
        )
    }

    /// The ask door for any kind on the person: the request record the
    /// facade built, and the deadline that runs if it is ignored.
    pub(crate) fn wait_request_task_at_version(
        &self,
        project_name: &str,
        id: &TaskId,
        slot: &SessionSlot,
        detail: Option<String>,
        request: Request,
        due: Option<Deadline>,
        expected: Option<u64>,
    ) -> Result<Task, MoveError> {
        // **A settled class is not asked again.** The policy note that
        // settles it is quoted, so the asker reads the answer it already
        // has rather than re-raising the class.
        if let Some(class) = request.class.as_deref()
            && let Some(note) = self.policy_note(project_name, class)
        {
            return Err(MoveError::PolicySettled { class: class.to_owned(), text: note.text });
        }
        self.wait_task_recording(
            project_name,
            id,
            slot,
            WaitingKind::User,
            detail,
            None,
            &[],
            Some(request),
            due,
            expected,
        )
    }

    fn wait_task_recording(
        &self,
        project_name: &str,
        id: &TaskId,
        slot: &SessionSlot,
        kind: WaitingKind,
        detail: Option<String>,
        question: Option<String>,
        on: &[TaskId],
        request: Option<Request>,
        due: Option<Deadline>,
        expected: Option<u64>,
    ) -> Result<Task, MoveError> {
        // **An orchestrator wait's ask is data, or none for a hand-over.** A
        // stated question is trimmed and bounded; a missing or blank one is
        // the hand-over shape, held to the cut's merge or close, and stored
        // as no question. No other kind carries one.
        let question = if kind == WaitingKind::Orchestrator {
            question
                .map(|question| question.trim().to_owned())
                .filter(|question| !question.is_empty())
                .map(|question| {
                    if question.chars().count() > MAX_QUESTION {
                        Err(MoveError::OrchestratorWaitQuestionTooLong(question.chars().count()))
                    } else {
                        Ok(question)
                    }
                })
                .transpose()?
        } else {
            if question.is_some() {
                return Err(MoveError::QuestionNeedsAnOrchestratorWait);
            }
            None
        };
        let at = SystemTime::now();
        let outcome = self.with_tasks_mut(|tasks| {
            let index = find_task_index(tasks, project_name, id)?;
            if let Some(expected) = expected
                && tasks[index].version != expected
            {
                return Err(MoveError::VersionMismatch { expected, current: tasks[index].version });
            }
            let owner = tasks[index].owner.as_ref().map(SessionSlot::label).map(str::to_owned);
            // **The project orchestrator may raise a user ask on any owned row
            // in its project, a thread's own row included.** The row stays its
            // owner's, and that owner is the seat that records any answer the
            // user gives and, once the waiting period passes unanswered with a
            // default that initiates the direct ask (`escalate` or `reask`),
            // or when the drive names the acknowledgement as forgotten, puts
            // the question to the user directly; an `expire` default ends the
            // row canceled. Every other wait stays the holder's own to state.
            let orchestrator_user_wait = kind == WaitingKind::User
                && owner.is_some()
                && slot.is_orchestrator()
                && slot.project() == project_name;
            if owner.as_deref() != Some(slot.label()) && !orchestrator_user_wait {
                return Err(MoveError::NotOwner);
            }
            // The kind is checked before any id resolves, so a
            // non-dependency wait naming an unknown id still hears its own
            // kind; then every stated id resolves, dedupes, sorts and is
            // validated against self, terminal rows and dependency cycles,
            // all under the lock so no blocker can end between check and
            // write.
            if kind != WaitingKind::Dependency && !on.is_empty() {
                return Err(MoveError::BlockersNeedADependency(kind));
            }
            // The raw-id cap is checked before any id resolves, after a
            // cheap dedupe of the stated ids, so an oversized array cannot
            // stall the tasks lock with one project scan per entry. Prefix
            // collapse only shrinks the distinct count, so the post-resolve
            // cap below is a defensive invariant that cannot fire after this
            // raw-deduped cap.
            let mut stated_ids: Vec<&TaskId> = Vec::with_capacity(on.len());
            if kind == WaitingKind::Dependency {
                let mut seen: HashSet<&TaskId> = HashSet::new();
                for id in on {
                    if seen.insert(id) {
                        stated_ids.push(id);
                    }
                }
                if stated_ids.len() > MAX_DEPENDENCY_BLOCKERS {
                    return Err(MoveError::TooManyBlockers {
                        count: stated_ids.len(),
                        max: MAX_DEPENDENCY_BLOCKERS,
                    });
                }
            }
            let mut blockers: Vec<TaskId> = Vec::with_capacity(stated_ids.len());
            for stated in stated_ids {
                let blocker_index = match find_task_index(tasks, project_name, stated) {
                    Ok(found) => found,
                    Err(IdError::NotFound) => {
                        return Err(MoveError::BlockerNotFound(stated.clone()));
                    }
                    Err(error @ IdError::Ambiguous(_)) => return Err(error.into()),
                };
                blockers.push(tasks[blocker_index].id.clone());
            }
            blockers.sort();
            blockers.dedup();
            if kind == WaitingKind::Dependency {
                if blockers.is_empty() {
                    return Err(MoveError::DependencyNeedsBlockers);
                }
                if blockers.len() > MAX_DEPENDENCY_BLOCKERS {
                    return Err(MoveError::TooManyBlockers {
                        count: blockers.len(),
                        max: MAX_DEPENDENCY_BLOCKERS,
                    });
                }
                if blockers.contains(&tasks[index].id) {
                    return Err(MoveError::DependencyWaitOnItself(tasks[index].id.clone()));
                }
                // One project id map serves the terminal check and the cycle
                // walk: no linear scan of the task set per blocker or node.
                let by_id: HashMap<&TaskId, usize> = {
                    let mut map = HashMap::new();
                    for (held_index, task) in tasks.iter().enumerate() {
                        if task.project_name == project_name {
                            map.entry(&task.id).or_insert(held_index);
                        }
                    }
                    map
                };
                for blocker in &blockers {
                    if let Some(&held_index) = by_id.get(blocker)
                        && tasks[held_index].status.is_terminal()
                    {
                        return Err(MoveError::BlockerEnded {
                            id: blocker.clone(),
                            status: tasks[held_index].status,
                        });
                    }
                }
                let target = tasks[index].id.clone();
                for blocker in &blockers {
                    if let Some(mut path) = dependency_path_from(tasks, &by_id, blocker, &target) {
                        path.insert(0, target.clone());
                        return Err(MoveError::DependencyCycle(path));
                    }
                }
            }
            // **Every park on the user is an ask or a look.** A bare `user`
            // wait has nothing to answer and no approve door; looks are
            // minted by their own park paths, never through this door.
            if kind == WaitingKind::User && request.is_none() {
                return Err(MoveError::BareUserWait);
            }
            let prior = tasks[index].status;
            // **A repeated identical wait is the same wait**: keep its start,
            // so its age and a notification's identity do not move under a
            // caller re-stating what the row already holds. The whole ask is
            // compared - its kind, question, options and class - so a
            // materially reworked decision is a new wait, and so is one whose
            // stated deadline changed for a different period or default: a
            // new deadline re-times the ask rather than repeating it.
            let same = tasks[index].waiting_on.as_ref().filter(|wait| {
                // A spent wait is not the same wait: re-raising an
                // identical ask after its expiry restarts the wait rather
                // than inheriting the old ask's age. A wait on a terminal
                // row is never the same wait either: its deadline's default
                // already ran (an expire cancels the row and keeps the wait
                // for the record), and a restate must start a fresh ask
                // rather than revive a spent deadline.
                !tasks[index].status.is_terminal()
                    && wait.expired_at.is_none()
                    && wait.kind == Some(kind)
                    && wait.detail.as_deref() == detail.as_deref()
                    && wait.question.as_deref() == question.as_deref()
                    && {
                        let mut held = wait.on.clone();
                        held.sort();
                        held.dedup();
                        held == blockers
                    }
                    && !wait.verification
                    && request.as_ref().map(|r| (r.kind, r.question.as_str(), &r.options, &r.class))
                        == tasks[index]
                            .request
                            .as_ref()
                            .map(|r| (r.kind, r.question.as_str(), &r.options, &r.class))
                    && due.as_ref().is_none_or(|stated| {
                        // A restated deadline is the same one when it names
                        // the same period and default. The instant cannot be
                        // compared: every restate mints a fresh `at` from
                        // now, so absolute equality would make a same-words
                        // restate a new wait every time.
                        wait.due.as_ref().is_some_and(|held| {
                            held.default == stated.default
                                && match (held.period_secs, stated.period_secs) {
                                    (Some(held), Some(stated)) => held == stated,
                                    // A record stored before periods were
                                    // carried: the default is the strongest
                                    // identity left, so a same-words restate
                                    // naming it is the same deadline.
                                    (None, Some(_)) => true,
                                    _ => held.at == stated.at,
                                }
                        })
                    })
            });
            // A wait stored before `since` existed keeps its creation, the
            // fallback `wait_started` reads, rather than restamping now and
            // making a legacy wait look new.
            let since = same.map_or(at, |wait| wait.since.unwrap_or(tasks[index].created_at));
            let parked = same.is_some_and(|wait| wait.parked);
            // A wait that is not the same wait is replaced: its prior
            // WaitStall entries are forgotten after the lock, with the
            // legacy subject-less one, so a restated wait cannot inherit a
            // stale cadence.
            let prior_on: Option<Vec<TaskId>> = if same.is_none() {
                tasks[index].waiting_on.as_ref().map(|wait| wait.on.clone())
            } else {
                None
            };
            tasks[index].waiting_on = Some(Waiting {
                kind: Some(kind),
                detail,
                on: blockers,
                verification: false,
                // The same wait restated keeps its start and its markers: a
                // re-plan park the owner re-states is still the chase's, the
                // owner's deferral on that same wait survives the restate
                // too, and a re-raise already in front of the person keeps
                // its stamp. A wait whose words changed is a new wait and
                // carries none of them.
                parked,
                replan: same.is_some_and(|wait| wait.replan),
                question,
                due: if let Some(held) = same {
                    // The same wait keeps the deadline it already held: a
                    // restate is not a re-timing, and a parked wait keeps a
                    // deadline the update door gave it before the park (a
                    // park takes no NEW deadline, not no deadline).
                    held.due
                } else if due.is_some() {
                    due
                } else {
                    (kind == WaitingKind::User).then(|| default_user_deadline(at))
                },
                // The reader's own state on the same ask travels with it: a
                // restate is not new information, so a seen or snoozed ask
                // is not silently put back in front of them.
                acknowledged_at: same.and_then(|wait| wait.acknowledged_at),
                raised_at: same.and_then(|wait| wait.raised_at),
                snoozed: same.and_then(|wait| wait.snoozed),
                expired_at: same.and_then(|wait| wait.expired_at),
                since: Some(since),
            });
            if let Some(request) = request {
                // A new ask replaces the last one: the record is the ask in
                // front of the person, not a history of asks.
                tasks[index].request = Some(request);
            }
            tasks[index].status = TaskStatus::Waiting;
            tasks[index].version = tasks[index].version.saturating_add(1);
            tasks[index].updated_at = at;
            self.persist_task(&tasks[index]);
            // The row's own transition is recorded in the same critical
            // section that persisted the wait, so no concurrent move can
            // land its newer transition first and leave the older one last
            // in history.
            if prior != TaskStatus::Waiting {
                self.record_transition(
                    project_name,
                    &tasks[index].id,
                    Some(prior),
                    TaskStatus::Waiting,
                    By::Seat(slot.clone()),
                );
            }
            Ok((tasks[index].clone(), prior_on))
        })?;
        let (task, prior_on) = outcome;
        // Test-only: a fresh move can land right after the tasks lock drops;
        // the row's own transition was already recorded under the lock, so
        // this window cannot interleave a stale transition.
        #[cfg(any(test, feature = "testing"))]
        {
            let hook = self.move_interleave.lock().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        if let Some(prior_on) = prior_on {
            self.forget_wait_stalls(project_name, &[], &[(task.id.clone(), prior_on)]);
        }
        self.announce_tasks_changed(project_name);
        Ok(task)
    }

    /// Remove every id in `blockers` from the waiting rows' `on` sets inside
    /// the caller's tasks lock. A non-empty remainder shrinks the wait
    /// (version + 1, updated_at = now, status stays Waiting); an empty
    /// remainder clears the wait and sets the row Pending with version + 1
    /// and updated_at = now. Each changed row is persisted here, in the same
    /// critical section as the write that ended or removed the blocker.
    ///
    /// Every waiting row whose `on` contains a blocker is matched whatever
    /// its kind: a wait stored before the kind split could carry `on` on
    /// another kind, and its blocker ending must release it as it did
    /// before. `blocks` derivation stays dependency-only.
    fn resolve_waiters_in(
        &self,
        tasks: &mut [Task],
        project_name: &str,
        blockers: &[TaskId],
        now: SystemTime,
    ) -> WaitResolution {
        let mut resolution = WaitResolution::default();
        if blockers.is_empty() {
            return resolution;
        }
        for task in tasks.iter_mut() {
            if task.project_name != project_name || task.status != TaskStatus::Waiting {
                continue;
            }
            let Some(wait) = task.waiting_on.as_mut() else { continue };
            let removed: Vec<TaskId> =
                wait.on.iter().filter(|id| blockers.contains(id)).cloned().collect();
            if removed.is_empty() {
                continue;
            }
            wait.on.retain(|id| !blockers.contains(id));
            let emptied = wait.on.is_empty();
            if emptied {
                task.waiting_on = None;
                task.status = TaskStatus::Pending;
            }
            task.version = task.version.saturating_add(1);
            task.updated_at = now;
            for blocker in removed {
                resolution.removed_pairs.push((task.id.clone(), blocker));
            }
            resolution.changed = true;
            if emptied {
                resolution.released.push(task.clone());
            }
            self.persist_task(task);
        }
        resolution
    }

    /// Remove `blocker` from every waiting dependency set in the project:
    /// an empty remainder releases the row, while a non-empty one shrinks
    /// the wait and keeps it. Returns the rows released, so the caller can
    /// message their owners. Test-only: production writers resolve inside
    /// their own critical section through `resolve_waiters_in`.
    #[cfg(test)]
    pub(crate) fn resolve_wait_on(&self, project_name: &str, blocker: &TaskId) -> Vec<Task> {
        let now = SystemTime::now();
        let resolution = self.with_tasks_mut(|tasks| {
            let resolution =
                self.resolve_waiters_in(tasks, project_name, std::slice::from_ref(blocker), now);
            for released in &resolution.released {
                self.record_transition(
                    project_name,
                    &released.id,
                    Some(TaskStatus::Waiting),
                    TaskStatus::Pending,
                    By::System,
                );
            }
            resolution
        });
        let ended: Vec<(TaskId, Vec<TaskId>)> =
            resolution.released.iter().map(|task| (task.id.clone(), Vec::new())).collect();
        self.forget_wait_stalls(project_name, &resolution.removed_pairs, &ended);
        if resolution.changed {
            self.announce_tasks_changed(project_name);
        }
        resolution.released
    }

    /// Forget the `WaitStall` chase rows a wait no longer owns: one for each
    /// (waiter, blocker) pair removed from a waiting set, and for every row
    /// that ended, was deleted, or was released the blockers its own wait
    /// named plus its legacy subject-less entry. Without this the per-blocker
    /// keying leaves one durable row per pair ever chased. The deduplicated
    /// set is dropped in one durable write, not one commit per pair.
    fn forget_wait_stalls(
        &self,
        project_name: &str,
        removed_pairs: &[(TaskId, TaskId)],
        ended: &[(TaskId, Vec<TaskId>)],
    ) {
        let mut keys: Vec<(TaskId, Option<String>)> = Vec::new();
        let mut seen: HashSet<(TaskId, Option<String>)> = HashSet::new();
        let mut push = |waiter: &TaskId, subject: Option<&str>| {
            let key = (waiter.clone(), subject.map(str::to_owned));
            if seen.insert(key.clone()) {
                keys.push(key);
            }
        };
        for (waiter, blocker) in removed_pairs {
            push(waiter, Some(blocker.as_str()));
        }
        for (waiter, blockers) in ended {
            for blocker in blockers {
                push(waiter, Some(blocker.as_str()));
            }
            push(waiter, None);
        }
        if keys.is_empty() {
            return;
        }
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else { return };
        let forgets: Vec<crate::store::task_chases::ForgetKey<'_>> = keys
            .iter()
            .map(|(waiter, subject)| crate::store::task_chases::ForgetKey {
                project: project_name,
                rung: ChaseRung::WaitStall,
                task_id: Some(waiter),
                subject: subject.as_deref(),
            })
            .collect();
        if let Err(error) = crate::store::task_chases::forget_many(db, &forgets) {
            let sample: Vec<String> = keys
                .iter()
                .take(4)
                .map(|(waiter, subject)| {
                    format!("{}:{}", waiter.as_str(), subject.as_deref().unwrap_or("-"))
                })
                .collect();
            tracing::error!(
                target: "forge_workspace::tasks",
                event_name = "chase_wait_stall_forget_failed",
                %project_name,
                count = forgets.len(),
                sample = %sample.join(", "),
                %error,
                "forgetting wait-stall chases failed; a restated wait may wait out its old \
                 cadence",
            );
        }
    }

    /// Whether a seat has something behind it right now: a registered
    /// domain or agent, or a live thread registry row.
    pub(crate) fn seat_is_live(&self, slot: &SessionSlot) -> bool {
        if self.domain_session_for(slot).is_some() || self.has_agent_for(slot) {
            return true;
        }
        let key = self
            .list_projects()
            .into_iter()
            .find(|view| view.name == slot.project())
            .map(|view| view.key);
        let Some(key) = key else { return false };
        self.list_live_threads(&key).iter().any(|entry| &entry.slot == slot)
    }

    /// Forget the estimate rungs recorded for a row: its end answered them,
    /// so a reopen must not treat a stale ask as still standing.
    fn forget_estimate_chases(&self, project_name: &str, id: &TaskId) {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else { return };
        let fired = match crate::store::task_chases::list_for_project(db, project_name) {
            Ok(fired) => fired,
            Err(error) => {
                tracing::error!(
                    target: "forge_workspace::tasks",
                    event_name = "chase_estimate_forget_read_failed",
                    %project_name,
                    task_id = %id.as_str(),
                    %error,
                    "reading the chase log to forget a closed row's asks failed",
                );
                return;
            }
        };
        for chase in fired.iter().filter(|chase| {
            chase.task_id.as_ref() == Some(id)
                && matches!(chase.rung, ChaseRung::EstimateNudge | ChaseRung::Escalate)
        }) {
            if let Err(error) = crate::store::task_chases::forget(
                db,
                project_name,
                chase.rung,
                Some(id),
                chase.subject.as_deref(),
            ) {
                tracing::error!(
                    target: "forge_workspace::tasks",
                    event_name = "chase_estimate_forget_failed",
                    %project_name,
                    task_id = %id.as_str(),
                    %error,
                    "forgetting a closed row's estimate chase failed; a reopen may read a stale ask",
                );
            }
        }
    }

    /// A row's worked time from the project's history, as the board reads
    /// it. `None` when the store cannot be read, so a caller leaves the row
    /// as it stands rather than acting on a number it does not have.
    fn worked_secs_of(&self, project_name: &str, task: &Task, now: SystemTime) -> Option<u64> {
        let guard = self.db.lock();
        let db = guard.as_ref()?;
        let history = crate::store::task_history::list_for_project(db, project_name).ok()?;
        Some(crate::board::worked_secs_of(task, &history, now))
    }

    /// Append one status transition to the durable history.
    fn record_transition(
        &self,
        project_name: &str,
        id: &TaskId,
        from: Option<TaskStatus>,
        to: TaskStatus,
        by: By,
    ) {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else { return };
        let transition = TaskTransition {
            task_id: id.clone(),
            project_name: project_name.to_owned(),
            from,
            to,
            at: SystemTime::now(),
            by,
        };
        if let Err(error) = crate::store::task_history::append(db, &[transition]) {
            tracing::error!(
                target: "forge_workspace::tasks",
                %error,
                "persisting task history failed; a move is missing from the history",
            );
        }
    }

    /// Remove the task `id` in `project_name` together with every
    /// descendant, persist, and return the records removed (empty when
    /// nothing was). Backs `tasks__delete`. The cascade happens here
    /// rather than at the call site so a parent can never be deleted out
    /// from under children that would then have nobody to close them.
    ///
    /// A tree holding a row waiting on the user - a verification park or
    /// a decision wait - is refused by name (#2251): removal would settle
    /// that row by deletion, an ask the update path refuses to unbind,
    /// complete, or drop without a reason. The check walks the whole
    /// cascade, so deleting the epic above the row is no way around it.
    /// The unversioned door the tests drive; every production caller names
    /// the version it read.
    #[cfg(test)]
    pub(crate) fn remove_task_tree(
        &self,
        project_name: &str,
        id: &TaskId,
    ) -> Result<Vec<Task>, MoveError> {
        self.remove_task_tree_at_version(project_name, id, None)
    }

    /// `Workspace::remove_task_tree` with the version the caller read.
    pub(crate) fn remove_task_tree_at_version(
        &self,
        project_name: &str,
        id: &TaskId,
        expected: Option<u64>,
    ) -> Result<Vec<Task>, MoveError> {
        let now = SystemTime::now();
        let outcome = self.with_tasks_mut(|tasks| {
            if let Some(expected) = expected {
                // A delete is a write like any other: it names the version
                // it read, so a row another writer moved is not removed
                // under their feet.
                let Some(task) =
                    tasks.iter().find(|task| task.project_name == project_name && task.id == *id)
                else {
                    return Ok((Vec::new(), WaitResolution::default()));
                };
                if task.version != expected {
                    return Err(MoveError::VersionMismatch { expected, current: task.version });
                }
            }
            let mut doomed = vec![id.clone()];
            let mut cursor = 0;
            while cursor < doomed.len() {
                let current = doomed[cursor].clone();
                cursor += 1;
                for task in tasks.iter() {
                    if task.project_name == project_name
                        && task.parent.as_ref() == Some(&current)
                        && !doomed.contains(&task.id)
                    {
                        doomed.push(task.id.clone());
                    }
                }
            }
            if let Some(task) = tasks.iter().find(|task| {
                task.project_name == project_name
                    && doomed.contains(&task.id)
                    && parked_on_user(task)
            }) {
                return Err(MoveError::DeletingLook(task.subject.clone()));
            }
            // An ANSWERED decision is the record of what was asked and what
            // was chosen (#3031): the row is the only copy, so removal is
            // not a way to erase it. A cancel keeps it readable.
            if let Some(task) = tasks.iter().find(|task| {
                task.project_name == project_name
                    && doomed.contains(&task.id)
                    && task.request.as_ref().is_some_and(|request| request.answer.is_some())
            }) {
                return Err(MoveError::DeletingDecision(task.subject.clone()));
            }
            let mut removed = Vec::new();
            tasks.retain(|t| {
                let taking = t.project_name == project_name && doomed.contains(&t.id);
                if taking {
                    removed.push(t.clone());
                }
                !taking
            });
            for task in &removed {
                self.delete_stored_task(project_name, &task.id);
            }
            // A removed row can never end, so its waiters are released in
            // the removal's own critical section - the other half of "any
            // terminal end clears the wait".
            let blockers: Vec<TaskId> = removed.iter().map(|task| task.id.clone()).collect();
            let resolution = self.resolve_waiters_in(tasks, project_name, &blockers, now);
            for released in &resolution.released {
                self.record_transition(
                    project_name,
                    &released.id,
                    Some(TaskStatus::Waiting),
                    TaskStatus::Pending,
                    By::System,
                );
            }
            Ok((removed, resolution))
        })?;
        let (removed, resolution) = outcome;
        // Test-only: a fresh wait can land right after the tasks lock drops;
        // the released rows' transitions were already recorded under the
        // lock, so this window cannot interleave a stale transition.
        #[cfg(any(test, feature = "testing"))]
        {
            let hook = self.move_interleave.lock().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        if !removed.is_empty() {
            let mut ended: Vec<(TaskId, Vec<TaskId>)> = removed
                .iter()
                .map(|task| {
                    (
                        task.id.clone(),
                        task.waiting_on.as_ref().map(|wait| wait.on.clone()).unwrap_or_default(),
                    )
                })
                .collect();
            // A released waiter's legacy subject-less WaitStall entry belongs
            // to the wait the release cleared, so it goes with it.
            for released in &resolution.released {
                ended.push((released.id.clone(), Vec::new()));
            }
            self.forget_wait_stalls(project_name, &resolution.removed_pairs, &ended);
            self.announce_tasks_changed(project_name);
        }
        Ok(removed)
    }

    /// Archive every terminal tree that has stood still past
    /// [`RETENTION_SECS`], returning the rows taken. A top-level row goes
    /// only with a tree in which every row has ended: an open child holds
    /// its parent where it is, and a completed child stays under its live
    /// epic because the epic's rollup reads it. Called from the same sweep
    /// as the chase, so a row leaves without anyone asking.
    pub(crate) fn retain_terminal_rows(&self, now: SystemTime) -> Vec<Task> {
        let mut archived = Vec::new();
        let projects: Vec<String> =
            self.list_projects().into_iter().map(|view| view.name).collect();
        for project in projects {
            let age = |task: &Task| {
                now.duration_since(task.updated_at).map_or(0, |elapsed| elapsed.as_secs())
            };
            let taken = self.with_tasks_mut(|tasks| {
                let mut children: std::collections::HashMap<&TaskId, Vec<usize>> =
                    std::collections::HashMap::new();
                for (index, task) in tasks.iter().enumerate() {
                    if task.project_name == project
                        && let Some(parent) = &task.parent
                    {
                        children.entry(parent).or_default().push(index);
                    }
                }
                let mut doomed: Vec<TaskId> = Vec::new();
                for task in tasks.iter() {
                    if task.project_name != project
                        || task.parent.is_some()
                        || !task.status.is_terminal()
                        || age(task) < RETENTION_SECS
                    {
                        continue;
                    }
                    let mut tree = vec![task.id.clone()];
                    let mut whole = true;
                    let mut cursor = 0;
                    while cursor < tree.len() && whole {
                        let current = tree[cursor].clone();
                        cursor += 1;
                        for index in children.get(&current).into_iter().flatten() {
                            // **Every row in the tree waits its own
                            // window**: a child that just ended must not be
                            // archived because its root ended a day earlier.
                            if !tasks[*index].status.is_terminal()
                                || age(&tasks[*index]) < RETENTION_SECS
                            {
                                whole = false;
                                break;
                            }
                            tree.push(tasks[*index].id.clone());
                        }
                    }
                    if whole {
                        doomed.extend(tree);
                    }
                }
                if doomed.is_empty() {
                    return Vec::new();
                }
                let doomed: HashSet<TaskId> = doomed.into_iter().collect();
                let mut taken = Vec::new();
                tasks.retain(|task| {
                    let taking = task.project_name == project && doomed.contains(&task.id);
                    if taking {
                        taken.push(task.clone());
                    }
                    !taking
                });
                for task in &mut taken {
                    task.archived_at = Some(now);
                    task.version = task.version.saturating_add(1);
                    self.delete_stored_task(&project, &task.id);
                }
                taken
            });
            if taken.is_empty() {
                continue;
            }
            if let Some(db) = self.db.lock().as_ref()
                && let Err(error) = crate::store::task_archive::append(db, &taken)
            {
                tracing::error!(
                    target: "forge_workspace::tasks",
                    project = %project,
                    %error,
                    "retaining a terminal tree failed to archive it; the rows are gone from the live set",
                );
            }
            self.announce_tasks_changed(&project);
            archived.extend(taken);
        }
        archived
    }

    /// A project's archived rows, oldest archive first, with the failure kept
    /// apart from an empty archive:
    /// a caller looking a row up must not answer "no such task" for a store
    /// it could not read.
    pub fn archived_tasks_for_project_checked(
        &self,
        project_name: &str,
    ) -> Result<Vec<Task>, String> {
        let guard = self.db.lock();
        let Some(db) = guard.as_ref() else {
            return Err("this run has no task store open".to_owned());
        };
        let mut rows = crate::store::task_archive::list_for_project(db, project_name)
            .map_err(|error| error.to_string())?;
        rows.sort_by_key(|task| task.archived_at);
        Ok(rows)
    }

    /// Bring an archived row and the tree it took back to the live set,
    /// with its stamp cleared. The row returns terminal: the bulk board
    /// still keeps it out of the way, and the reopened door is a move. An
    /// id the archive does not hold is absent, not an error.
    pub(crate) fn restore_task(
        &self,
        project_name: &str,
        id: &TaskId,
    ) -> Result<Option<Task>, MoveError> {
        let archived = self
            .archived_tasks_for_project_checked(project_name)
            .map_err(MoveError::ArchiveUnreadable)?;
        if !archived.iter().any(|task| task.id == *id) {
            return Ok(None);
        }
        let mut tree: Vec<TaskId> = vec![id.clone()];
        let mut cursor = 0;
        while cursor < tree.len() {
            let current = tree[cursor].clone();
            cursor += 1;
            for task in &archived {
                if task.parent.as_ref() == Some(&current) && !tree.contains(&task.id) {
                    tree.push(task.id.clone());
                }
            }
        }
        let mut restored: Vec<Task> =
            archived.into_iter().filter(|task| tree.contains(&task.id)).collect();
        if let Some(db) = self.db.lock().as_ref()
            && let Err(error) = crate::store::task_archive::remove(db, &restored)
        {
            tracing::error!(
                target: "forge_workspace::tasks",
                project = %project_name,
                %error,
                "restoring a row failed to take it off the archive; it may read twice",
            );
        }
        let at = SystemTime::now();
        for task in &mut restored {
            task.archived_at = None;
            task.version = task.version.saturating_add(1);
            task.updated_at = at;
        }
        self.with_tasks_mut(|tasks| {
            for task in &restored {
                self.persist_task(task);
                tasks.push(task.clone());
            }
        });
        self.announce_tasks_changed(project_name);
        Ok(restored.into_iter().find(|task| task.id == *id))
    }

    /// Tell every view the project's task set moved, as the set the write
    /// just left. It routes on the project's orchestrator seat, which is the seat a
    /// project-scoped section belongs to; a name no project carries has no
    /// seat to route on and announces nothing.
    pub(crate) fn announce_tasks_changed(&self, project_name: &str) {
        let Some(key) = self.orchestrator_slot_for_project(project_name) else {
            tracing::debug!(
                target: "forge_workspace::tasks",
                event_name = "tasks_changed_unroutable",
                project = %project_name,
                "a task write named a project no project carries; nothing was announced",
            );
            return;
        };
        // **The frame carries the live set, exactly what the board read
        // returns.** A terminal row has left the bulk board; carrying it
        // here re-added every lingering finished row to the drawn lanes
        // after each write until the next read (#3031).
        let tasks: Vec<Task> = self
            .tasks_for_project(project_name)
            .into_iter()
            .filter(|task| !task.status.is_terminal())
            .collect();
        let _ = self.update_tx.send(SessionUpdate::TasksChanged { key, tasks });
    }

    /// The tasks registered for `project_name`. Backs `tasks__list` and
    /// the Inspector TASKS snapshot.
    pub fn tasks_for_project(&self, project_name: &str) -> Vec<Task> {
        let tasks = self.tasks.lock();
        let mine: Vec<Task> =
            tasks.iter().filter(|t| t.project_name == project_name).cloned().collect();
        // The clone count is the cost a targeted read avoids; a test-only
        // observer, per workspace.
        #[cfg(test)]
        self.task_row_clones.fetch_add(mine.len(), std::sync::atomic::Ordering::Relaxed);
        mine
    }

    /// Test-only: task rows cloned by `tasks_for_project` so far.
    #[cfg(test)]
    pub(crate) fn cloned_task_rows(&self) -> usize {
        self.task_row_clones.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether this run's boot could not load the durable board. The
    /// in-memory set is empty while rows may be on disk, so `tasks__list`
    /// refuses on this rather than answering an empty board - a successor
    /// reads "no tasks in flight" as fact.
    pub fn durable_tasks_unavailable(&self) -> bool {
        self.tasks_load_failed.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(any(test, feature = "testing"))]
impl Workspace {
    /// Register a task directly, bypassing the host-native create path.
    /// Cross-crate test access to the otherwise `pub(crate)` task store
    /// so a view can exercise the Inspector's `refresh_tasks`
    /// resolution against a seeded task.
    ///
    /// The store write without the announcement: a fixture seeds state, it
    /// does not perform the write a view is owed a frame for.
    pub fn seed_test_task(&self, task: forge_primitives::tasks::Task) {
        self.with_tasks_mut(|tasks| {
            self.persist_task(&task);
            tasks.push(task);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SeatUpdate;
    use crate::{SessionSlot, SessionUpdate};
    use forge_primitives::tasks::{
        By, Evidence, LinkCheck, Task, TaskId, TaskLink, TaskStatus, Waiting, WaitingKind,
    };
    use tempfile::tempdir;

    /// A pull-request link as a row carries it, unchecked by default.
    fn pr_link(target: &str) -> TaskLink {
        TaskLink {
            kind: forge_primitives::tasks::LinkKind::Pr,
            label: None,
            target: target.to_owned(),
            state: None,
            last_check: None,
            added_at: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    /// A pull-request link with a connector check stamped now.
    fn pr_link_checked(target: &str, ci: Option<&str>) -> TaskLink {
        TaskLink {
            state: Some("open".to_owned()),
            last_check: Some(LinkCheck {
                at: std::time::SystemTime::now(),
                changed_at: Some(std::time::SystemTime::now()),
                state: Some("open".to_owned()),
                head: Some("abc123".to_owned()),
                ci: ci.map(str::to_owned),
                problem: None,
            }),
            ..pr_link(target)
        }
    }

    /// A verifier that answers exactly what the test tells it: the
    /// workspace's own check is the trait, so the gate's refusals are
    /// driven without a repository.
    struct FixedVerifier(std::sync::Mutex<Result<(), String>>);

    impl FixedVerifier {
        fn accepting() -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self(std::sync::Mutex::new(Ok(()))))
        }
        fn refusing(reason: &str) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self(std::sync::Mutex::new(Err(reason.to_owned()))))
        }
    }

    impl crate::env::evidence::EvidenceVerifier for FixedVerifier {
        fn verify(
            &self,
            _repo: &std::path::Path,
            _commit: Option<&str>,
            _path: Option<&str>,
        ) -> Result<(), String> {
            let answer = self.0.lock().expect("the test's verifier lock");
            answer.clone()
        }
    }

    fn install_db(ws: &Workspace, dir: &std::path::Path) {
        let db = crate::store::Db::open(&dir.join("db.redb")).expect("open db");
        ws.install_db_for_test(db);
    }

    fn live_thread(ws: &Workspace, project: &str, label: &str) {
        let key = ws
            .list_projects()
            .into_iter()
            .find(|view| view.name == project)
            .expect("seeded project")
            .key
            .clone();
        ws.insert_live_thread(
            &key,
            crate::ThreadEntry {
                label: label.to_owned(),
                charter: "charter".to_owned(),
                slot: SessionSlot::thread("TestOrg", project, label),
                session_id: None,
                spawn_nonce: crate::threads::test_spawn_nonce(),
                status: forge_primitives::ThreadLiveness::Running,
                spawned_at: std::time::SystemTime::UNIX_EPOCH,
                spawned_by: SessionSlot::orchestrator("TestOrg", project),
                needs_tag: false,
                is_git_repo_at_spawn: false,
                cwd: None,
                diagnostic: None,
                kick: None,
            },
        );
    }

    fn history_of(ws: &Workspace, project: &str) -> Vec<forge_primitives::tasks::TaskTransition> {
        let db = ws.db.lock();
        crate::store::task_history::list_for_project(db.as_ref().expect("db installed"), project)
            .expect("history")
    }

    fn archived_of(ws: &Workspace, project: &str) -> Vec<Task> {
        let db = ws.db.lock();
        crate::store::task_archive::list_for_project(db.as_ref().expect("db installed"), project)
            .expect("archive")
    }

    fn wait_stall_chases(ws: &Workspace, project: &str) -> Vec<forge_primitives::tasks::TaskChase> {
        let db = ws.db.lock();
        crate::store::task_chases::list_for_project(db.as_ref().expect("db installed"), project)
            .expect("chases")
    }

    fn seed_wait_stall(ws: &Workspace, project: &str, id: &str, subject: Option<&str>) {
        let db = ws.db.lock();
        crate::store::task_chases::append(
            db.as_ref().expect("db installed"),
            &[forge_primitives::tasks::TaskChase {
                task_id: Some(TaskId::from(id)),
                subject: subject.map(str::to_owned),
                project_name: project.to_owned(),
                rung: ChaseRung::WaitStall,
                at: std::time::SystemTime::UNIX_EPOCH,
            }],
        )
        .expect("seed a wait-stall chase");
    }

    /// The one `TasksChanged` on a test's update stream, as its key and the
    /// set it announces.
    fn next_tasks_changed(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>,
    ) -> (SessionSlot, Vec<Task>) {
        match rx.try_recv().map(|frame| std::sync::Arc::unwrap_or_clone(frame.update)) {
            Ok(SessionUpdate::TasksChanged { key, tasks }) => (key, tasks),
            other => panic!("expected a TasksChanged on the stream, got {other:?}"),
        }
    }

    /// The LAST `TasksChanged` a test's stream holds: every task write
    /// announces its project's set, so the frame a test is asking about is
    /// the one its own write left, not the creation that came before it.
    fn last_tasks_changed(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>,
    ) -> (SessionSlot, Vec<Task>) {
        let mut last = None;
        while let Ok(frame) = rx.try_recv() {
            if let SessionUpdate::TasksChanged { key, tasks } =
                std::sync::Arc::unwrap_or_clone(frame.update)
            {
                last = Some((key, tasks));
            }
        }
        last.expect("the stream holds a TasksChanged")
    }

    fn subjects(tasks: &[Task]) -> Vec<String> {
        tasks.iter().map(|task| task.subject.clone()).collect()
    }

    /// A claim the stub verifier accepts: this suite is about the moves,
    /// and the gate's own refusals have their own tests below.
    fn passing_evidence() -> Option<forge_primitives::tasks::Evidence> {
        Some(forge_primitives::tasks::Evidence {
            commit: Some("test-commit".to_owned()),
            repo: None,
            path: None,
            orchestrator_verified: None,
            excerpt: None,
            verified_at: None,
            verified_repo: None,
            problem: None,
        })
    }

    fn sample_task(id: &str, project: &str) -> Task {
        Task {
            id: TaskId::from(id),
            project_name: project.to_owned(),
            subject: format!("subject {id}"),
            active_form: None,
            detail: None,
            status: TaskStatus::Pending,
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
            evidence: passing_evidence(),
            version: 0,
            archived_at: None,
            created_at: std::time::SystemTime::UNIX_EPOCH,
            updated_at: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    fn sample_task_with_parent(id: &str, parent: Option<&str>, project: &str) -> Task {
        Task { parent: parent.map(TaskId::from), ..sample_task(id, project) }
    }

    /// A row whose subject is its own words, so a refusal naming the rows
    /// it matched reads in the assertion that names them too.
    fn named_task(id: &str, subject: &str, project: &str) -> Task {
        Task { subject: subject.to_owned(), ..sample_task(id, project) }
    }

    /// A wait chain that points back at itself terminates without a user
    /// wait: a cycle is a broken board, not a reason for the pass to spin.
    /// The same holds for a cycle stored in two rows.
    #[test]
    fn a_cyclic_wait_chain_ends_without_the_user() {
        let dep = |on: &str| Waiting {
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
        };
        let mut first = sample_task("t-1", "proj");
        first.status = TaskStatus::Waiting;
        first.waiting_on = Some(dep("t-2"));
        let mut second = sample_task("t-2", "proj");
        second.status = TaskStatus::Waiting;
        second.waiting_on = Some(dep("t-1"));
        let rows = [first, second];
        let find = |id: &TaskId| rows.iter().find(|row| row.id == *id);
        assert!(!chain_waits_on_user(&rows[0], find), "a two-row cycle ends without the user");

        let mut itself = sample_task("t-3", "proj");
        itself.status = TaskStatus::Waiting;
        itself.waiting_on = Some(dep("t-3"));
        let lone = [itself];
        let find = |id: &TaskId| lone.iter().find(|row| row.id == *id);
        assert!(!chain_waits_on_user(&lone[0], find), "a self-wait ends without the user");

        // The same cycle stored in two rows: the walk terminates on stored
        // rows too, without a user or an orchestrator wait.
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-legacy-cycle");
        let mut first = sample_task("t-1", "proj");
        first.status = TaskStatus::Waiting;
        first.waiting_on = Some(waiting_on_blockers(&["t-2"]));
        let mut second = sample_task("t-2", "proj");
        second.status = TaskStatus::Waiting;
        second.waiting_on = Some(waiting_on_blockers(&["t-1"]));
        ws.push_task(first);
        ws.push_task(second);
        let rows = ws.tasks_for_project("proj");
        let find = |id: &TaskId| rows.iter().find(|row| row.id == *id);
        assert!(
            !chain_waits_on_user(&rows[0], find),
            "a stored two-row cycle terminates without a user wait",
        );
        assert!(
            !chain_waits_on_orchestrator(&rows[0], find),
            "and terminates without an orchestrator wait",
        );
    }

    /// A chain that ends on an orchestrator wait ends at the orchestrator, at any
    /// depth: the chase's dependency rung must not send a thread after it.
    #[test]
    fn a_wait_chain_that_ends_on_the_orchestrator_is_found() {
        let dep = |on: &str| Waiting {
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
        };
        let mut top = sample_task("t-1", "proj");
        top.status = TaskStatus::Waiting;
        top.waiting_on = Some(dep("t-2"));
        let mut mid = sample_task("t-2", "proj");
        mid.status = TaskStatus::Waiting;
        mid.waiting_on = Some(dep("t-3"));
        let mut end = sample_task("t-3", "proj");
        end.status = TaskStatus::Waiting;
        end.waiting_on = Some(Waiting {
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
        let rows = [top, mid, end];
        let find = |id: &TaskId| rows.iter().find(|row| row.id == *id);
        assert!(
            chain_waits_on_orchestrator(&rows[0], find),
            "two links deep, the orchestrator ends the chain"
        );
        assert!(!chain_waits_on_user(&rows[0], find), "and it is not the person's");
    }

    #[test]
    fn a_task_can_be_updated_by_a_session_that_does_not_own_it() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("forge", "/tmp/tp-update-any");
        // A child row: a completing ROOT closes and archives (own test).
        let mut seeded = sample_task("t-1", "forge");
        seeded.parent = Some(TaskId::from("epic"));
        ws.push_task(seeded);
        let changed = ws
            .update_task(
                "forge",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::orchestrator("TestOrg", "forge")),
                |t| {
                    t.status = TaskStatus::Completed;
                },
            )
            .expect("no refusal");
        assert!(changed.is_some(), "any session in the project may move a task");
        assert_eq!(ws.tasks_for_project("forge")[0].status, TaskStatus::Completed);
    }

    #[test]
    fn tasks_for_project_does_not_leak_across_projects() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.push_task(sample_task("t-1", "forge"));
        assert_eq!(ws.tasks_for_project("forge").len(), 1, "listed for its own project");
        assert!(ws.tasks_for_project("other").is_empty(), "scoped by project name");
    }

    #[test]
    fn a_write_persists_to_the_store() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("open db");
        ws.install_db_for_test(db);
        ws.push_task(sample_task("t-1", "forge"));
        let stored =
            crate::store::tasks::list(ws.db.lock().as_ref().expect("db installed")).expect("list");
        assert_eq!(stored.len(), 1, "the in-memory set and the store never diverge");
    }

    /// Deleting is durable, not just in-memory: the tree has to leave the
    /// store too, or the next boot reads it back.
    ///
    /// The two cross-project tasks are what pin the cascade's project
    /// guards, and nothing else reaches them: a same-project task outside
    /// the tree is never a cascade candidate, and its id is never doomed.
    /// One shares the doomed id, so the `retain` would take it without its
    /// own project check; the other is a cross-project child of a doomed id
    /// whose id collides with a task that has to survive here, so the
    /// collection would carry that collision into this project and the
    /// retain would then take the survivor.
    #[test]
    fn deleting_a_task_takes_its_children() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("open db");
        ws.install_db_for_test(db);
        ws.push_task(sample_task_with_parent("epic", None, "forge"));
        ws.push_task(sample_task_with_parent("sub-a", Some("epic"), "forge"));
        ws.push_task(sample_task_with_parent("sub-b", Some("sub-a"), "forge"));
        // A task in the SAME project but outside the tree: the cascade must
        // take the descendants and nothing else.
        ws.push_task(sample_task("sibling", "forge"));
        ws.push_task(sample_task("epic", "elsewhere"));
        ws.push_task(sample_task_with_parent("sibling", Some("epic"), "elsewhere"));
        assert_eq!(
            ws.remove_task_tree("forge", &TaskId::from("epic"))
                .expect("nothing in the tree waits on a look")
                .len(),
            3,
            "the tree is removed: the epic and its two descendants",
        );
        let left = ws.tasks_for_project("forge");
        assert_eq!(
            left.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
            vec![TaskId::from("sibling")],
            "children and grandchildren go with the parent, and nothing else does",
        );
        let stored =
            crate::store::tasks::list(ws.db.lock().as_ref().expect("db installed")).expect("list");
        assert!(
            stored.iter().all(|t| t.project_name != "forge" || t.id == TaskId::from("sibling")),
            "the deletion reached the store, not only the in-memory set: {stored:?}",
        );
        assert_eq!(
            ws.tasks_for_project("elsewhere").len(),
            2,
            "another project keeps both of its tasks, one of them sharing a doomed id",
        );
    }

    /// The failed-boot-read state for the task store: the store holds
    /// durable rows, the in-memory set is EMPTY (a `list` failure at boot
    /// warned and started with none), and the db handle is live. Every
    /// task mutation writes only what it changed - a door that changed
    /// nothing writes nothing, and a door that changed something writes
    /// its own row - so no write after such a boot can erase the rows the
    /// failed read never loaded.
    ///
    /// Both kinds of door are walked on purpose: a whole-set write that
    /// only fires on a successful mutation would slip past a pin that ran
    /// the no-op doors alone.
    ///
    /// Mutant: have any mutation site (or the shared mutation helper) write
    /// the whole in-memory set, at a door that changed nothing or one that
    /// changed something, where either write takes both seeded rows with it.
    #[test]
    fn task_mutations_over_a_failed_boot_read_do_not_erase_the_store() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-tasks-failed-load");
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("open db");
        // The rows the failed boot read left out of memory: in the store only.
        crate::store::tasks::upsert(&db, &sample_task("seed-1", "proj")).expect("seed 1");
        crate::store::tasks::upsert(&db, &sample_task("seed-2", "proj")).expect("seed 2");
        ws.install_db_for_test(db);
        let persisted = || {
            crate::store::tasks::list(ws.db.lock().as_ref().expect("db installed")).expect("list")
        };
        let seeded =
            |rows: &[Task]| rows.iter().filter(|t| t.id.as_str().starts_with("seed-")).count();
        // The one assertion every door below makes: it wrote its own row at
        // most, never the whole in-memory set.
        let still_seeded = |door: &str| {
            assert_eq!(
                seeded(&persisted()),
                2,
                "after {door} the rows the failed read never loaded must still be there",
            );
        };
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        let other = SessionSlot::thread("TestOrg", "proj", "w-2");

        ws.push_task(sample_task("created", "proj"));
        still_seeded("a create");

        // Doors that change nothing: each names a row the failed read never
        // loaded, so nothing moves and nothing may be written.
        assert!(
            ws.update_task(
                "proj",
                &TaskId::from("seed-1"),
                By::Seat(orchestrator.clone()),
                |task| {
                    task.status = TaskStatus::Completed;
                }
            )
            .expect("no refusal")
            .is_none(),
            "precondition: the empty in-memory set holds no such row",
        );
        still_seeded("an update naming no loaded row");

        assert_eq!(
            ws.claim_task("proj", &thread, &TaskId::from("seed-1")),
            Err(ClaimError::NotFound),
            "precondition: the empty in-memory set holds no such row to claim",
        );
        still_seeded("a refused claim");

        assert_eq!(
            ws.wait_task(
                "proj",
                &TaskId::from("seed-1"),
                &thread,
                WaitingKind::Dependency,
                None,
                None
            ),
            Err(MoveError::NotFound),
            "precondition: the empty in-memory set holds no such row to wait",
        );
        still_seeded("a refused wait");

        assert!(
            ws.rank_task("proj", &TaskId::from("seed-1"), RankMove::Top)
                .expect("no refusal")
                .is_none(),
            "precondition: the empty in-memory set holds no such row to rank",
        );
        still_seeded("a rank naming no loaded row");

        assert!(
            ws.remove_task_tree("proj", &TaskId::from("seed-1"))
                .expect("nothing in the tree waits on a look")
                .is_empty(),
            "precondition: the empty in-memory set holds no such tree",
        );
        still_seeded("a delete that took nothing");

        assert!(
            ws.resolve_wait_on("proj", &TaskId::from("seed-1")).is_empty(),
            "precondition: no loaded row waits on it",
        );
        still_seeded("a wait-release sweep over an unloaded row");

        // Doors that DO change something, each on a loaded row: a whole-set
        // write gated behind the change takes the unloaded rows with it.
        ws.claim_task("proj", &thread, &TaskId::from("created")).expect("the loaded row is free");
        still_seeded("a claim of a loaded row");

        ws.push_task(sample_task("wait-blocker", "proj"));
        ws.wait_task(
            "proj",
            &TaskId::from("created"),
            &thread,
            WaitingKind::Dependency,
            None,
            Some(&TaskId::from("wait-blocker")),
        )
        .expect("the owner may wait its own row");
        still_seeded("a wait on a loaded row");

        ws.rank_task("proj", &TaskId::from("created"), RankMove::Top)
            .expect("no refusal")
            .expect("the loaded row is there");
        still_seeded("a rank of a loaded row");

        // The move's two write branches: an update that keeps the row live
        // (a child), and one that closes a root and takes its tree with it.
        ws.push_task(sample_task_with_parent("child", Some("ghost-epic"), "proj"));
        ws.update_task("proj", &TaskId::from("child"), By::Seat(orchestrator.clone()), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the loaded row is there");
        still_seeded("an update of a loaded row");

        ws.push_task(sample_task("root", "proj"));
        ws.update_task("proj", &TaskId::from("root"), By::Seat(orchestrator.clone()), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the loaded row is there");
        still_seeded("a completed root closing its tree");

        // A released wait: the sweep writes each row it hands back.
        ws.push_task(sample_task("blocker", "proj"));
        ws.push_task(sample_task("waiter", "proj"));
        ws.claim_task("proj", &other, &TaskId::from("waiter")).expect("the loaded row is free");
        ws.wait_task(
            "proj",
            &TaskId::from("waiter"),
            &other,
            WaitingKind::Dependency,
            None,
            Some(&TaskId::from("blocker")),
        )
        .expect("the owner may wait its own row");
        ws.update_task("proj", &TaskId::from("blocker"), By::Seat(orchestrator.clone()), |task| {
            task.status = TaskStatus::Canceled;
        })
        .expect("no refusal")
        .expect("the loaded row is there");
        still_seeded("a blocker ending that releases a wait");

        ws.push_task(sample_task_with_parent("tree-root", None, "proj"));
        ws.push_task(sample_task_with_parent("tree-child", Some("tree-root"), "proj"));
        assert_eq!(
            ws.remove_task_tree("proj", &TaskId::from("tree-root"))
                .expect("nothing in the tree waits on a look")
                .len(),
            2,
            "precondition: both loaded rows are removed",
        );
        still_seeded("a delete of a loaded tree");
    }

    /// Every task write announces the project's set on the project's orchestrator
    /// seat, so the inspector's TASKS section pops on the frame that moved it
    /// rather than on the next unrelated read.
    ///
    /// The three writers are pinned together because they are one section's
    /// three doors. Mutants: drop any one emission (the drain is empty), or
    /// announce a set taken before the write (the announced set disagrees
    /// with the store).
    #[test]
    fn every_task_write_announces_the_projects_set() {
        let dir = tempdir().expect("tempdir");
        let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-tasks");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");

        // A child row: completing a ROOT would close and archive the tree,
        // which is its own test; this one is about the announcements.
        let mut seeded = sample_task("t-1", "proj");
        seeded.parent = Some(TaskId::from("epic"));
        ws.push_task(seeded);
        let (key, tasks) = next_tasks_changed(&mut rx);
        assert_eq!(key, orchestrator, "a create routes on the project's orchestrator seat");
        assert_eq!(subjects(&tasks), ["subject t-1"], "and carries the set the core now holds");

        assert!(
            ws.update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
                |task| {
                    task.status = TaskStatus::Completed;
                }
            )
            .expect("no refusal")
            .is_some()
        );
        let (key, tasks) = next_tasks_changed(&mut rx);
        assert_eq!(key, orchestrator, "an update routes the same way");
        assert!(
            tasks.is_empty(),
            "the frame is the LIVE set: a finished row left it, and the closed shelf reads \
             those on its own"
        );

        assert!(
            !ws.remove_task_tree("proj", &TaskId::from("t-1"))
                .expect("nothing in the tree waits on a look")
                .is_empty()
        );
        let (_, tasks) = next_tasks_changed(&mut rx);
        assert!(tasks.is_empty(), "a delete announces the set it left behind");
    }

    /// A write that changed nothing emits nothing: an update for an id no
    /// task carries and a delete of one nothing holds are both refusals, and
    /// an announcement would be news about a write that never happened.
    ///
    /// Mutant: announce unconditionally, where the refused pair is news the
    /// section never moved for.
    #[test]
    fn a_task_write_that_changed_nothing_announces_nothing() {
        let dir = tempdir().expect("tempdir");
        let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-tasks-noop");

        assert!(
            ws.update_task(
                "proj",
                &TaskId::from("ghost"),
                By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
                |task| {
                    task.status = TaskStatus::Completed;
                }
            )
            .expect("no refusal")
            .is_none(),
            "precondition: no task carries the id, so the update is refused",
        );
        assert!(
            ws.remove_task_tree("proj", &TaskId::from("ghost"))
                .expect("nothing in the tree waits on a look")
                .is_empty(),
            "precondition: nothing holds the id, so the delete is refused",
        );

        let announced = rx.try_recv();
        assert!(
            announced.is_err(),
            "a refused update and a refused delete announce nothing, and this was announced: \
             {announced:?}",
        );
    }

    /// **A raise announces its project's set exactly when it lands.** A
    /// successful raise sends one `TasksChanged` carrying the row with its
    /// fresh raise stamp; a refused raise (a parked wait) and a missing id
    /// move nothing and announce nothing.
    #[test]
    fn a_raise_announces_only_when_it_lands() {
        let dir = tempdir().expect("tempdir");
        let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-tasks-raise-announce");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");

        ws.seed_test_task(user_waiting("t-1", "sign this off", raise_now()));
        let mut parked = user_waiting("t-parked", "the parked ask", raise_now());
        if let Some(wait) = parked.waiting_on.as_mut() {
            wait.parked = true;
        }
        ws.seed_test_task(parked);
        assert!(rx.try_recv().is_err(), "precondition: seeding announces nothing");

        let now = raise_now() + std::time::Duration::from_secs(5);
        ws.raise_user_wait("proj", &TaskId::from("t-1"), &orchestrator, now)
            .expect("no refusal")
            .expect("the row is there");
        let (key, tasks) = next_tasks_changed(&mut rx);
        assert_eq!(key, orchestrator, "a raise routes on the project's orchestrator seat");
        assert_eq!(tasks.len(), 2, "the frame carries the project's live set: {tasks:?}");
        let raised =
            tasks.iter().find(|task| task.id == TaskId::from("t-1")).expect("the raised row");
        assert_eq!(
            raised.waiting_on.as_ref().and_then(|wait| wait.raised_at),
            Some(now),
            "the announced row carries the fresh raise stamp",
        );
        assert!(rx.try_recv().is_err(), "a landed raise announces exactly once");

        assert_eq!(
            ws.raise_user_wait("proj", &TaskId::from("t-parked"), &orchestrator, now),
            Err(MoveError::RaiseParkedWait),
            "precondition: the parked wait refuses the raise",
        );
        assert!(rx.try_recv().is_err(), "a refused raise announces nothing");

        assert_eq!(
            ws.raise_user_wait("proj", &TaskId::from("ghost"), &orchestrator, now),
            Ok(None),
            "precondition: a missing id answers None",
        );
        assert!(rx.try_recv().is_err(), "a raise for a missing id announces nothing");
    }

    /// A row waiting on the user's look, reached the way the gate produces
    /// one: a verify=user row completing.
    fn row_awaiting_look(ws: &Workspace, id: &str) {
        ws.push_task(Task { verify: Some(Verify::User), ..sample_task(id, "proj") });
        ws.update_task("proj", &TaskId::from(id), By::System, |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the row is there");
    }

    /// A row waiting on the person: the shape `raise_user_wait` and its
    /// refusals read.
    fn user_waiting(id: &str, detail: &str, since: SystemTime) -> Task {
        Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some(detail.to_owned()),
                on: Vec::new(),
                verification: false,
                parked: false,
                replan: false,
                question: None,
                due: None,
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
                since: Some(since),
                raised_at: None,
            }),
            ..sample_task(id, "proj")
        }
    }

    /// The raise tests' fixed clock, so the stamp a raise writes is the one
    /// the assertion names.
    fn raise_now() -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)
    }

    #[test]
    fn a_user_verdict_completes_with_by_user_in_the_history() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-approve");
        install_db(&ws, dir.path());
        row_awaiting_look(&ws, "t-1");

        let approved = ws
            .approve_task("proj", &TaskId::from("t-1"))
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(approved.status, TaskStatus::Completed, "approval completes the row");
        assert_eq!(approved.waiting_on, None, "and clears the wait");
        assert_eq!(approved.verify, Some(Verify::None), "the gate is satisfied, not re-armed");
        let history = history_of(&ws, "proj");
        let last = history.last().expect("a last transition");
        assert_eq!((last.from, last.to), (Some(TaskStatus::Waiting), TaskStatus::Completed));
        assert_eq!(last.by, By::User, "the verdict is stamped as the user's own move");
    }

    /// The orchestrator's attestation completes a look wait the orchestrator watched the
    /// user approve: the quoted words land on the row, the gate is
    /// satisfied, and the history stamps the orchestrator's own move.
    #[test]
    fn an_orchestrator_attests_the_look_with_the_quoted_approval() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-attest");
        install_db(&ws, dir.path());
        row_awaiting_look(&ws, "t-1");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");

        let attested = ws
            .attest_task("proj", &TaskId::from("t-1"), &orchestrator, "looks good, merge it")
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(attested.status, TaskStatus::Completed, "the attestation completes the row");
        assert_eq!(attested.waiting_on, None, "and clears the wait");
        assert_eq!(attested.verify, Some(Verify::None), "the gate is satisfied, not re-armed");
        let mark = attested.attested.as_ref().expect("the row carries the attestation");
        assert_eq!(mark.evidence, "looks good, merge it", "the quote is the record");
        assert!(
            attested.detail.as_deref().unwrap_or_default().contains("looks good, merge it"),
            "the quote lands on the row: {:?}",
            attested.detail,
        );
        let history = history_of(&ws, "proj");
        let last = history.last().expect("a last transition");
        assert_eq!((last.from, last.to), (Some(TaskStatus::Waiting), TaskStatus::Completed));
        assert_eq!(
            last.by,
            By::Seat(orchestrator),
            "the attestation is the orchestrator's own move"
        );
    }

    /// Only the project's orchestrator stands behind the user's approval.
    #[test]
    fn a_thread_cannot_attest_a_look() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-attest-thread");
        row_awaiting_look(&ws, "t-1");
        let thread = SessionSlot::thread("TestOrg", "proj", "w1");

        let refused = ws
            .attest_task("proj", &TaskId::from("t-1"), &thread, "looks good")
            .expect_err("a thread cannot attest");
        assert_eq!(refused, MoveError::AttestOrchestratorOnly);
        let stored = ws.tasks_for_project("proj");
        let row = stored.iter().find(|task| task.id == TaskId::from("t-1")).expect("t-1");
        assert_eq!(row.status, TaskStatus::Waiting, "the row stays parked");
        assert_eq!(row.attested, None, "and carries no attestation");
    }

    /// The quote is the whole point: an attestation stating nothing is
    /// refused rather than recorded as a blank claim.
    #[test]
    fn an_attestation_needs_the_quoted_approval() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-attest-empty");
        row_awaiting_look(&ws, "t-1");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");

        let refused = ws
            .attest_task("proj", &TaskId::from("t-1"), &orchestrator, "   ")
            .expect_err("an empty approval is nothing to stand behind");
        assert_eq!(refused, MoveError::AttestNeedsEvidence);
        assert_eq!(ws.tasks_for_project("proj")[0].status, TaskStatus::Waiting);
    }

    /// A decision is the user's to answer; the orchestrator's door is the look's
    /// only.
    #[test]
    fn a_decision_wait_is_not_the_orchestrators_to_attest() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-attest-decision");
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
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
            }),
            ..sample_task("t-1", "proj")
        });
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");

        let refused = ws
            .attest_task("proj", &TaskId::from("t-1"), &orchestrator, "he said yes to something")
            .expect_err("a decision is not the orchestrator's to attest");
        assert_eq!(refused, MoveError::NotWaitingVerification);
        assert_eq!(ws.tasks_for_project("proj")[0].status, TaskStatus::Waiting);
    }

    /// The user strikes an attestation: the row parks on the look again,
    /// the gate is re-minted, and the history records the user's move. A
    /// child row, so the completion stays live - an attested ROOT closes
    /// its tree as the user's own approve does.
    #[test]
    fn the_users_reopen_strikes_the_attestation_and_parks_the_row() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-reopen");
        install_db(&ws, dir.path());
        ws.push_task(sample_task("epic", "proj"));
        ws.push_task(Task {
            verify: Some(Verify::User),
            parent: Some(TaskId::from("epic")),
            ..sample_task("t-1", "proj")
        });
        ws.update_task("proj", &TaskId::from("t-1"), By::System, |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the row is there");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.attest_task("proj", &TaskId::from("t-1"), &orchestrator, "looks good")
            .expect("no refusal")
            .expect("the row is there");

        let reopened = ws
            .reopen_task("proj", &TaskId::from("t-1"))
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(reopened.status, TaskStatus::Waiting, "the row is back on the look");
        assert_eq!(reopened.attested, None, "the attestation is struck");
        assert_eq!(reopened.verify, Some(Verify::User), "the gate is re-minted");
        assert!(
            reopened.waiting_on.as_ref().is_some_and(|wait| wait.verification),
            "and parked on the user: {:?}",
            reopened.waiting_on,
        );
        assert!(
            reopened.waiting_on.as_ref().and_then(|wait| wait.since).is_some(),
            "and the wait starts at the reopen, not whenever it was first parked: {:?}",
            reopened.waiting_on,
        );
        let history = history_of(&ws, "proj");
        let last = history.last().expect("a last transition");
        assert_eq!((last.from, last.to), (Some(TaskStatus::Completed), TaskStatus::Waiting));
        assert_eq!(last.by, By::User, "the reopen is the user's own move");
    }

    /// A row with no attestation has nothing to reopen.
    #[test]
    fn a_reopen_without_an_attestation_is_refused() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-reopen-none");
        row_awaiting_look(&ws, "t-1");

        let refused =
            ws.reopen_task("proj", &TaskId::from("t-1")).expect_err("nothing was attested");
        assert_eq!(refused, MoveError::NotAttested);
        assert_eq!(ws.tasks_for_project("proj")[0].status, TaskStatus::Waiting);
    }

    /// `look_park` is the one shape every look park mints (#3260
    /// review): a completion's gate, a move into waiting, a reopen and a
    /// row created on the look. The deadline is the standard look one -
    /// escalate, never approve - and its start is the clock of the write
    /// that parked it. A fresh park has never been re-raised.
    #[test]
    fn look_park_is_the_one_look_shape() {
        let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let park = look_park(at);
        assert_eq!(park.kind, Some(WaitingKind::User), "a wait on the person");
        assert!(park.verification, "the look the gate owes");
        assert!(!park.parked, "not the person's deferral");
        assert!(!park.replan, "not the chase's");
        assert_eq!(park.detail, None, "a look carries no words of its own");
        assert_eq!(park.on, Vec::<TaskId>::new());
        assert_eq!(park.question, None);
        assert_eq!(park.acknowledged_at, None);
        assert_eq!(park.snoozed, None);
        assert_eq!(park.expired_at, None);
        assert_eq!(park.since, Some(at), "its start is the write's clock");
        assert_eq!(park.raised_at, None, "a fresh look park has never been re-raised");
        assert_eq!(
            park.due,
            Some(default_user_deadline(at)),
            "the standard look deadline, one day out",
        );
        assert_eq!(
            park.due.as_ref().map(|due| due.default),
            Some(DefaultIfIgnored::Escalate),
            "a look escalates, and is never approved by a timer",
        );
        assert_eq!(
            park.due.map(|due| due.at),
            Some(at + std::time::Duration::from_secs(USER_WAIT_DEADLINE_SECS)),
            "the settle gets the wait's own day",
        );
    }

    /// The user drags a row across the board: the state moves, the wait the
    /// row was holding drops, and the move is stamped as the user's own.
    #[test]
    fn a_user_move_moves_the_row_and_clears_its_wait() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        install_db(&ws, dir.path());
        let mut waiting = sample_task("t-1", "forge");
        waiting.status = TaskStatus::Waiting;
        waiting.waiting_on = Some(Waiting {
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
        ws.push_task(waiting);

        let moved = ws
            .user_move_task("forge", &TaskId::from("t-1"), TaskStatus::InProgress)
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(moved.status, TaskStatus::InProgress, "the drag moved the state");
        assert_eq!(moved.waiting_on, None, "and dropped the wait it was holding");
        let history = history_of(&ws, "forge");
        let last = history.last().expect("a last transition");
        assert_eq!((last.from, last.to), (Some(TaskStatus::Waiting), TaskStatus::InProgress));
        assert_eq!(last.by, By::User, "the drag is the user's own move");
    }

    /// A drag into `waiting` states no wait of its own (#3260): on a
    /// verify=user row holding no wait it mints the look park, a row
    /// already holding its wait keeps it, and on any other row it is
    /// refused, because the approve and the answer both refuse a waiting
    /// row until a wait is stated.
    #[test]
    fn a_user_drag_into_waiting_states_a_wait_or_is_refused() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-drag-waiting");
        ws.push_task(Task { verify: Some(Verify::User), ..sample_task("t-look", "proj") });
        ws.push_task(sample_task("t-plain", "proj"));
        let mut held = sample_task("t-held", "proj");
        held.status = TaskStatus::Waiting;
        held.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: Some("the blocker lands first".to_owned()),
            on: vec![TaskId::from("t-plain")],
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
        ws.push_task(held);

        let parked = ws
            .user_move_task("proj", &TaskId::from("t-look"), TaskStatus::Waiting)
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(parked.status, TaskStatus::Waiting, "the drag parks it");
        assert!(
            parked.waiting_on.as_ref().is_some_and(|wait| wait.verification),
            "on the look its own gate owes: {parked:?}",
        );

        let plain_before = ws
            .tasks_for_project("proj")
            .into_iter()
            .find(|task| task.id == TaskId::from("t-plain"))
            .expect("the plain row is there");
        let refused = ws
            .user_move_task("proj", &TaskId::from("t-plain"), TaskStatus::Waiting)
            .expect_err("a waiting row holds a wait");
        assert_eq!(refused, MoveError::DoorlessWait, "the refusal names the state");
        let stored = ws.tasks_for_project("proj");
        let plain = stored
            .iter()
            .find(|task| task.id == TaskId::from("t-plain"))
            .expect("the refused row is still there");
        assert_eq!(
            plain, &plain_before,
            "the refused drag left the whole row alone - no field, no version bump",
        );

        // A same-lane drop is a re-order, never a wait's erasure: the row
        // keeps the wait it was holding.
        let kept = ws
            .user_move_task("proj", &TaskId::from("t-held"), TaskStatus::Waiting)
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(
            kept.waiting_on.as_ref().and_then(|wait| wait.kind),
            Some(WaitingKind::Dependency),
            "the stated wait survives the same-state drag: {kept:?}",
        );
    }

    /// The gate holds for the user's own drag too: completing a verify=user
    /// row lands it in waiting for a look rather than done.
    #[test]
    fn a_user_move_still_takes_the_verify_gate() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("forge", "/tmp/tp-verify-gate");
        let mut row = sample_task("t-1", "forge");
        row.verify = Some(Verify::User);
        ws.push_task(row);

        let landed = ws
            .user_move_task("forge", &TaskId::from("t-1"), TaskStatus::Completed)
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(landed.status, TaskStatus::Waiting, "the gate lands it in waiting");
        assert!(
            landed.waiting_on.as_ref().is_some_and(|wait| wait.verification),
            "as a verification wait"
        );
    }

    #[test]
    fn a_send_back_returns_the_row_with_the_reason() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-sendback");
        install_db(&ws, dir.path());
        row_awaiting_look(&ws, "t-1");

        let sent = ws
            .send_back_task("proj", &TaskId::from("t-1"), "the rail elides wrong")
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(sent.status, TaskStatus::InProgress, "back to its owner's hands");
        assert_eq!(
            sent.detail.as_deref(),
            Some("the rail elides wrong"),
            "and the words are in the detail",
        );
    }

    /// A wordless send-back appends nothing: an empty detail is no detail,
    /// and a `Some("")` there would read as an empty ask on the card.
    #[test]
    fn a_wordless_send_back_leaves_the_detail_untouched() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-sendback-blank");
        row_awaiting_look(&ws, "t-1");

        let sent = ws
            .send_back_task("proj", &TaskId::from("t-1"), "   ")
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(sent.detail, None, "a blank send-back writes no detail");
    }

    #[test]
    fn an_answer_resumes_a_question_wait() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-answer");
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(thread.clone()), ..sample_task("t-1", "proj") });
        ws.claim_task("proj", &thread, &TaskId::from("t-1")).expect("claim");
        ws.wait_request_task_at_version(
            "proj",
            &TaskId::from("t-1"),
            &thread,
            None,
            Request {
                kind: AskKind::Clarification,
                question: "which store should the window draw from?".to_owned(),
                options: Vec::new(),
                class: None,
                answer: None,
            },
            None,
            None,
        )
        .expect("ask");

        let answered = ws
            .answer_decision(
                "proj",
                &TaskId::from("t-1"),
                By::User,
                AnswerValue::Text("keep the window raise".to_owned()),
                None,
                None,
            )
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(answered.status, TaskStatus::InProgress, "the answer resumes the row");
        assert_eq!(answered.waiting_on, None);
        let record = answered
            .request
            .as_ref()
            .and_then(|request| request.answer.as_ref())
            .expect("the answer is the record");
        assert_eq!(record.value, AnswerValue::Text("keep the window raise".to_owned()));
    }

    /// A row written before the record existed carries no request: the
    /// value still answers it, landing in the detail as it always did.
    #[test]
    fn a_pre_record_question_wait_takes_the_value_into_its_detail() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-answer-legacy");
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some("keep the window raise".to_owned()),
                on: Vec::new(),
                verification: false,
                parked: false,
                replan: false,
                question: None,
                since: Some(SystemTime::now()),
                raised_at: None,
                due: None,
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
            }),
            ..sample_task("t-1", "proj")
        });

        let answered = ws
            .answer_decision(
                "proj",
                &TaskId::from("t-1"),
                By::User,
                AnswerValue::Text("keep the window raise".to_owned()),
                None,
                None,
            )
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(answered.status, TaskStatus::InProgress, "the answer resumes the row");
        assert_eq!(answered.detail.as_deref(), Some("keep the window raise"));
    }

    /// The digest's counts carry the rows behind them: an answered ask is
    /// one moved item naming its answer, and an expired ask keeps its
    /// record on the expired line rather than reading as a bare cancel.
    #[test]
    fn the_board_delta_carries_the_items_its_counts_count() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-delta-items");
        install_db(&ws, dir.path());
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        let since = SystemTime::now();
        let raise = |id: &str, kind: AskKind| {
            ws.push_task(Task { owner: Some(thread.clone()), ..sample_task(id, "proj") });
            ws.wait_request_task_at_version(
                "proj",
                &TaskId::from(id),
                &thread,
                None,
                Request {
                    kind,
                    question: "what now?".to_owned(),
                    options: Vec::new(),
                    class: None,
                    answer: None,
                },
                None,
                None,
            )
            .expect("the ask lands");
        };

        raise("answered", AskKind::Clarification);
        ws.answer_decision(
            "proj",
            &TaskId::from("answered"),
            By::User,
            AnswerValue::Text("the scratch store".to_owned()),
            None,
            None,
        )
        .expect("the answer lands")
        .expect("the row is there");
        raise("expired", AskKind::Decision);
        ws.expire_ask("proj", &TaskId::from("expired"), SystemTime::now(), "expired: no answer");

        let delta = ws.board_delta("proj", Some(since));
        let moved = delta
            .moved_items
            .iter()
            .find(|item| item.subject == "subject answered")
            .expect("the answered row is a moved item");
        assert!(
            moved.word.contains("answered") && moved.word.contains("the scratch store"),
            "the moved item names the answer: {moved:?}",
        );
        assert_eq!(delta.expired, 1, "one ask expired: {delta:?}");
        assert_eq!(delta.expired_items[0].subject, "subject expired");
        assert!(
            delta.expired_items[0].word.contains("expired"),
            "the expired item keeps its own word: {:?}",
            delta.expired_items[0],
        );
        assert!(delta.landed_items.iter().any(|item| item.subject == "subject expired"));
    }

    /// **A row the store archived is still a row that moved**: a tree close
    /// archives its rows at once and retention takes the rest, so a digest
    /// that read only the live set would report a finished epic as nothing.
    #[test]
    fn the_board_delta_counts_a_row_the_archive_holds() {
        use crate::store::{task_archive, task_history};
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-delta-archived");
        install_db(&ws, dir.path());
        let since = SystemTime::now();
        let mut ended = sample_task("archived-1", "proj");
        ended.status = TaskStatus::Completed;
        ended.subject = "the epic that ended".to_owned();
        ended.updated_at = SystemTime::now();
        {
            let guard = ws.db.lock();
            let db = guard.as_ref().expect("db");
            task_archive::append(db, &[ended.clone()]).expect("archive the row");
            task_history::append(
                db,
                &[TaskTransition {
                    task_id: TaskId::from("archived-1"),
                    project_name: "proj".to_owned(),
                    from: Some(TaskStatus::InProgress),
                    to: TaskStatus::Completed,
                    at: SystemTime::now(),
                    by: By::System,
                }],
            )
            .expect("its transition");
        }
        let delta = ws.board_delta("proj", Some(since));
        assert_eq!(delta.landed, 1, "the archived row landed: {delta:?}");
        assert_eq!(delta.landed_items[0].subject, "the epic that ended");
    }

    /// A closed row's page is derived like a live one's: its worked time and
    /// its history come from the log, not from placeholders.
    #[test]
    fn a_closed_rows_detail_derives_its_worked_time_and_history() {
        let mut task = sample_task("done-1", "proj");
        task.status = TaskStatus::Completed;
        let epoch = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        let history = [
            TaskTransition {
                task_id: TaskId::from("done-1"),
                project_name: "proj".to_owned(),
                from: Some(TaskStatus::Pending),
                to: TaskStatus::InProgress,
                at: epoch(0),
                by: By::Seat(SessionSlot::thread("TestOrg", "proj", "w-1")),
            },
            TaskTransition {
                task_id: TaskId::from("done-1"),
                project_name: "proj".to_owned(),
                from: Some(TaskStatus::InProgress),
                to: TaskStatus::Completed,
                at: epoch(100),
                by: By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
            },
        ];
        let row = crate::board::detail_row(task, &history, epoch(200), false);
        assert_eq!(row.history_total, 2, "the drawer's whole trail: {row:?}");
        assert_eq!(row.history.len(), 2);
        assert_eq!(row.worked_secs, 100, "the worked time is the log's, not zero");
    }

    /// **Every park on the user is an ask or a look**: a bare `user` wait
    /// has no door to draw, so the wait door refuses it by name.
    #[test]
    fn a_bare_wait_on_the_user_is_refused() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-bare-user-wait");
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(thread.clone()), ..sample_task("t-1", "proj") });
        ws.claim_task("proj", &thread, &TaskId::from("t-1")).expect("claim");
        assert_eq!(
            ws.wait_task("proj", &TaskId::from("t-1"), &thread, WaitingKind::User, None, None),
            Err(MoveError::BareUserWait),
        );
    }

    /// A decision wait records the question and the options the orchestrator
    /// enumerated, and the answer is the record: what was chosen, when and
    /// the note, with the row resumed.
    #[test]
    fn a_decision_wait_records_its_question_and_the_answer_is_the_record() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-decision");
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(thread.clone()), ..sample_task("t-1", "proj") });

        let waited = ws
            .wait_decision_task(
                "proj",
                &TaskId::from("t-1"),
                &thread,
                Some("why it needs the user".to_owned()),
                "Ship the parser behind a flag?".to_owned(),
                vec!["flag it".to_owned(), "ship it outright".to_owned()],
            )
            .expect("the owner may wait its own row");
        let request = waited.request.expect("the ask rides the row");
        assert_eq!(request.question, "Ship the parser behind a flag?");
        assert_eq!(request.options, ["flag it", "ship it outright"]);
        assert_eq!(request.answer, None, "a waiting row has no answer yet");
        assert_eq!(waited.status, TaskStatus::Waiting);

        let answered = ws
            .answer_decision(
                "proj",
                &TaskId::from("t-1"),
                By::User,
                AnswerValue::Choice("flag it".to_owned()),
                Some("until the bench is green"),
                None,
            )
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(answered.status, TaskStatus::InProgress, "the answer resumes the row");
        assert_eq!(answered.waiting_on, None, "and clears the wait");
        let answer = answered.request.expect("the record keeps the ask").answer.expect("answered");
        assert_eq!(answer.value_words(), "flag it");
        assert_eq!(answer.note.as_deref(), Some("until the bench is green"));
    }

    /// A choice the row did not offer is refused by name; answering is not
    /// a way to put words in the options list.
    #[test]
    fn an_answer_naming_a_choice_the_row_does_not_offer_is_refused() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-decision-refused");
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(thread.clone()), ..sample_task("t-1", "proj") });
        ws.wait_decision_task(
            "proj",
            &TaskId::from("t-1"),
            &thread,
            None,
            "Which shape?".to_owned(),
            vec!["small".to_owned(), "large".to_owned()],
        )
        .expect("the wait lands");

        assert_eq!(
            ws.answer_decision(
                "proj",
                &TaskId::from("t-1"),
                By::User,
                AnswerValue::Choice("huge".to_owned()),
                None,
                None,
            ),
            Err(MoveError::NotAnOption("huge".to_owned())),
            "a choice the row does not offer is refused",
        );
        assert_eq!(
            ws.tasks_for_project("proj")[0].status,
            TaskStatus::Waiting,
            "and the row stays waiting for the user",
        );
    }

    /// An answer is the decision's own door: a resource or dependency wait
    /// is resumed by a move, not by recording a choice nobody asked for.
    #[test]
    fn an_answer_is_refused_on_a_wait_that_is_not_a_decision() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-answer-gate");
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(thread.clone()), ..sample_task("t-1", "proj") });
        ws.wait_task(
            "proj",
            &TaskId::from("t-1"),
            &thread,
            WaitingKind::Resource,
            Some("the CI run".to_owned()),
            None,
        )
        .expect("the wait lands");

        assert_eq!(
            ws.answer_decision(
                "proj",
                &TaskId::from("t-1"),
                By::User,
                AnswerValue::Choice("ship it".to_owned()),
                None,
                None,
            ),
            Err(MoveError::NotWaitingQuestion),
            "a resource wait takes no choice",
        );
        assert_eq!(
            ws.tasks_for_project("proj")[0].status,
            TaskStatus::Waiting,
            "and the row stays waiting",
        );
    }

    /// An answered decision is the only copy of what was asked and what
    /// was chosen: the delete door refuses it, so a cancel - which keeps
    /// the row - is the way to end the work.
    #[test]
    fn a_delete_does_not_erase_an_answered_decision() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-decision-record");
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(thread.clone()), ..sample_task("t-1", "proj") });
        ws.wait_decision_task(
            "proj",
            &TaskId::from("t-1"),
            &thread,
            None,
            "Which shape?".to_owned(),
            vec!["small".to_owned(), "large".to_owned()],
        )
        .expect("the wait lands");
        ws.answer_decision(
            "proj",
            &TaskId::from("t-1"),
            By::User,
            AnswerValue::Choice("small".to_owned()),
            Some("it fits"),
            None,
        )
        .expect("the answer lands")
        .expect("the row is there");

        let refused = ws
            .remove_task_tree("proj", &TaskId::from("t-1"))
            .expect_err("the record is the only copy");
        assert!(
            matches!(&refused, MoveError::DeletingDecision(subject) if subject.contains("t-1")),
            "the refusal names the row: {refused}",
        );
        let rows = ws.tasks_for_project("proj");
        assert_eq!(rows.len(), 1, "the row and its record survive");
        assert_eq!(
            rows[0]
                .request
                .as_ref()
                .and_then(|request| request.answer.as_ref().map(Answer::value_words))
                .as_deref(),
            Some("small"),
            "the answer is still readable",
        );
    }

    /// The ask kinds take one value each: text for a clarification and a
    /// teaching, an enumerated disposition for an exception. A choice
    /// cannot answer a clarification, and a teaching writes the policy note
    /// its class is settled by - a second ask of that class is refused.
    #[test]
    fn each_ask_kind_takes_its_own_value_and_a_teaching_settles_its_class() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        install_db(&ws, dir.path());
        ws.seed_test_project("proj", "/tmp/tp-ask-kinds");
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        let raise = |id: &str, request: Request| {
            ws.push_task(Task { owner: Some(thread.clone()), ..sample_task(id, "proj") });
            ws.wait_request_task_at_version(
                "proj",
                &TaskId::from(id),
                &thread,
                None,
                request,
                None,
                None,
            )
            .expect("the ask lands");
        };

        raise(
            "clarify",
            Request {
                kind: AskKind::Clarification,
                question: "Which account is the staging one?".to_owned(),
                options: Vec::new(),
                class: None,
                answer: None,
            },
        );
        assert!(
            matches!(
                ws.answer_decision(
                    "proj",
                    &TaskId::from("clarify"),
                    By::User,
                    AnswerValue::Choice("Granite".to_owned()),
                    None,
                    None,
                ),
                Err(MoveError::AnswerShape(_)),
            ),
            "an option list cannot answer a clarification",
        );
        let answered = ws
            .answer_decision(
                "proj",
                &TaskId::from("clarify"),
                By::User,
                AnswerValue::Text("Granite".to_owned()),
                None,
                None,
            )
            .expect("the answer lands")
            .expect("the row is there");
        assert_eq!(
            answered.request.expect("the record").answer.expect("answered").value_words(),
            "Granite",
        );

        raise(
            "fault",
            Request {
                kind: AskKind::Exception,
                question: "The flake is back: what now?".to_owned(),
                options: Vec::new(),
                class: None,
                answer: None,
            },
        );
        assert!(
            matches!(
                ws.answer_decision(
                    "proj",
                    &TaskId::from("fault"),
                    By::User,
                    AnswerValue::Text("retry".to_owned()),
                    None,
                    None,
                ),
                Err(MoveError::AnswerShape(_)),
            ),
            "an exception takes an enumerated disposition, not words",
        );
        ws.answer_decision(
            "proj",
            &TaskId::from("fault"),
            By::User,
            AnswerValue::Disposition(Disposition::Retry),
            Some("once, then report"),
            None,
        )
        .expect("the disposition lands")
        .expect("the row is there");

        let lesson = "Report the run; never retry a flake twice.";
        raise(
            "teach",
            Request {
                kind: AskKind::Teaching,
                question: "Which rule settles flaky CI retries?".to_owned(),
                options: Vec::new(),
                class: Some("ci-flake".to_owned()),
                answer: None,
            },
        );
        let taught = ws
            .answer_decision(
                "proj",
                &TaskId::from("teach"),
                By::User,
                AnswerValue::Text(lesson.to_owned()),
                None,
                Some(lesson),
            )
            .expect("the teaching lands")
            .expect("the row is there");
        assert_eq!(
            taught
                .request
                .as_ref()
                .and_then(|request| request.answer.as_ref())
                .and_then(|answer| answer.lesson.as_deref()),
            Some(lesson),
            "the lesson is persisted on the row, not only in the policy note",
        );
        let notes = ws.policy_notes_for_project("proj").expect("the policy store reads");
        assert_eq!(notes.len(), 1, "the lesson is a project policy note: {notes:?}");
        assert_eq!(notes[0].class, "ci-flake");
        assert_eq!(notes[0].text, lesson);

        // The class is settled: raising it again is refused, naming the note.
        ws.push_task(Task { owner: Some(thread.clone()), ..sample_task("teach-again", "proj") });
        let refused = ws
            .wait_request_task_at_version(
                "proj",
                &TaskId::from("teach-again"),
                &thread,
                None,
                Request {
                    kind: AskKind::Teaching,
                    question: "Same trouble again?".to_owned(),
                    options: Vec::new(),
                    class: Some("ci-flake".to_owned()),
                    answer: None,
                },
                None,
                None,
            )
            .expect_err("a settled class is not raised again");
        assert!(
            matches!(&refused, MoveError::PolicySettled { class, text }
                if class == "ci-flake" && text.contains("never retry")),
            "the refusal quotes the note: {refused}",
        );
    }

    /// The item states: acknowledge is not an answer, a snooze is quiet
    /// until its time or the row's next move, and an expiry ends the row
    /// canceled while the ask's record stays on it.
    #[test]
    fn an_ask_acknowledges_snoozes_and_expires_with_its_record_kept() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        install_db(&ws, dir.path());
        ws.seed_test_project("proj", "/tmp/tp-ask-states");
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(thread.clone()), ..sample_task("t-1", "proj") });
        ws.wait_request_task_at_version(
            "proj",
            &TaskId::from("t-1"),
            &thread,
            None,
            Request {
                kind: AskKind::Clarification,
                question: "Which account?".to_owned(),
                options: Vec::new(),
                class: None,
                answer: None,
            },
            None,
            None,
        )
        .expect("the ask lands");

        let acknowledged =
            ws.acknowledge_task("proj", &TaskId::from("t-1")).expect("the ack lands").expect("row");
        assert_eq!(acknowledged.status, TaskStatus::Waiting, "acknowledged is not answered");
        let wait = acknowledged.waiting_on.as_ref().expect("still waiting");
        assert!(wait.acknowledged_at.is_some(), "the seen stamp is recorded");

        let snoozed = ws
            .snooze_task(
                "proj",
                &TaskId::from("t-1"),
                forge_primitives::tasks::SnoozeUntil::Activity,
            )
            .expect("the snooze lands")
            .expect("row");
        let wait = snoozed.waiting_on.as_ref().expect("still waiting");
        assert!(wait.snoozed.is_some(), "the deferral is recorded");
        assert!(
            snooze_active(wait, snoozed.updated_at, SystemTime::now()),
            "an activity snooze holds until the row moves",
        );
        assert!(
            !snooze_active(
                wait,
                snoozed.updated_at + std::time::Duration::from_secs(1),
                SystemTime::now()
            ),
            "a touch ends it",
        );

        let expired = ws
            .expire_ask("proj", &TaskId::from("t-1"), SystemTime::now(), "expired: no answer")
            .expect("the row is there");
        assert_eq!(expired.status, TaskStatus::Canceled, "expiry ends the row canceled");
        let wait = expired.waiting_on.as_ref().expect("the wait's record is kept");
        assert!(wait.expired_at.is_some(), "and says when it expired");
        assert!(expired.request.is_some(), "the ask itself is kept");
    }

    #[test]
    fn a_verdict_on_a_row_not_waiting_for_look_is_refused() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-refuse-verdict");
        ws.push_task(sample_task("t-1", "proj"));

        assert_eq!(
            ws.approve_task("proj", &TaskId::from("t-1")),
            Err(MoveError::NotWaitingVerification),
            "a pending row is not waiting on a look",
        );
        assert_eq!(
            ws.answer_decision(
                "proj",
                &TaskId::from("t-1"),
                By::User,
                AnswerValue::Text("words".to_owned()),
                None,
                None,
            ),
            Err(MoveError::NotWaitingQuestion),
        );
    }

    #[test]
    fn raise_refuses_a_non_waiting_row() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-raise");
        ws.push_task(sample_task("t-1", "proj"));
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        assert_eq!(
            ws.raise_user_wait("proj", &TaskId::from("t-1"), &orchestrator, raise_now()),
            Err(MoveError::RaiseNotUserWait),
            "a pending row holds no wait on the person to re-raise",
        );
        assert_eq!(ws.tasks_for_project("proj")[0].status, TaskStatus::Pending);
    }

    #[test]
    fn raise_refuses_a_stale_park() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-raise-stale");
        // A verification wait under no `verify: user` gate of its own.
        let mut stale = user_waiting("t-1", "the look", raise_now());
        stale.verify = None;
        if let Some(wait) = stale.waiting_on.as_mut() {
            wait.verification = true;
            wait.detail = None;
        }
        ws.push_task(stale);
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        assert_eq!(
            ws.raise_user_wait(
                "proj",
                &TaskId::from("t-1"),
                &orchestrator,
                raise_now() + std::time::Duration::from_secs(1),
            ),
            Err(MoveError::RaiseNotUserWait),
            "a verification park without the row's own gate asks nothing of the person",
        );
    }

    /// A wait on the task, the world or the orchestrator is not the person's:
    /// the re-raise door refuses every non-user wait kind, even on an
    /// orchestrator-owned row.
    #[test]
    fn raise_refuses_a_non_user_wait_kind() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-raise-kind");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        let kinds = [WaitingKind::Dependency, WaitingKind::Resource, WaitingKind::Orchestrator];
        for (index, kind) in kinds.into_iter().enumerate() {
            let id = format!("t-{index}");
            let mut row = sample_task(&id, "proj");
            row.status = TaskStatus::Waiting;
            row.owner = Some(orchestrator.clone());
            row.waiting_on = Some(Waiting {
                kind: Some(kind),
                detail: Some("not the person's wait".to_owned()),
                question: None,
                on: if kind == WaitingKind::Dependency {
                    vec![TaskId::from("blocker")]
                } else {
                    Vec::new()
                },
                verification: false,
                parked: false,
                replan: false,
                due: None,
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
                since: Some(raise_now()),
                raised_at: None,
            });
            ws.push_task(row);
            assert_eq!(
                ws.raise_user_wait("proj", &TaskId::from(id.as_str()), &orchestrator, raise_now()),
                Err(MoveError::RaiseNotUserWait),
                "a {kind:?} wait is not the person's to re-raise",
            );
            let stored = ws
                .tasks_for_project("proj")
                .into_iter()
                .find(|task| task.id == TaskId::from(id.as_str()))
                .expect("the row");
            assert_eq!(
                stored.waiting_on.as_ref().and_then(|wait| wait.raised_at),
                None,
                "the refused raise stamps nothing on a {kind:?} wait",
            );
        }
    }

    #[test]
    fn raise_refuses_a_parked_wait() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-raise-parked");
        let mut parked = user_waiting("t-1", "sign this off", raise_now());
        if let Some(wait) = parked.waiting_on.as_mut() {
            wait.parked = true;
        }
        ws.push_task(parked);
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        assert_eq!(
            ws.raise_user_wait("proj", &TaskId::from("t-1"), &orchestrator, raise_now()),
            Err(MoveError::RaiseParkedWait),
        );
        let said = MoveError::RaiseParkedWait.to_string();
        assert!(
            said.contains(
                "a parked user ask stays exempt only until its `due` passes, never past it, \
                 and a parked look stays exempt past its due and never runs a default; an \
                 unparked look's due default still runs (`escalate`/`reask` send the \
                 orchestrator a message and spend or re-arm the deadline; `expire` cancels \
                 the row) but the look never becomes a due-initiated direct ask and keeps its \
                 own approve/send-back path; a snoozed look is not named in the drive's nudge \
                 and no thread is nudged for it while its snooze holds"
            ),
            "the refusal scopes the exemption to a parked user ask and names the parked look: {said}",
        );
        let row = &ws.tasks_for_project("proj")[0];
        assert_eq!(
            row.waiting_on.as_ref().and_then(|wait| wait.raised_at),
            None,
            "the refused raise stamps nothing",
        );
    }

    #[test]
    fn raise_refuses_an_active_snooze_and_allows_an_expired_one() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-raise-snooze");
        let now = raise_now();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        let mut snoozed =
            user_waiting("t-1", "sign this off", now - std::time::Duration::from_secs(60));
        if let Some(wait) = snoozed.waiting_on.as_mut() {
            wait.snoozed = Some(forge_primitives::tasks::Snooze {
                until: forge_primitives::tasks::SnoozeUntil::At(
                    now + std::time::Duration::from_secs(60),
                ),
                since: now - std::time::Duration::from_secs(30),
            });
        }
        ws.push_task(snoozed);
        assert_eq!(
            ws.raise_user_wait("proj", &TaskId::from("t-1"), &orchestrator, now),
            Err(MoveError::RaiseSnoozedWait),
            "a live snooze keeps the wait quiet",
        );
        let later = now + std::time::Duration::from_secs(61);
        let raised = ws
            .raise_user_wait("proj", &TaskId::from("t-1"), &orchestrator, later)
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(
            raised.waiting_on.as_ref().and_then(|wait| wait.raised_at),
            Some(later),
            "once the deferral passes the raise lands",
        );
    }

    /// **An activity snooze holds until the row moves.** While the row's last
    /// touch is at or before the snooze's own `since`, the raise is refused;
    /// once the row is touched after `since`, the snooze has ended and the
    /// raise lands.
    #[test]
    fn raise_refuses_an_active_activity_snooze_and_allows_a_touched_row() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-raise-activity-snooze");
        let now = raise_now();
        let since = now - std::time::Duration::from_secs(30);
        let snoozed_at = |id: &str, updated_at: SystemTime| {
            let mut row =
                user_waiting(id, "sign this off", now - std::time::Duration::from_secs(60));
            row.updated_at = updated_at;
            if let Some(wait) = row.waiting_on.as_mut() {
                wait.snoozed = Some(forge_primitives::tasks::Snooze {
                    until: forge_primitives::tasks::SnoozeUntil::Activity,
                    since,
                });
            }
            row
        };
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.push_task(snoozed_at("t-at-since", since));
        ws.push_task(snoozed_at("t-after-since", since + std::time::Duration::from_secs(1)));

        assert_eq!(
            ws.raise_user_wait("proj", &TaskId::from("t-at-since"), &orchestrator, now),
            Err(MoveError::RaiseSnoozedWait),
            "a row untouched since the snooze keeps the wait quiet",
        );
        let raised = ws
            .raise_user_wait("proj", &TaskId::from("t-after-since"), &orchestrator, now)
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(
            raised.waiting_on.as_ref().and_then(|wait| wait.raised_at),
            Some(now),
            "a row touched after the snooze ends it and the raise lands",
        );
    }

    /// **The timed snooze boundary matches `snooze_active`**: `now < until`
    /// holds the wait quiet, and at `now == until` the deferral has passed.
    #[test]
    fn raise_snooze_at_boundary_matches_snooze_active() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-raise-at-boundary");
        let now = raise_now();
        let until = now + std::time::Duration::from_secs(60);
        let mut row = user_waiting("t-1", "sign this off", now);
        if let Some(wait) = row.waiting_on.as_mut() {
            wait.snoozed = Some(forge_primitives::tasks::Snooze {
                until: forge_primitives::tasks::SnoozeUntil::At(until),
                since: now,
            });
        }
        let wait = row.waiting_on.clone().expect("the seeded wait");
        assert!(
            snooze_active(&wait, now, until - std::time::Duration::from_secs(1)),
            "one tick before `until` the snooze still holds",
        );
        assert!(!snooze_active(&wait, now, until), "at `until` the snooze has passed");
        ws.push_task(row);
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        assert_eq!(
            ws.raise_user_wait(
                "proj",
                &TaskId::from("t-1"),
                &orchestrator,
                until - std::time::Duration::from_secs(1),
            ),
            Err(MoveError::RaiseSnoozedWait),
            "the raise refuses one tick before `until`, as snooze_active holds",
        );
        let raised = ws
            .raise_user_wait("proj", &TaskId::from("t-1"), &orchestrator, until)
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(
            raised.waiting_on.as_ref().and_then(|wait| wait.raised_at),
            Some(until),
            "the raise lands at `until`, where snooze_active lets go",
        );
    }

    #[test]
    fn raise_refuses_a_wrong_version() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-raise-version");
        let mut row = user_waiting("t-1", "sign this off", raise_now());
        row.version = 3;
        ws.push_task(row);
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        assert_eq!(
            ws.raise_user_wait_at_version(
                "proj",
                &TaskId::from("t-1"),
                &orchestrator,
                Some(2),
                raise_now(),
            ),
            Err(MoveError::VersionMismatch { expected: 2, current: 3 }),
        );
        let raised = ws
            .raise_user_wait_at_version(
                "proj",
                &TaskId::from("t-1"),
                &orchestrator,
                Some(3),
                raise_now(),
            )
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(raised.version, 4, "the raise at the read version lands");
    }

    #[test]
    fn raise_resolves_a_unique_prefix_and_refuses_an_ambiguous_one() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-raise-prefix");
        ws.push_task(user_waiting("t-alpha", "sign this off", raise_now()));
        ws.push_task(user_waiting("t-gamma-1", "first", raise_now()));
        ws.push_task(user_waiting("t-gamma-2", "second", raise_now()));
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");

        let raised = ws
            .raise_user_wait("proj", &TaskId::from("t-al"), &orchestrator, raise_now())
            .expect("no refusal")
            .expect("a unique prefix resolves");
        assert_eq!(raised.id, TaskId::from("t-alpha"), "the unique prefix names the row");
        assert!(raised.waiting_on.as_ref().is_some_and(|wait| wait.raised_at.is_some()));

        let refused = ws
            .raise_user_wait("proj", &TaskId::from("t-gamma"), &orchestrator, raise_now())
            .expect_err("a prefix matching two rows is refused");
        assert!(
            matches!(refused, MoveError::Ambiguous(ref candidates) if candidates.len() == 2),
            "the refusal names both candidates: {refused:?}",
        );
        for id in ["t-gamma-1", "t-gamma-2"] {
            let row = ws
                .tasks_for_project("proj")
                .into_iter()
                .find(|task| task.id == TaskId::from(id))
                .expect("the row");
            assert_eq!(
                row.waiting_on.as_ref().and_then(|wait| wait.raised_at),
                None,
                "the refused raise stamped nothing on {id}",
            );
        }
    }

    #[test]
    fn raise_returns_none_for_a_missing_id() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-raise-missing");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        assert_eq!(
            ws.raise_user_wait("proj", &TaskId::from("ghost"), &orchestrator, raise_now()),
            Ok(None),
            "a missing id is the not-found answer, not a refusal",
        );
    }

    #[test]
    fn raise_leaves_since_status_and_history_alone_and_persists() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-raise-persist");
        install_db(&ws, dir.path());
        let since = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_699_000_000);
        let now = raise_now();
        let mut row = user_waiting("t-1", "sign this off", since);
        row.request = Some(Request {
            kind: AskKind::Decision,
            question: "Open them?".to_owned(),
            options: vec!["Open them".to_owned(), "Not now".to_owned()],
            class: None,
            answer: None,
        });
        if let Some(wait) = row.waiting_on.as_mut() {
            wait.due = Some(Deadline {
                at: now - std::time::Duration::from_secs(120),
                default: DefaultIfIgnored::Escalate,
                ran_at: Some(now - std::time::Duration::from_secs(60)),
                period_secs: Some(1_800),
            });
            wait.acknowledged_at = Some(now - std::time::Duration::from_secs(90));
            wait.snoozed = Some(forge_primitives::tasks::Snooze {
                until: forge_primitives::tasks::SnoozeUntil::At(
                    now - std::time::Duration::from_secs(10),
                ),
                since: now - std::time::Duration::from_secs(50),
            });
            wait.replan = true;
            wait.parked = false;
        }
        let seeded_wait = row.waiting_on.clone().expect("the seeded wait");
        ws.push_task(row);
        let history_before = history_of(&ws, "proj").len();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        let raised = ws
            .raise_user_wait("proj", &TaskId::from("t-1"), &orchestrator, now)
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(raised.status, TaskStatus::Waiting, "the raise is no transition");
        let mut expected = seeded_wait;
        expected.raised_at = Some(now);
        assert_eq!(
            raised.waiting_on.as_ref(),
            Some(&expected),
            "the raise stamps raised_at and leaves every other wait field alone",
        );
        assert_eq!(
            raised.request.as_ref().map(|request| request.question.as_str()),
            Some("Open them?"),
            "the request is untouched",
        );
        assert_eq!(history_of(&ws, "proj").len(), history_before, "no history row is written");

        // The write is durable: the store reads the same wait back.
        let stored = crate::store::tasks::list(ws.db.lock().as_ref().expect("db installed"))
            .expect("the store lists");
        let persisted =
            stored.iter().find(|task| task.id == TaskId::from("t-1")).expect("the row persisted");
        assert_eq!(persisted.status, TaskStatus::Waiting, "the stored row stays waiting");
        assert_eq!(
            persisted.waiting_on.as_ref(),
            Some(&expected),
            "the stored row carries the same wait with only raised_at moved",
        );
    }

    /// A second raise moves the stamp again: the re-raise identity is the
    /// latest raise time, not the first one.
    #[test]
    fn a_raise_moves_an_existing_stamp() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-raise-moves-stamp");
        install_db(&ws, dir.path());
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        let old = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_699_000_000);
        let now = raise_now();
        let now2 = now + std::time::Duration::from_secs(60);
        let mut row = user_waiting("t-1", "sign this off", old);
        row.owner = Some(orchestrator.clone());
        row.version = 3;
        row.updated_at = old;
        if let Some(wait) = row.waiting_on.as_mut() {
            wait.raised_at = Some(old);
        }
        ws.push_task(row);
        let history_before = history_of(&ws, "proj").len();

        let raised = ws
            .raise_user_wait_at_version("proj", &TaskId::from("t-1"), &orchestrator, Some(3), now)
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(
            raised.waiting_on.as_ref().and_then(|wait| wait.raised_at),
            Some(now),
            "the raise moves the existing stamp to the new raise time",
        );
        assert_eq!(raised.version, 4, "the raise bumps the seeded version");
        assert_eq!(raised.updated_at, now, "and stamps the row's touch with the raise clock");
        assert_eq!(raised.status, TaskStatus::Waiting, "the raise is no transition");
        assert_eq!(history_of(&ws, "proj").len(), history_before, "no history row is written");

        let raised_again = ws
            .raise_user_wait_at_version("proj", &TaskId::from("t-1"), &orchestrator, Some(4), now2)
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(
            raised_again.waiting_on.as_ref().and_then(|wait| wait.raised_at),
            Some(now2),
            "a second raise moves the stamp again rather than keeping the first",
        );
        assert_eq!(raised_again.version, 5, "the second raise bumps the version again");
        assert_eq!(raised_again.updated_at, now2, "and stamps the touch with the second clock");
    }

    #[test]
    fn raise_refuses_a_non_orchestrator_caller() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-raise-caller");
        ws.push_task(user_waiting("t-1", "sign this off", raise_now()));
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");

        assert_eq!(
            ws.raise_user_wait("proj", &TaskId::from("t-1"), &thread, raise_now()),
            Err(MoveError::RaiseOrchestratorOnly),
            "a thread does not re-raise a user wait",
        );
        assert_eq!(
            MoveError::RaiseOrchestratorOnly.to_string(),
            "only the project orchestrator re-raises a user wait; a thread hands the ask to its \
             orchestrator",
            "the refusal names the orchestrator's door",
        );
        let row = &ws.tasks_for_project("proj")[0];
        assert_eq!(
            row.waiting_on.as_ref().and_then(|wait| wait.raised_at),
            None,
            "the refused raise stamps nothing",
        );
    }

    /// The re-raise stamp travels with an identical restate, as the person's
    /// acknowledged and snoozed state does; a changed wait is a new ask and
    /// carries no prior raise stamp.
    #[test]
    fn a_restate_keeps_or_clears_its_raised_stamp_by_detail() {
        let stamp = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_700);
        let ask = || Request {
            kind: AskKind::Clarification,
            question: "sign this off".to_owned(),
            options: Vec::new(),
            class: None,
            answer: None,
        };
        let cases = [
            (
                "sign this off",
                Some(stamp),
                "the owner may restate its wait",
                "a same-wait restate is not new information and keeps the raise stamp",
            ),
            (
                "sign off the other thing",
                None,
                "the owner may change its wait",
                "a changed wait is a new ask and carries no prior raise stamp",
            ),
        ];
        for (detail, expected, expect_msg, message) in cases {
            let dir = tempdir().expect("tempdir");
            let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
            ws.seed_test_project("proj", "/tmp/tp-raise-restate");
            let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
            let mut row = user_waiting("t-1", "sign this off", SystemTime::UNIX_EPOCH);
            row.owner = Some(seat.clone());
            row.request = Some(ask());
            if let Some(wait) = row.waiting_on.as_mut() {
                wait.raised_at = Some(stamp);
            }
            ws.push_task(row);

            let restated = ws
                .wait_request_task_at_version(
                    "proj",
                    &TaskId::from("t-1"),
                    &seat,
                    Some(detail.to_owned()),
                    ask(),
                    None,
                    None,
                )
                .expect(expect_msg);
            assert_eq!(
                restated.waiting_on.as_ref().and_then(|wait| wait.raised_at),
                expected,
                "{message} ({detail})",
            );
        }
    }

    #[test]
    fn a_revive_into_waiting_clears_the_raised_stamp() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-raise-revive");
        let old = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_699_000_000);
        let stamp = raise_now();
        let mut spent = user_waiting("t-1", "sign this off", old);
        spent.status = TaskStatus::Canceled;
        if let Some(wait) = spent.waiting_on.as_mut() {
            wait.raised_at = Some(stamp);
        }
        ws.push_task(spent);

        let revived = ws
            .update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                task.status = TaskStatus::Waiting;
            })
            .expect("no refusal")
            .expect("the row is there");
        let wait = revived.waiting_on.as_ref().expect("the held wait revives");
        assert_eq!(wait.raised_at, None, "a revived wait is a fresh start with no raise stamp");
        assert_ne!(wait.since, Some(old), "and its start is now, not the spent wait's");
        assert_eq!(revived.status, TaskStatus::Waiting, "the row waits again");
    }

    #[test]
    fn a_reopened_look_carries_no_raised_stamp() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-raise-reopen");
        install_db(&ws, dir.path());
        let stamp = raise_now();
        let mut held = look_park(stamp);
        held.raised_at = Some(stamp);
        let mut completed = sample_task("t-1", "proj");
        completed.status = TaskStatus::Completed;
        completed.verify = Some(Verify::User);
        completed.attested = Some(Attestation { evidence: "looks good".to_owned(), at: stamp });
        completed.waiting_on = Some(held);
        ws.push_task(completed);

        let reopened = ws
            .reopen_task("proj", &TaskId::from("t-1"))
            .expect("no refusal")
            .expect("the row is there");
        let wait = reopened.waiting_on.as_ref().expect("the fresh look park");
        assert!(wait.verification, "reopened on the look: {:?}", reopened.waiting_on);
        assert_eq!(wait.raised_at, None, "the reopened look is a fresh park with no raise stamp");
    }

    #[test]
    fn rank_up_swaps_against_the_neighbour() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-rank");
        for (id, rank) in [("first", 0), ("second", 1), ("third", 2)] {
            ws.push_task(Task { rank: Some(rank), ..sample_task(id, "proj") });
        }

        let order = || -> Vec<String> {
            let mut rows: Vec<(i64, String)> = ws
                .tasks_for_project("proj")
                .into_iter()
                .map(|t| (t.rank.unwrap_or(i64::MAX), t.id.as_str().to_owned()))
                .collect();
            rows.sort();
            rows.into_iter().map(|(_, id)| id).collect()
        };

        ws.rank_task("proj", &TaskId::from("third"), RankMove::Up).expect("no refusal");
        assert_eq!(
            order(),
            vec!["first", "third", "second"],
            "up moves the row one place toward the front, past its neighbour",
        );

        ws.rank_task("proj", &TaskId::from("third"), RankMove::Down).expect("no refusal");
        assert_eq!(
            order(),
            vec!["first", "second", "third"],
            "down moves it one place back, to where it started",
        );

        ws.rank_task("proj", &TaskId::from("third"), RankMove::Top).expect("no refusal");
        let top = ws
            .tasks_for_project("proj")
            .into_iter()
            .min_by_key(|t| t.rank.unwrap_or(i64::MAX))
            .expect("a row");
        assert_eq!(top.id, TaskId::from("third"), "top puts it above everything");
    }

    /// A drag's drop position is a rank: the row sits directly above the row
    /// it was dropped on, and a drop below everything is the end of the lane.
    #[test]
    fn a_drop_position_ranks_the_row_where_it_landed() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-drop");
        for (id, rank) in [("first", 0), ("second", 1), ("third", 2)] {
            ws.push_task(Task { rank: Some(rank), ..sample_task(id, "proj") });
        }

        let order = || -> Vec<String> {
            let mut rows: Vec<(i64, String)> = ws
                .tasks_for_project("proj")
                .into_iter()
                .map(|t| (t.rank.unwrap_or(i64::MAX), t.id.as_str().to_owned()))
                .collect();
            rows.sort();
            rows.into_iter().map(|(_, id)| id).collect()
        };

        // Dragged DOWN past its neighbours: the row it lands above is found
        // in the queue the drag leaves, so "first" sits directly above
        // "third" rather than at the end behind it.
        ws.rank_task("proj", &TaskId::from("first"), RankMove::Before(Some("third".to_owned())))
            .expect("no refusal");
        assert_eq!(
            order(),
            vec!["second", "first", "third"],
            "the drop lands directly above the row it was dropped on",
        );

        ws.rank_task("proj", &TaskId::from("second"), RankMove::Before(None)).expect("no refusal");
        assert_eq!(
            order(),
            vec!["first", "third", "second"],
            "and a drop below every card is the end of the queue",
        );
    }

    #[test]
    fn claim_sets_owner_and_in_progress_in_one_write() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-claim");
        install_db(&ws, dir.path());
        ws.push_task(sample_task("t-1", "proj"));
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");

        let claimed =
            ws.claim_task("proj", &thread, &TaskId::from("t-1")).expect("the row is free");
        assert_eq!(claimed.owner.as_ref().map(SessionSlot::label), Some("w-1"));
        assert_eq!(claimed.status, TaskStatus::InProgress, "owner and status in one write");
        assert_eq!(claimed.version, 1, "the claim is the row's first write");
        let history = history_of(&ws, "proj");
        assert_eq!(history.len(), 2, "creation and the claim: {history:?}");
        let claim = history.last().expect("the claim's transition");
        assert_eq!(claim.from, Some(TaskStatus::Pending));
        assert_eq!(claim.to, TaskStatus::InProgress);
        assert_eq!(claim.by, By::Seat(thread));
    }

    /// Every write the row takes moves its version, so an update naming
    /// the version it read can tell a lost write from a clean one. Row
    /// creation is version 0; nothing else leaves it where it was.
    #[test]
    fn every_write_bumps_the_version() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-version");
        install_db(&ws, dir.path());
        ws.push_task(sample_task("t-1", "proj"));
        let version = |ws: &Workspace| {
            ws.tasks_for_project("proj").into_iter().next().expect("the row").version
        };
        assert_eq!(version(&ws), 0, "creation is version 0");

        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.update_task("proj", &TaskId::from("t-1"), By::Seat(thread.clone()), |task| {
            task.active_form = Some("fixing the rail".to_owned());
        })
        .expect("no refusal")
        .expect("the row is there");
        assert_eq!(version(&ws), 1, "an update is a write");
        ws.claim_task_at_version("proj", &thread, &TaskId::from("t-1"), None).expect("claim");
        assert_eq!(version(&ws), 2, "a claim is a write");
        ws.wait_task_at_version(
            "proj",
            &TaskId::from("t-1"),
            &thread,
            WaitingKind::Resource,
            None,
            None,
            &[],
            None,
        )
        .expect("wait");
        assert_eq!(version(&ws), 3, "a wait is a write");
    }

    /// An update that names the version it read lands; one naming a version
    /// the row has left is refused with both numbers, and nothing moves.
    #[test]
    fn a_stale_version_is_refused_naming_both() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-version-mismatch");
        ws.push_task(sample_task("t-1", "proj"));
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");

        ws.update_task_at_version(
            "proj",
            &TaskId::from("t-1"),
            By::Seat(thread.clone()),
            Some(0),
            |task| {
                task.active_form = Some("the first write".to_owned());
                Ok(())
            },
        )
        .expect("no refusal")
        .expect("the row is there");

        assert_eq!(
            ws.update_task_at_version(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(thread),
                Some(0),
                |task| {
                    task.active_form = Some("the lost write".to_owned());
                    Ok(())
                },
            ),
            Err(MoveError::VersionMismatch { expected: 0, current: 1 }),
            "a write naming the version it read before another landed is refused",
        );
        let stored = &ws.tasks_for_project("proj")[0];
        assert_eq!(stored.active_form.as_deref(), Some("the first write"), "nothing moved");
        assert_eq!(stored.version, 1, "and the refused write did not bump the version");
    }

    /// A claim that names the version it read lands; one naming a version the
    /// row has left is refused with both numbers, and nothing moves. Deletes
    /// the version check from the claim door and the stale claim advances the
    /// row instead.
    #[test]
    fn a_stale_version_claim_is_refused_naming_both() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-claim-version");
        let mut task = sample_task("t-1", "proj");
        task.version = 3;
        ws.push_task(task);
        let id = TaskId::from("t-1");
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");

        assert_eq!(
            ws.claim_task_at_version("proj", &thread, &id, Some(2)),
            Err(ClaimError::VersionMismatch { expected: 2, current: 3 }),
            "a claim naming the version it read before another write landed is refused",
        );
        let stored = ws.tasks_for_project("proj");
        let row = stored.iter().find(|task| task.id == id).expect("the row");
        assert_eq!(row.status, TaskStatus::Pending, "nothing moved");
        assert_eq!(row.owner, None, "no owner was written");
        assert_eq!(row.version, 3, "and the refused claim did not bump the version");

        let claimed = ws
            .claim_task_at_version("proj", &thread, &id, Some(3))
            .expect("the claim at the read version lands");
        assert_eq!(claimed.owner.as_ref().map(SessionSlot::label), Some("w-1"));
        assert_eq!(claimed.status, TaskStatus::InProgress, "the claim lands in one write");
        assert_eq!(claimed.version, 4, "and bumps the version");
    }

    /// A wait that names the version it read lands; one naming a version the
    /// row has left is refused with both numbers, and nothing moves. Deletes
    /// the version check from the wait door and the stale wait moves the row
    /// instead.
    #[test]
    fn a_stale_version_wait_is_refused_naming_both() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-wait-version");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        let mut task = sample_task("t-1", "proj");
        task.owner = Some(seat.clone());
        task.version = 3;
        ws.push_task(task);
        let id = TaskId::from("t-1");

        assert_eq!(
            ws.wait_task_at_version(
                "proj",
                &id,
                &seat,
                WaitingKind::Resource,
                None,
                None,
                &[],
                Some(2),
            ),
            Err(MoveError::VersionMismatch { expected: 2, current: 3 }),
            "a wait naming the version it read before another write landed is refused",
        );
        let stored = ws.tasks_for_project("proj");
        let row = stored.iter().find(|task| task.id == id).expect("the row");
        assert_eq!(row.status, TaskStatus::Pending, "nothing moved");
        assert_eq!(row.waiting_on, None, "no wait landed");
        assert_eq!(row.version, 3, "and the refused wait did not bump the version");

        let waited = ws
            .wait_task_at_version(
                "proj",
                &id,
                &seat,
                WaitingKind::Resource,
                None,
                None,
                &[],
                Some(3),
            )
            .expect("the wait at the read version lands");
        assert_eq!(waited.status, TaskStatus::Waiting, "the wait moves the row to waiting");
        assert_eq!(waited.version, 4, "and bumps the version");
    }

    /// A delete that names the version it read lands; one naming a version
    /// the tree root has left is refused with both numbers, and nothing moves.
    /// Deletes the version check from the delete door and the stale delete
    /// removes the tree instead.
    #[test]
    fn a_stale_version_delete_is_refused_naming_both() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-delete-version");
        ws.push_task(sample_task("epic", "proj"));
        ws.push_task(sample_task_with_parent("child", Some("epic"), "proj"));
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.update_task("proj", &TaskId::from("epic"), By::Seat(orchestrator), |task| {
            task.active_form = Some("the first write".to_owned());
        })
        .expect("no refusal")
        .expect("the row is there");

        assert_eq!(
            ws.remove_task_tree_at_version("proj", &TaskId::from("epic"), Some(0)),
            Err(MoveError::VersionMismatch { expected: 0, current: 1 }),
            "a delete naming the version it read before another write landed is refused",
        );
        assert_eq!(
            subjects(&ws.tasks_for_project("proj")),
            ["subject epic".to_owned(), "subject child".to_owned()],
            "and the tree did not move",
        );

        let removed = ws
            .remove_task_tree_at_version("proj", &TaskId::from("epic"), Some(1))
            .expect("the delete at the read version lands");
        assert_eq!(
            subjects(&removed),
            ["subject epic".to_owned(), "subject child".to_owned()],
            "the whole tree goes",
        );
        assert!(ws.tasks_for_project("proj").is_empty(), "and nothing stays on the board");
    }

    #[test]
    fn a_claim_of_a_live_seats_row_is_refused_by_name() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-claim-live");
        live_thread(&ws, "proj", "w-1");
        let mut task = sample_task("t-1", "proj");
        task.owner = Some(SessionSlot::thread("TestOrg", "proj", "w-1"));
        ws.push_task(task);
        let other = SessionSlot::thread("TestOrg", "proj", "w-2");

        assert_eq!(
            ws.claim_task("proj", &other, &TaskId::from("t-1")),
            Err(ClaimError::OwnedByLiveSeat("w-1".to_owned())),
            "a live seat's row is refused by name",
        );
    }

    /// A dead owner's row is nobody's: a claim on it is the explicit
    /// re-dispatch the design asks for, not a race.
    #[test]
    fn a_dead_owners_row_can_be_reclaimed() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-claim-dead");
        let mut task = sample_task("t-1", "proj");
        task.owner = Some(SessionSlot::thread("TestOrg", "proj", "gone"));
        ws.push_task(task);
        let thread = SessionSlot::thread("TestOrg", "proj", "w-2");

        let claimed = ws
            .claim_task("proj", &thread, &TaskId::from("t-1"))
            .expect("a dead owner does not hold a row");
        assert_eq!(claimed.owner.as_ref().map(SessionSlot::label), Some("w-2"));
    }

    #[test]
    fn a_second_in_progress_row_for_one_thread_is_refused() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-claim-wip");
        ws.push_task(sample_task("t-1", "proj"));
        ws.push_task(sample_task("t-2", "proj"));
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.claim_task("proj", &thread, &TaskId::from("t-1")).expect("first claim");

        assert_eq!(
            ws.claim_task("proj", &thread, &TaskId::from("t-2")),
            Err(ClaimError::AlreadyWorking),
            "one in progress per thread",
        );
    }

    /// A pick reserved for the user is nobody's to claim (#2423/C).
    #[test]
    fn a_reserved_pick_is_not_claimable() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-claim-reserved");
        ws.push_task(Task { reserved: Some(ReservedBy::User), ..sample_task("kept", "proj") });
        ws.push_task(sample_task("free", "proj"));
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");

        assert_eq!(
            ws.claim_task("proj", &thread, &TaskId::from("kept")),
            Err(ClaimError::Reserved),
            "a reserved row is the user's pick, refused by name",
        );
        let claimed =
            ws.claim_task("proj", &thread, &TaskId::from("free")).expect("the free row is there");
        assert_eq!(claimed.id, TaskId::from("free"), "the unreserved row is claimable");
    }

    /// The reservation is the user's to set and release, and the write
    /// returns the row as it stands after it.
    #[test]
    fn a_pick_is_reserved_and_released() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-reserve");
        ws.push_task(sample_task("t-1", "proj"));

        let reserved = ws
            .reserve_task("proj", &TaskId::from("t-1"), true)
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(reserved.reserved, Some(ReservedBy::User), "the pick is the user's");
        assert_eq!(
            ws.tasks_for_project("proj")[0].reserved,
            Some(ReservedBy::User),
            "and the write persists",
        );

        let released = ws
            .reserve_task("proj", &TaskId::from("t-1"), false)
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(released.reserved, None, "releasing clears it");
    }

    /// A thread is handed a row by the short id a person writes, so an
    /// id a caller states resolves to the row it names: exactly when the
    /// id is complete, and by unique prefix otherwise. Two rows sharing
    /// the prefix is a refusal that names them - not the "no such row"
    /// that sends the caller back to the board to copy a uuid. Claim, wait,
    /// update and an exact id that prefixes a longer one all resolve the
    /// same way.
    #[test]
    fn stated_ids_resolve_by_exact_match_or_unique_prefix() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-stated-id-prefix");
        // Child rows: completing a ROOT closes and archives, which is its
        // own test.
        ws.push_task(Task {
            parent: Some(TaskId::from("epic")),
            ..named_task("7ed0aaaa-0000-4000-8000-000000000001", "fix the rail", "proj")
        });
        ws.push_task(Task {
            parent: Some(TaskId::from("epic")),
            ..named_task("7ed0bbbb-0000-4000-8000-000000000002", "add tests", "proj")
        });
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        let seat = By::Seat(SessionSlot::orchestrator("TestOrg", "proj"));

        let refused = ws
            .claim_task("proj", &thread, &TaskId::from("7ed0"))
            .expect_err("two rows carry that prefix");
        let said = refused.to_string();
        assert!(said.contains("7ed0aaaa-0000-4000-8000-000000000001"), "one row is named: {said}");
        assert!(said.contains("7ed0bbbb-0000-4000-8000-000000000002"), "and the other: {said}");

        let unknown = ws
            .claim_task("proj", &thread, &TaskId::from("ffff"))
            .expect_err("no row carries that prefix");
        assert!(
            unknown.to_string().contains("no such row"),
            "an id naming no row answers as it always did: {unknown}",
        );

        let claimed = ws
            .claim_task("proj", &thread, &TaskId::from("7ed0bb"))
            .expect("one row carries that prefix");
        assert_eq!(
            claimed.id,
            TaskId::from("7ed0bbbb-0000-4000-8000-000000000002"),
            "the prefix landed on its row",
        );

        // The blocker resolves the same way, and the full id is what
        // lands in the wait - the release matches it exactly.
        let waited = ws
            .wait_task(
                "proj",
                &TaskId::from("7ed0bb"),
                &thread,
                WaitingKind::Dependency,
                None,
                Some(&TaskId::from("7ed0aa")),
            )
            .expect("the owner may wait its own row");
        assert_eq!(waited.id, TaskId::from("7ed0bbbb-0000-4000-8000-000000000002"));
        assert_eq!(
            waited.waiting_on.as_ref().map(|wait| wait.on.clone()),
            Some(vec![TaskId::from("7ed0aaaa-0000-4000-8000-000000000001")]),
            "the blocker is stored as the row its prefix named",
        );

        let refused = ws
            .wait_task("proj", &TaskId::from("7ed0"), &thread, WaitingKind::User, None, None)
            .expect_err("two rows carry that prefix");
        assert!(
            refused.to_string().contains("7ed0bbbb-0000-4000-8000-000000000002"),
            "the refusal names the rows it matched: {refused}",
        );

        let refused = ws
            .update_task("proj", &TaskId::from("7ed0"), seat.clone(), |task| {
                task.status = TaskStatus::Completed;
            })
            .expect_err("two rows carry that prefix");
        let said = refused.to_string();
        assert!(
            said.contains("7ed0aaaa-0000-4000-8000-000000000001")
                && said.contains("7ed0bbbb-0000-4000-8000-000000000002"),
            "the refusal names both rows it matched: {said}",
        );

        let moved = ws
            .update_task("proj", &TaskId::from("7ed0bb"), seat, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(moved.id, TaskId::from("7ed0bbbb-0000-4000-8000-000000000002"));
        assert_eq!(moved.status, TaskStatus::Completed, "the prefix moved its own row");

        // An exact id is a name, not a prefix of somebody else's: the row
        // it spells wins over the rows it merely starts.
        ws.push_task(named_task("7ed0", "the exact row", "proj"));
        let claimed = ws
            .claim_task("proj", &thread, &TaskId::from("7ed0"))
            .expect("the exact id names its row");
        assert_eq!(claimed.id, TaskId::from("7ed0"), "the exact row, not the one it prefixes");
    }

    /// The row's owner reads before its blocker does: a caller waiting a
    /// row that is not its own hears that, whatever it puts in `on`.
    #[test]
    fn a_wait_checks_ownership_before_it_resolves_the_blocker() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-wait-owner-first");
        ws.push_task(sample_task("t-1", "proj"));
        let holder = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.claim_task("proj", &holder, &TaskId::from("t-1")).expect("claim");

        let other = SessionSlot::thread("TestOrg", "proj", "w-2");
        assert_eq!(
            ws.wait_task(
                "proj",
                &TaskId::from("t-1"),
                &other,
                WaitingKind::Dependency,
                None,
                Some(&TaskId::from("ghost")),
            ),
            Err(MoveError::NotOwner),
            "the refusal is about the row, not the blocker it named",
        );
    }

    #[test]
    fn a_waiting_row_is_not_claimable_until_its_wait_resolves() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-claim-wait");
        ws.push_task(sample_task("blocker", "proj"));
        ws.push_task(sample_task("t-2", "proj"));
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.claim_task("proj", &thread, &TaskId::from("t-2"))
            .expect("claim the row before waiting it");
        ws.wait_task(
            "proj",
            &TaskId::from("t-2"),
            &thread,
            WaitingKind::Dependency,
            Some("the board read has to land first".to_owned()),
            Some(&TaskId::from("blocker")),
        )
        .expect("the owner may wait its own row");
        assert_eq!(
            ws.claim_task("proj", &thread, &TaskId::from("t-2")),
            Err(ClaimError::Waiting),
            "a waiting row is in play, not startable",
        );

        // The blocker ending - canceled, not completed - clears the wait.
        ws.update_task(
            "proj",
            &TaskId::from("blocker"),
            By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
            |task| task.status = TaskStatus::Canceled,
        )
        .expect("no refusal")
        .expect("the blocker is there");
        let t2 = ws.tasks_for_project("proj").into_iter().find(|t| t.id == TaskId::from("t-2"));
        let t2 = t2.expect("t-2 is live");
        assert_eq!(t2.status, TaskStatus::Pending, "a canceled blocker still clears the wait");
        assert_eq!(t2.waiting_on, None);
        ws.claim_task("proj", &thread, &TaskId::from("t-2"))
            .expect("and the row is claimable again");
    }

    /// The live shape: a thread parks its row on a decision wait - the
    /// answer is the user's look, typically - and another seat completes
    /// the row once that answer is in hand. The completion applies, and
    /// the wait clears as its consequence.
    #[test]
    fn another_seat_completes_a_row_parked_on_a_decision_wait() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-complete-parked");
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(thread.clone()), ..sample_task("t-1", "proj") });
        ws.claim_task("proj", &thread, &TaskId::from("t-1")).expect("claim");
        ws.wait_request_task_at_version(
            "proj",
            &TaskId::from("t-1"),
            &thread,
            Some("the user's look".to_owned()),
            Request {
                kind: AskKind::Clarification,
                question: "the user's look".to_owned(),
                options: Vec::new(),
                class: None,
                answer: None,
            },
            None,
            None,
        )
        .expect("the owner may wait its own row");

        let moved = ws
            .update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
                |task| {
                    task.status = TaskStatus::Completed;
                },
            )
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(moved.status, TaskStatus::Completed, "the completion applies as asked");
        assert_eq!(moved.waiting_on, None, "and the wait clears as its consequence");
    }

    /// A row already waiting on the user's own look cannot be completed
    /// through `tasks__update` - the look is what completes it - and the
    /// refusal names the wait it sits on and what clears it, rather than
    /// answering with the row still waiting as though the completion had
    /// applied.
    #[test]
    fn completing_a_verification_wait_is_refused_naming_the_look() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-refuse-look");
        row_awaiting_look(&ws, "t-1");

        let refused = ws
            .update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
                |task| {
                    task.status = TaskStatus::Completed;
                },
            )
            .expect_err("the user's look is what completes a verification wait");
        assert_eq!(
            refused,
            MoveError::WaitingOnLook,
            "the look's own refusal, not one that merely mentions a look",
        );

        let stored = ws.tasks_for_project("proj");
        assert_eq!(stored[0].status, TaskStatus::Waiting, "and the row keeps waiting for the look");
    }

    /// The reported sequence, not just the seeded state (#2414): a thread
    /// parks its row on a dependency wait through `tasks__wait`, then
    /// another seat completes it. On a verify=user row the completion is
    /// refused by name, naming the wait, and the dependency wait survives
    /// untouched.
    #[test]
    fn completing_a_waiting_user_bound_row_is_refused_by_name() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-complete-waiting");
        ws.push_task(sample_task("blocker", "proj"));
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task {
            verify: Some(Verify::User),
            owner: Some(thread.clone()),
            ..sample_task("t-1", "proj")
        });
        ws.claim_task("proj", &thread, &TaskId::from("t-1")).expect("claim");
        ws.wait_task(
            "proj",
            &TaskId::from("t-1"),
            &thread,
            WaitingKind::Dependency,
            Some("the board read has to land first".to_owned()),
            Some(&TaskId::from("blocker")),
        )
        .expect("the owner may wait its own row");

        let refused = ws
            .update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
                |task| {
                    task.status = TaskStatus::Completed;
                },
            )
            .expect_err("the gate would trade the dependency wait for a look park");
        assert_eq!(
            refused,
            MoveError::CompletingWhileWaiting("a dependency on blocker".to_owned()),
            "the refusal names the wait the row sits on",
        );
        assert!(
            refused.to_string().contains("a dependency on blocker"),
            "and the words a caller reads name it too: {refused}",
        );
        let stored = ws.tasks_for_project("proj");
        let row = stored.iter().find(|task| task.id == TaskId::from("t-1")).expect("the row");
        assert_eq!(row.status, TaskStatus::Waiting, "the row keeps the status it held");
        let held = row.waiting_on.as_ref().expect("the wait it held");
        assert_eq!(
            (held.kind, held.detail.as_deref(), held.on.first(), held.verification, held.parked),
            (
                Some(WaitingKind::Dependency),
                Some("the board read has to land first"),
                Some(&TaskId::from("blocker")),
                false,
                false
            ),
            "and the wait it held, not a look park the caller never asked for",
        );
        assert!(held.since.is_some(), "the stored wait keeps its own start");
    }

    /// The recovery the refusal advertises (#2414): moving the row off
    /// waiting drops the dependency wait, and the next completion parks it
    /// on the look the way any user-bound completion does.
    #[test]
    fn moving_a_dependency_wait_off_waiting_then_completing_parks_on_the_look() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-move-then-complete");
        ws.push_task(sample_task("blocker", "proj"));
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task {
            verify: Some(Verify::User),
            owner: Some(thread.clone()),
            ..sample_task("t-1", "proj")
        });
        ws.claim_task("proj", &thread, &TaskId::from("t-1")).expect("claim");
        ws.wait_task(
            "proj",
            &TaskId::from("t-1"),
            &thread,
            WaitingKind::Dependency,
            None,
            Some(&TaskId::from("blocker")),
        )
        .expect("the owner may wait its own row");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");

        let moved = ws
            .update_task("proj", &TaskId::from("t-1"), By::Seat(orchestrator.clone()), |task| {
                task.status = TaskStatus::InProgress;
            })
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(moved.status, TaskStatus::InProgress, "the move off waiting lands");
        assert_eq!(moved.waiting_on, None, "and drops the dependency wait");

        let landed = ws
            .update_task("proj", &TaskId::from("t-1"), By::Seat(orchestrator), |task| {
                task.status = TaskStatus::Completed;
            })
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(landed.status, TaskStatus::Waiting, "the gate parks the completion");
        assert!(
            landed.waiting_on.as_ref().is_some_and(|wait| wait.verification),
            "on the user's look: {landed:?}",
        );
    }

    /// The refusal is a seat's, not a state's (#2414): the user's own move
    /// of a waiting verify=user row to completed still parks it on the
    /// look, which is the path the refusal tells a seat to take.
    #[test]
    fn a_user_move_still_parks_a_waiting_user_bound_row() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-user-move-waiting");
        ws.push_task(Task {
            verify: Some(Verify::User),
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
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
            }),
            ..sample_task("t-1", "proj")
        });

        let landed = ws
            .user_move_task("proj", &TaskId::from("t-1"), TaskStatus::Completed)
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(landed.status, TaskStatus::Waiting, "the drag lands as a look park");
        let wait = landed.waiting_on.as_ref().expect("the re-parked look");
        assert!(wait.verification, "with the look the user's own completion is owed: {landed:?}");
        assert!(
            wait.since.is_some(),
            "a re-parked look on a row already waiting is stamped, so its age and a \
             notification's identity are the new wait's: {landed:?}",
        );
    }

    /// **A pre-upgrade look park is stamped when it is rebuilt.** A row
    /// stored before `since` existed holds a value-identical verification
    /// park with no stamp; the drag to completed rebuilds it, and the
    /// construction site is where the new start is written - a comparison
    /// against the old value could not tell the two apart.
    #[test]
    fn a_pre_upgrade_look_park_is_stamped_when_re_parked() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-pre-upgrade-park");
        ws.push_task(Task {
            verify: Some(Verify::User),
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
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
            }),
            ..sample_task("t-1", "proj")
        });

        let landed = ws
            .user_move_task("proj", &TaskId::from("t-1"), TaskStatus::Completed)
            .expect("no refusal")
            .expect("the row is there");
        let wait = landed.waiting_on.as_ref().expect("the rebuilt look park");
        assert!(wait.verification, "it is still the look: {landed:?}");
        assert!(wait.since.is_some(), "the rebuilt park carries its own start: {landed:?}");
    }

    /// **Re-stating the same wait keeps its start.** A repeated `tasks__wait`
    /// with the same kind, words and blocker is the same ask: its age must
    /// not reset and its identity must not change into a second
    /// notification.
    #[test]
    fn a_repeated_identical_wait_keeps_its_start() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-repeat-wait");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });

        let ask = || Request {
            kind: AskKind::Clarification,
            question: "sign this off".to_owned(),
            options: Vec::new(),
            class: None,
            answer: None,
        };
        let first = ws
            .wait_request_task_at_version(
                "proj",
                &TaskId::from("t-1"),
                &seat,
                Some("sign this off".to_owned()),
                ask(),
                None,
                None,
            )
            .expect("the owner may wait its own row");
        let started = first.waiting_on.as_ref().and_then(|wait| wait.since).expect("stamped");
        let again = ws
            .wait_request_task_at_version(
                "proj",
                &TaskId::from("t-1"),
                &seat,
                Some("sign this off".to_owned()),
                ask(),
                None,
                None,
            )
            .expect("a repeated wait is allowed");
        assert_eq!(
            again.waiting_on.as_ref().and_then(|wait| wait.since),
            Some(started),
            "the same wait keeps its start",
        );
    }

    /// **A wait stored before `since` existed keeps its creation.** The
    /// restate of a legacy wait falls back to the row's creation, the same
    /// instant `wait_started` reads, instead of stamping now and making the
    /// wait look new.
    #[test]
    fn a_legacy_wait_restated_keeps_its_creation_as_its_start() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-legacy-since");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        let created = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(500);
        let ask = || Request {
            kind: AskKind::Clarification,
            question: "sign this off".to_owned(),
            options: Vec::new(),
            class: None,
            answer: None,
        };
        ws.push_task(Task {
            owner: Some(seat.clone()),
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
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
            }),
            request: Some(ask()),
            created_at: created,
            ..sample_task("t-1", "proj")
        });

        let restated = ws
            .wait_request_task_at_version(
                "proj",
                &TaskId::from("t-1"),
                &seat,
                Some("sign this off".to_owned()),
                ask(),
                None,
                None,
            )
            .expect("the owner may restate its wait");
        assert_eq!(
            restated.waiting_on.as_ref().and_then(|wait| wait.since),
            Some(created),
            "the legacy wait keeps its creation, not the restate's instant",
        );
    }

    /// **The reader's own state on the same ask travels with it.** An
    /// identical restate keeps the acknowledgement and the snooze the
    /// person already gave the ask; a changed ask clears both, because it
    /// is new information.
    #[test]
    fn an_identical_restate_keeps_the_acknowledgement_and_snooze() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-repeat-seen");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        let seen_at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(400);
        let snooze = forge_primitives::tasks::Snooze {
            until: forge_primitives::tasks::SnoozeUntil::Activity,
            since: std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(300),
        };
        let ask = || Request {
            kind: AskKind::Clarification,
            question: "sign this off".to_owned(),
            options: Vec::new(),
            class: None,
            answer: None,
        };
        ws.push_task(Task {
            owner: Some(seat.clone()),
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some("sign this off".to_owned()),
                on: Vec::new(),
                verification: false,
                parked: false,
                replan: false,
                question: None,
                due: None,
                acknowledged_at: Some(seen_at),
                snoozed: Some(snooze),
                // A live wait: a spent one is never the same wait, which
                // the terminal-row and spent-wait tests pin.
                expired_at: None,
                since: Some(std::time::SystemTime::UNIX_EPOCH),
                raised_at: None,
            }),
            request: Some(ask()),
            ..sample_task("t-1", "proj")
        });

        let restated = ws
            .wait_request_task_at_version(
                "proj",
                &TaskId::from("t-1"),
                &seat,
                Some("sign this off".to_owned()),
                ask(),
                None,
                None,
            )
            .expect("the owner may restate its wait");
        let wait = restated.waiting_on.as_ref().expect("a wait holds");
        assert_eq!(wait.acknowledged_at, Some(seen_at), "the acknowledgement survives");
        assert_eq!(wait.snoozed, Some(snooze), "and the snooze");

        let changed = ws
            .wait_request_task_at_version(
                "proj",
                &TaskId::from("t-1"),
                &seat,
                Some("sign off the other thing".to_owned()),
                ask(),
                None,
                None,
            )
            .expect("the owner may change its wait");
        let wait = changed.waiting_on.as_ref().expect("a wait holds");
        assert!(wait.acknowledged_at.is_none(), "a new ask is unseen");
        assert!(wait.snoozed.is_none(), "and unsnoozed");
    }

    /// **A restate on a terminal row is a new ask, not a revival.** An
    /// expire default cancels the row and keeps its wait for the record; an
    /// identical restate must mint a fresh deadline and clear the spent and
    /// the seen state, never revive the deadline that already ran.
    #[test]
    fn an_identical_restate_on_a_canceled_row_is_a_new_wait() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-expired-restate");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        let ask = || Request {
            kind: AskKind::Clarification,
            question: "sign this off".to_owned(),
            options: Vec::new(),
            class: None,
            answer: None,
        };
        let spent = Deadline {
            at: std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000),
            default: DefaultIfIgnored::Expire,
            ran_at: Some(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2_000)),
            period_secs: Some(1_800),
        };
        ws.push_task(Task {
            owner: Some(seat.clone()),
            status: TaskStatus::Canceled,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some("sign this off".to_owned()),
                on: Vec::new(),
                verification: false,
                parked: false,
                replan: false,
                question: None,
                due: Some(spent),
                acknowledged_at: Some(
                    std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(400),
                ),
                snoozed: None,
                expired_at: Some(
                    std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(3_000),
                ),
                since: Some(
                    std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(500),
                ),
                raised_at: None,
            }),
            request: Some(ask()),
            ..sample_task("t-1", "proj")
        });

        let restated = ws
            .wait_request_task_at_version(
                "proj",
                &TaskId::from("t-1"),
                &seat,
                Some("sign this off".to_owned()),
                ask(),
                None,
                None,
            )
            .expect("the owner may restate its wait");
        assert_eq!(restated.status, TaskStatus::Waiting, "the ask opens a fresh wait");
        let wait = restated.waiting_on.as_ref().expect("a wait holds");
        assert!(wait.expired_at.is_none(), "the spent marker is not carried");
        assert!(wait.acknowledged_at.is_none(), "nor the acknowledgement of the spent ask");
        let due = wait.due.expect("a fresh deadline is minted");
        assert_eq!(due.default, DefaultIfIgnored::Escalate, "the default for a new ask");
        assert!(due.ran_at.is_none(), "and it has not run");
        assert!(due.at > std::time::SystemTime::now(), "the deadline is in the future");
        assert_ne!(due.at, spent.at, "not the instant that already passed");
    }

    /// **The overrun retirement reads the row's status.** A waiting chase
    /// park with an inverted open tail retires its overrun on the estimate
    /// that covers the work actually done, not the tail the wait would add.
    #[test]
    fn a_restated_estimate_retires_an_overrun_on_the_works_actual_time() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("open db");
        ws.install_db_for_test(db);
        ws.seed_test_project("proj", "/tmp/tp-retire-tail");
        let at =
            |secs: u64| std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        let mut row = sample_task("t-1", "proj");
        row.status = TaskStatus::Waiting;
        row.estimate =
            Some(forge_primitives::tasks::Estimate { words: "50s".to_owned(), secs: 50 });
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
            since: Some(at(10)),
            raised_at: None,
        });
        ws.seed_test_task(row);
        {
            let guard = ws.db.lock();
            let moves = [
                TaskTransition {
                    task_id: TaskId::from("t-1"),
                    project_name: "proj".to_owned(),
                    from: Some(TaskStatus::Pending),
                    to: TaskStatus::InProgress,
                    at: at(10),
                    by: By::System,
                },
                TaskTransition {
                    task_id: TaskId::from("t-1"),
                    project_name: "proj".to_owned(),
                    from: Some(TaskStatus::InProgress),
                    to: TaskStatus::Waiting,
                    at: at(25),
                    by: By::System,
                },
                // Applied after the wait, stamped before it: the tail sorts
                // last on a waiting row.
                TaskTransition {
                    task_id: TaskId::from("t-1"),
                    project_name: "proj".to_owned(),
                    from: Some(TaskStatus::Waiting),
                    to: TaskStatus::InProgress,
                    at: at(30),
                    by: By::System,
                },
            ];
            crate::store::task_history::append(guard.as_ref().expect("db"), &moves)
                .expect("history");
        }

        let retired = ws
            .update_task("proj", &TaskId::from("t-1"), By::System, |task| {
                task.estimate =
                    Some(forge_primitives::tasks::Estimate { words: "20s".to_owned(), secs: 20 });
            })
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(
            retired.waiting_on.as_ref().and_then(|wait| wait.detail.as_deref()),
            None,
            "the overrun is retired: 15s of work fits the 20s estimate",
        );
    }

    /// **A reworked decision is a new wait.** The same-wait test compares
    /// the request's options and class, so changing what is being asked
    /// starts a new wait: the orchestrator's park does not carry over to a question
    /// it was never given, while an identical restate keeps it.
    #[test]
    fn a_reworked_decision_is_a_new_wait() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-reworked-wait");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        let decision = |options: &[&str]| Request {
            kind: AskKind::Decision,
            question: "which shape".to_owned(),
            options: options.iter().map(|option| (*option).to_owned()).collect(),
            class: None,
            answer: None,
        };
        let wait = |options: &[&str]| {
            ws.wait_request_task_at_version(
                "proj",
                &TaskId::from("t-1"),
                &seat,
                Some("pick the shape".to_owned()),
                decision(options),
                None,
                None,
            )
            .expect("the owner may wait its own row")
        };
        let park = || {
            ws.update_task("proj", &TaskId::from("t-1"), By::System, |task| {
                if let Some(wait) = task.waiting_on.as_mut() {
                    wait.parked = true;
                }
            })
            .expect("no refusal")
            .expect("the row is there")
        };

        wait(&["a", "b"]);
        park();
        let reworked = wait(&["a", "c"]);
        let held = reworked.waiting_on.as_ref().expect("a wait holds");
        assert!(
            !held.parked,
            "the park belongs to the question it was given, not a reworked one: {held:?}",
        );

        park();
        let restated = wait(&["a", "c"]);
        assert!(
            restated.waiting_on.as_ref().expect("a wait holds").parked,
            "the identical question keeps the park",
        );

        // The question itself is part of the ask: a new one is a new wait.
        park();
        let requestioned = ws
            .wait_request_task_at_version(
                "proj",
                &TaskId::from("t-1"),
                &seat,
                Some("pick the shape".to_owned()),
                Request { question: "which shape next".to_owned(), ..decision(&["a", "c"]) },
                None,
                None,
            )
            .expect("the owner may re-ask");
        assert!(
            !requestioned.waiting_on.as_ref().expect("a wait holds").parked,
            "a re-worded question is a new wait",
        );

        // And a teaching's class names the trouble the lesson settles: a
        // different class is a different lesson.
        let teaching = |class: &str| Request {
            kind: AskKind::Teaching,
            question: "how to triage the gate".to_owned(),
            options: Vec::new(),
            class: Some(class.to_owned()),
            answer: None,
        };
        let teach = |class: &str| {
            ws.wait_request_task_at_version(
                "proj",
                &TaskId::from("t-1"),
                &seat,
                Some("pick the shape".to_owned()),
                teaching(class),
                None,
                None,
            )
            .expect("the owner may ask")
        };
        teach("flaky-gate");
        park();
        let reclassified = teach("flaky-rig");
        assert!(
            !reclassified.waiting_on.as_ref().expect("a wait holds").parked,
            "a reclassified lesson is a new wait",
        );
    }

    /// **A restated deadline is the same one by its period, and a restate
    /// re-times nothing.** The facade mints a fresh instant on every call,
    /// so a same-words restate keeps its start, its markers and the
    /// deadline it already held instead of becoming a new wait; a
    /// different period is a new wait with its own deadline.
    #[test]
    fn an_identical_restate_keeps_the_deadline_it_had() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-repeat-due");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        let request = || Request {
            kind: AskKind::Decision,
            question: "which shape".to_owned(),
            options: vec!["a".to_owned()],
            class: None,
            answer: None,
        };
        let held_due = Deadline {
            at: std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(5_000),
            default: DefaultIfIgnored::Escalate,
            ran_at: None,
            period_secs: Some(1_800),
        };
        ws.push_task(Task {
            owner: Some(seat.clone()),
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some("pick the shape".to_owned()),
                on: Vec::new(),
                verification: false,
                parked: true,
                replan: false,
                question: None,
                due: Some(held_due),
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
                since: Some(std::time::SystemTime::UNIX_EPOCH),
                raised_at: None,
            }),
            request: Some(request()),
            ..sample_task("t-1", "proj")
        });

        // The same words mint a fresh `at` with the same period and
        // default: that is the same deadline, and the wait keeps the one it
        // already held rather than re-timing it.
        let stated = Deadline {
            at: std::time::SystemTime::now() + std::time::Duration::from_secs(1_800),
            default: DefaultIfIgnored::Escalate,
            ran_at: None,
            period_secs: Some(1_800),
        };
        let restated = ws
            .wait_request_task_at_version(
                "proj",
                &TaskId::from("t-1"),
                &seat,
                Some("pick the shape".to_owned()),
                request(),
                Some(stated),
                None,
            )
            .expect("the owner may restate its wait");
        let wait = restated.waiting_on.as_ref().expect("a wait holds");
        assert!(wait.parked, "the park survives a same-words deadline restate");
        assert_eq!(
            wait.since,
            Some(std::time::SystemTime::UNIX_EPOCH),
            "and the wait keeps its start",
        );
        assert_eq!(
            wait.due,
            Some(held_due),
            "and the deadline it already held, not the freshly minted instant",
        );

        // A different period is a different ask: it starts its own wait and
        // takes the stated deadline.
        let changed = Deadline {
            at: std::time::SystemTime::now() + std::time::Duration::from_secs(3_600),
            default: DefaultIfIgnored::Escalate,
            ran_at: None,
            period_secs: Some(3_600),
        };
        let reworked = ws
            .wait_request_task_at_version(
                "proj",
                &TaskId::from("t-1"),
                &seat,
                Some("pick the shape".to_owned()),
                request(),
                Some(changed),
                None,
            )
            .expect("the owner may re-time its wait");
        let wait = reworked.waiting_on.as_ref().expect("a wait holds");
        assert!(!wait.parked, "a differently timed ask is a new wait");
        assert_eq!(wait.due, Some(changed), "and the stated deadline is its own");

        // The default is half the deadline's identity: the same period with
        // a different default is a new wait too.
        let reddefaulted = Deadline {
            at: std::time::SystemTime::now() + std::time::Duration::from_secs(3_600),
            default: DefaultIfIgnored::Expire,
            ran_at: None,
            period_secs: Some(3_600),
        };
        let changed = ws
            .wait_request_task_at_version(
                "proj",
                &TaskId::from("t-1"),
                &seat,
                Some("pick the shape".to_owned()),
                request(),
                Some(reddefaulted),
                None,
            )
            .expect("the owner may change the default");
        let wait = changed.waiting_on.as_ref().expect("a wait holds");
        assert!(!wait.parked, "a new default is a new wait");
        assert_eq!(wait.due, Some(reddefaulted), "and the stated deadline is its own");

        // A record stored before periods were carried: the default is the
        // strongest identity left, so a stated due naming the same default
        // restates the same wait and keeps the deadline it holds.
        let legacy = Deadline {
            at: std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(5_000),
            default: DefaultIfIgnored::Escalate,
            ran_at: None,
            period_secs: None,
        };
        ws.push_task(Task {
            owner: Some(seat.clone()),
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some("pick the shape".to_owned()),
                on: Vec::new(),
                verification: false,
                parked: false,
                replan: false,
                question: None,
                due: Some(legacy),
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
                since: Some(std::time::SystemTime::UNIX_EPOCH),
                raised_at: None,
            }),
            request: Some(request()),
            ..sample_task("t-legacy", "proj")
        });
        let stated = Deadline {
            at: std::time::SystemTime::now() + std::time::Duration::from_secs(1_800),
            default: DefaultIfIgnored::Escalate,
            ran_at: None,
            period_secs: Some(1_800),
        };
        let restated = ws
            .wait_request_task_at_version(
                "proj",
                &TaskId::from("t-legacy"),
                &seat,
                Some("pick the shape".to_owned()),
                request(),
                Some(stated),
                None,
            )
            .expect("the owner may restate its wait");
        let wait = restated.waiting_on.as_ref().expect("a wait holds");
        assert_eq!(
            wait.since,
            Some(std::time::SystemTime::UNIX_EPOCH),
            "the legacy wait keeps its start",
        );
        assert_eq!(wait.due, Some(legacy), "and the deadline it held, judged by its default");
    }

    /// A parked wait keeps a deadline the update door gave it before the
    /// park: a restate does not erase it, and an unpark that states none
    /// leaves the held deadline in place.
    #[test]
    fn a_parked_wait_keeps_a_held_deadline_through_restate_and_unpark() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-parked-due");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        let request = || Request {
            kind: AskKind::Decision,
            question: "which shape".to_owned(),
            options: vec!["a".to_owned()],
            class: None,
            answer: None,
        };
        let held_due = Deadline {
            at: std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(5_000),
            default: DefaultIfIgnored::Escalate,
            ran_at: None,
            period_secs: Some(1_800),
        };
        ws.push_task(Task {
            owner: Some(seat.clone()),
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some("pick the shape".to_owned()),
                on: Vec::new(),
                verification: false,
                parked: true,
                replan: false,
                question: None,
                due: Some(held_due),
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
                since: Some(std::time::SystemTime::UNIX_EPOCH),
                raised_at: None,
            }),
            request: Some(request()),
            ..sample_task("t-1", "proj")
        });

        let restated = ws
            .wait_request_task_at_version(
                "proj",
                &TaskId::from("t-1"),
                &seat,
                Some("pick the shape".to_owned()),
                request(),
                None,
                None,
            )
            .expect("the owner may restate its wait");
        let wait = restated.waiting_on.as_ref().expect("a wait holds");
        assert!(wait.parked, "the park survives");
        assert_eq!(wait.due, Some(held_due), "and the deadline it held is kept, not erased");

        let unparked = ws
            .update_task("proj", &TaskId::from("t-1"), By::System, |task| {
                if let Some(wait) = task.waiting_on.as_mut() {
                    wait.parked = false;
                }
            })
            .expect("no refusal")
            .expect("the row is there");
        let wait = unparked.waiting_on.as_ref().expect("a wait holds");
        assert!(!wait.parked, "the unpark lands");
        assert_eq!(wait.due, Some(held_due), "and the ask is still timed by the deadline it held");
    }

    /// The refusal names every wait shape a row can hold (#2414), so the
    /// caller learns what it is sitting on and not merely that it waits.
    #[test]
    fn the_wait_refusal_words_name_each_wait() {
        let wait = |kind: Option<WaitingKind>, on: Vec<TaskId>| Waiting {
            kind,
            detail: None,
            on,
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
        };
        assert_eq!(wait_words(None), "a wait", "no stored wait");
        assert_eq!(wait_words(Some(&wait(None, Vec::new()))), "a wait", "a legacy unstated wait");
        assert_eq!(
            wait_words(Some(&wait(Some(WaitingKind::User), Vec::new()))),
            "a question for the user",
            "the wait on the person a row can be parked on",
        );
        assert_eq!(
            wait_words(Some(&wait(Some(WaitingKind::Orchestrator), Vec::new()))),
            "a question for the orchestrator",
            "the wait on the orchestrator's answer names no row",
        );
        assert_eq!(wait_words(Some(&wait(Some(WaitingKind::Resource), Vec::new()))), "a resource");
        assert_eq!(
            wait_words(Some(&wait(Some(WaitingKind::Dependency), vec![TaskId::from("blocker")],))),
            "a dependency on blocker",
            "a dependency names its blocker",
        );
        assert_eq!(
            wait_words(Some(&wait(
                Some(WaitingKind::Dependency),
                vec![TaskId::from("a"), TaskId::from("b")],
            ))),
            "a dependency on a, b",
            "a multi-blocker dependency names every blocker",
        );
        assert_eq!(
            wait_words(Some(&wait(Some(WaitingKind::Dependency), Vec::new()))),
            "a dependency",
            "a legacy empty blocker set reads as a bare dependency",
        );
    }

    /// **A missing or blank question reads as missing, never as an empty
    /// quote.** Only a row written outside the tool door can hold one, but
    /// the drive and the chase both render it through this one helper, so
    /// the two passes cannot word the absence differently.
    #[test]
    fn a_missing_orchestrator_question_reads_as_the_absence() {
        let with_question = |question: Option<&str>| Waiting {
            kind: Some(WaitingKind::Orchestrator),
            detail: None,
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            question: question.map(str::to_owned),
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
            since: None,
            raised_at: None,
        };
        assert_eq!(orchestrator_question(&with_question(None)), "no question stated");
        assert_eq!(orchestrator_question(&with_question(Some(""))), "no question stated");
        assert_eq!(orchestrator_question(&with_question(Some("   "))), "no question stated");
        assert_eq!(orchestrator_question(&with_question(Some("  ship it?  "))), "ship it?");
    }

    /// **A questionless orchestrator wait is the hand-over shape.** It lands
    /// with no question, and a blank one lands the same way; a stated
    /// question is trimmed and bounded, and a question on any other kind is
    /// refused.
    #[test]
    fn a_hand_over_wait_carries_no_question() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-orchestrator-wait");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        let id = TaskId::from("t-1");

        let hand_over = ws
            .wait_orchestrator_task("proj", &id, &seat, None, None)
            .expect("a questionless orchestrator wait is the hand-over shape");
        let wait = hand_over.waiting_on.as_ref().expect("the wait it holds");
        assert_eq!(wait.kind, Some(WaitingKind::Orchestrator), "the kind is the orchestrator's");
        assert_eq!(wait.question, None, "the hand-over wait carries no question");

        let blank = ws
            .wait_orchestrator_task("proj", &id, &seat, Some("   "), None)
            .expect("blank words are no question, so the hand-over shape");
        assert_eq!(
            blank.waiting_on.as_ref().and_then(|wait| wait.question.as_deref()),
            None,
            "blank words land as the hand-over shape",
        );

        let over = "q".repeat(MAX_QUESTION + 1);
        assert_eq!(
            ws.wait_orchestrator_task("proj", &id, &seat, Some(&over), None),
            Err(MoveError::OrchestratorWaitQuestionTooLong(MAX_QUESTION + 1)),
            "a question longer than one screen is refused with its length",
        );
        let at_bound = "q".repeat(MAX_QUESTION);
        assert!(
            ws.wait_orchestrator_task("proj", &id, &seat, Some(&at_bound), None).is_ok(),
            "exactly the bound is a question a row can carry",
        );

        let waited = ws
            .wait_orchestrator_task("proj", &id, &seat, Some("  ship the additive shape?  "), None)
            .expect("the owner may wait its own row");
        let wait = waited.waiting_on.as_ref().expect("the wait it holds");
        assert_eq!(
            wait.question.as_deref(),
            Some("ship the additive shape?"),
            "the question lands trimmed",
        );
        assert_eq!(wait.on, Vec::<TaskId>::new(), "an orchestrator wait names no row");

        let refused = ws
            .wait_task_at_version(
                "proj",
                &id,
                &seat,
                WaitingKind::Resource,
                None,
                Some("only an orchestrator wait asks this".to_owned()),
                &[],
                None,
            )
            .expect_err("a question on another kind is refused");
        assert_eq!(
            refused,
            MoveError::QuestionNeedsAnOrchestratorWait,
            "the refusal says which kind carries a question",
        );
    }

    /// **A restated orchestrator question is the same wait.** The question is part
    /// of the identity, so the same sentence keeps the wait's start and a
    /// different one is a new wait.
    #[test]
    fn a_restated_orchestrator_question_keeps_the_waits_start() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-orchestrator-restate");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        let id = TaskId::from("t-1");

        let first = ws
            .wait_orchestrator_task("proj", &id, &seat, Some("ship it?"), None)
            .expect("an orchestrator wait");
        let started = first.waiting_on.as_ref().and_then(|wait| wait.since).expect("stamped");
        let again = ws
            .wait_orchestrator_task("proj", &id, &seat, Some("ship it?"), None)
            .expect("restated");
        assert_eq!(
            again.waiting_on.as_ref().and_then(|wait| wait.since),
            Some(started),
            "the same question keeps its start",
        );
        let other = ws
            .wait_orchestrator_task("proj", &id, &seat, Some("wait - rescope first?"), None)
            .expect("a new wait");
        assert_ne!(
            other.waiting_on.as_ref().and_then(|wait| wait.since),
            Some(started),
            "a different question is a new wait",
        );
    }

    /// The withdraw door (#2340): a seat cancels a row parked on the
    /// user's look with the reason it states, which lands appended to
    /// what the row already said - the ask that goes away keeps its
    /// story.
    #[test]
    fn a_withdraw_records_the_reason_on_a_parked_row() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-withdraw-reason");
        let mut row = sample_task("t-1", "proj");
        row.verify = Some(Verify::User);
        row.detail = Some("the ask".to_owned());
        ws.push_task(row);
        ws.update_task("proj", &TaskId::from("t-1"), By::System, |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the row is there");

        let withdrawn = ws
            .update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
                |task| {
                    task.status = TaskStatus::Canceled;
                    task.detail = Some("moot: landed via #2296".to_owned());
                },
            )
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(withdrawn.status, TaskStatus::Canceled, "the cancel lands");
        assert_eq!(withdrawn.waiting_on, None, "and the withdrawn ask leaves the waiting set");
        assert_eq!(
            withdrawn.detail.as_deref(),
            Some("the ask\nmoot: landed via #2296"),
            "the reason lands appended to what the row already said",
        );
    }

    /// A bare status flip on a parked row is refused: the user's pending
    /// ask leaves with its reason recorded, never silently.
    #[test]
    fn a_withdraw_without_a_reason_is_refused() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-withdraw-bare");
        row_awaiting_look(&ws, "t-1");

        let refused = ws
            .update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
                |task| {
                    task.status = TaskStatus::Canceled;
                },
            )
            .expect_err("a cancel stating no reason is refused");
        assert_eq!(refused, MoveError::WithdrawNeedsReason, "the door's own refusal");
        let stored = ws.tasks_for_project("proj");
        assert_eq!(stored[0].status, TaskStatus::Waiting, "and the row keeps waiting");
        assert!(
            stored[0].waiting_on.as_ref().is_some_and(|wait| wait.verification),
            "with the look it was parked on intact",
        );
    }

    /// The door covers a decision wait too: the ask is on the user there
    /// as well. A bare cancel is refused, and a stated reason lands.
    #[test]
    fn a_withdraw_of_a_decision_wait_records_the_reason() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-withdraw-question");
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(thread.clone()), ..sample_task("t-1", "proj") });
        ws.claim_task("proj", &thread, &TaskId::from("t-1")).expect("claim");
        ws.wait_request_task_at_version(
            "proj",
            &TaskId::from("t-1"),
            &thread,
            Some("which shape".to_owned()),
            Request {
                kind: AskKind::Clarification,
                question: "which shape?".to_owned(),
                options: Vec::new(),
                class: None,
                answer: None,
            },
            None,
            None,
        )
        .expect("the owner may wait its own row");

        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        assert_eq!(
            ws.update_task("proj", &TaskId::from("t-1"), By::Seat(orchestrator.clone()), |task| {
                task.status = TaskStatus::Canceled;
            })
            .expect_err("a bare cancel of a question waiting on the user is refused"),
            MoveError::WithdrawNeedsReason,
        );

        let withdrawn = ws
            .update_task("proj", &TaskId::from("t-1"), By::Seat(orchestrator), |task| {
                task.status = TaskStatus::Canceled;
                task.detail = Some("the question dissolved".to_owned());
            })
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(withdrawn.status, TaskStatus::Canceled);
        assert_eq!(withdrawn.waiting_on, None, "the withdrawn question leaves the waiting set");
        assert_eq!(
            withdrawn.detail.as_deref(),
            Some("the question dissolved"),
            "the reason lands on the row",
        );
    }

    /// The requirement is scoped to the user's waits: a seat cancel of an
    /// ordinary wait - and of a row holding no wait at all - lands as it
    /// always did, with no reason required.
    #[test]
    fn a_seat_cancel_of_an_ordinary_row_stays_silent() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-cancel-ordinary");
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(sample_task("blocker", "proj"));
        ws.push_task(Task { owner: Some(thread.clone()), ..sample_task("t-1", "proj") });
        ws.claim_task("proj", &thread, &TaskId::from("t-1")).expect("claim");
        ws.wait_task(
            "proj",
            &TaskId::from("t-1"),
            &thread,
            WaitingKind::Dependency,
            Some("the board read first".to_owned()),
            Some(&TaskId::from("blocker")),
        )
        .expect("the owner may wait its own row");

        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        let cancelled = ws
            .update_task("proj", &TaskId::from("t-1"), By::Seat(orchestrator.clone()), |task| {
                task.status = TaskStatus::Canceled;
            })
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(cancelled.status, TaskStatus::Canceled);
        assert_eq!(cancelled.waiting_on, None, "an ordinary wait drops with the cancel");

        // The live shape of the incident's own cleanup: an un-parked row
        // cancels by seat like any other work.
        let plain = ws
            .update_task("proj", &TaskId::from("blocker"), By::Seat(orchestrator), |task| {
                task.status = TaskStatus::Canceled;
            })
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(plain.status, TaskStatus::Canceled, "no reason is asked of ordinary rows");
    }

    /// The user's own drag is not the orchestrator's door: their cancel of a
    /// parked row needs no reason - the wait is the user's to withdraw.
    #[test]
    fn a_users_own_cancel_of_a_parked_row_needs_no_reason() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-user-cancel-parked");
        row_awaiting_look(&ws, "t-1");

        let moved = ws
            .user_move_task("proj", &TaskId::from("t-1"), TaskStatus::Canceled)
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(moved.status, TaskStatus::Canceled, "the user's own move lands");
        assert_eq!(moved.waiting_on, None, "and the wait goes with it");
    }

    /// A child row completes on its own terms under a verify=user epic
    /// (#2423): `verify: user` is a property a row is MINTED with, and an
    /// epic's gate governs the epic's own completion rather than its
    /// children's.
    #[test]
    fn a_child_of_a_verify_user_epic_completes_without_a_look() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-child-gate");
        let thread = SessionSlot::thread("TestOrg", "proj", "w1");
        ws.push_task(Task { verify: Some(Verify::User), ..sample_task("epic", "proj") });
        ws.push_task(sample_task_with_parent("t-1", Some("epic"), "proj"));

        let completed = ws
            .update_task("proj", &TaskId::from("t-1"), By::Seat(thread), |task| {
                task.status = TaskStatus::Completed;
            })
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(completed.status, TaskStatus::Completed, "the child owes no look");
        assert_eq!(completed.waiting_on, None, "and nothing parks it");
    }

    /// The boundary the rule keeps (#2423): the epic's OWN gate still
    /// governs the epic's completion - the root parks on the look, and the
    /// board's approve is what completes it. A verify=user row cannot be
    /// completed by any caller: the update lands it in the full look park.
    #[test]
    fn an_epic_root_still_parks_on_its_own_gate() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-epic-gate");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.push_task(Task { verify: Some(Verify::User), ..sample_task("epic", "proj") });

        let parked = ws
            .update_task("proj", &TaskId::from("epic"), By::Seat(orchestrator), |task| {
                task.status = TaskStatus::Completed;
            })
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(parked.status, TaskStatus::Waiting, "the root's own gate parks it");
        let wait = parked.waiting_on.clone().expect("the wait is the verify gate");
        assert!(wait.verification, "the wait is the look's: {:?}", parked.waiting_on);
        assert_eq!(
            (wait.kind, wait.detail, wait.on, wait.verification, wait.parked),
            (Some(WaitingKind::User), None, Vec::new(), true, false),
            "the wait is the verify gate, which the board draws as approve / send back",
        );
        assert!(wait.since.is_some(), "the wait is stamped as it begins");

        let approved = ws
            .approve_task("proj", &TaskId::from("epic"))
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(approved.status, TaskStatus::Completed, "the approve completes the epic");
    }

    /// A park an inherited gate left behind stops reading as a user wait
    /// (#2423): the row's own `verify` is unchanged, and a seat's
    /// completion lands instead of being refused by the look.
    #[test]
    fn a_park_minted_by_an_inherited_gate_stops_reading_as_a_user_wait() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-stale-park");
        let thread = SessionSlot::thread("TestOrg", "proj", "w1");
        ws.push_task(Task { verify: Some(Verify::User), ..sample_task("epic", "proj") });
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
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
            }),
            ..sample_task_with_parent("t-1", Some("epic"), "proj")
        });

        let completed = ws
            .update_task("proj", &TaskId::from("t-1"), By::Seat(thread), |task| {
                task.status = TaskStatus::Completed;
            })
            .expect("an inherited park is not the look's to refuse")
            .expect("the row is there");
        assert_eq!(completed.status, TaskStatus::Completed, "the child completes");
        assert_eq!(completed.waiting_on, None, "and the stale wait drops with the move");
    }

    /// The look gate is not an update's to clear. A `verify: none` patch on
    /// a user-bound row is refused by name, so the two-call path (clear,
    /// then complete) has no first step - and the stored row keeps the
    /// gate it was minted with.
    #[test]
    fn an_update_cannot_clear_a_user_verify() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-verify-clear");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.push_task(Task { verify: Some(Verify::User), ..sample_task("t-1", "proj") });
        ws.push_task(sample_task("t-2", "proj"));

        let refused = ws
            .update_task("proj", &TaskId::from("t-1"), By::Seat(orchestrator.clone()), |task| {
                task.verify = Some(Verify::None);
            })
            .expect_err("an update cannot clear the user's look gate");
        assert_eq!(
            refused,
            MoveError::ClearingLookGate,
            "the clear's own refusal, not another move error",
        );

        let stored = ws.tasks_for_project("proj");
        let own = stored.iter().find(|t| t.id == TaskId::from("t-1")).expect("t-1");
        assert_eq!(own.verify, Some(Verify::User), "t-1 keeps its own gate");

        // Setting the gate is still the orchestrator's: a row may be armed.
        ws.update_task("proj", &TaskId::from("t-2"), By::Seat(orchestrator), |task| {
            task.verify = Some(Verify::User);
        })
        .expect("no refusal")
        .expect("the row is there");
    }

    /// Reparenting never touches a gate (#2423): a child of a verify=user
    /// epic carries no gate of its own, so moving it out is not the look's
    /// to refuse - and a row carrying its own gate keeps it wherever it
    /// moves, since the gate is minted on the row rather than inherited.
    #[test]
    fn reparenting_does_not_touch_a_row_s_own_gate() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-verify-reparent");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.push_task(Task { verify: Some(Verify::User), ..sample_task("gated", "proj") });
        ws.push_task(Task { ..sample_task("free", "proj") });
        ws.push_task(Task { parent: Some(TaskId::from("gated")), ..sample_task("t-2", "proj") });
        ws.push_task(Task {
            parent: Some(TaskId::from("gated")),
            verify: Some(Verify::User),
            ..sample_task("t-3", "proj")
        });

        ws.update_task("proj", &TaskId::from("t-2"), By::Seat(orchestrator.clone()), |task| {
            task.parent = Some(TaskId::from("free"));
        })
        .expect("no refusal")
        .expect("a child never inherited the epic's gate");

        let moved = ws
            .update_task("proj", &TaskId::from("t-3"), By::Seat(orchestrator), |task| {
                task.parent = Some(TaskId::from("free"));
            })
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(moved.verify, Some(Verify::User), "its own gate travels with it");
        assert_eq!(moved.parent, Some(TaskId::from("free")), "and the reparent landed");
    }

    /// The third door around the look gate (#2251): the update path refuses
    /// to clear the gate and the board's approve is what completes a row
    /// parked on it, so a delete must not settle the row by removal either.
    /// The guard rides the removal itself, which is what stops the cascade
    /// from stepping around it through the epic above.
    #[test]
    fn a_delete_cannot_take_a_row_waiting_on_the_look() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-delete-look");
        ws.push_task(sample_task("epic", "proj"));
        ws.push_task(Task {
            parent: Some(TaskId::from("epic")),
            verify: Some(Verify::User),
            ..sample_task("t-1", "proj")
        });
        ws.update_task("proj", &TaskId::from("t-1"), By::System, |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the row is there");

        let refused = ws
            .remove_task_tree("proj", &TaskId::from("epic"))
            .expect_err("the look a child is parked on is not a delete's to take");
        assert_eq!(
            refused,
            MoveError::DeletingLook("subject t-1".to_owned()),
            "the refusal names the row whose look is pending",
        );
        assert_eq!(
            subjects(&ws.tasks_for_project("proj")),
            ["subject epic".to_owned(), "subject t-1".to_owned()],
            "and nothing went: the epic above the row is not a way around",
        );
    }

    /// The delete's guard covers the user's other ask too (#2340): a row
    /// waiting on a question is not a removal's to take either - it would
    /// settle the ask by deletion, the same way it would settle a look.
    #[test]
    fn a_delete_cannot_take_a_row_waiting_on_a_question() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-delete-question");
        ws.push_task(sample_task("epic", "proj"));
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(sample_task_with_parent("t-1", Some("epic"), "proj"));
        ws.claim_task("proj", &thread, &TaskId::from("t-1")).expect("claim");
        ws.wait_request_task_at_version(
            "proj",
            &TaskId::from("t-1"),
            &thread,
            Some("which shape".to_owned()),
            Request {
                kind: AskKind::Clarification,
                question: "which shape?".to_owned(),
                options: Vec::new(),
                class: None,
                answer: None,
            },
            None,
            None,
        )
        .expect("the owner may wait its own row");

        let refused = ws
            .remove_task_tree("proj", &TaskId::from("t-1"))
            .expect_err("a question waiting on the user is not a delete's to take");
        assert_eq!(
            refused,
            MoveError::DeletingLook("subject t-1".to_owned()),
            "the refusal names the row whose ask is pending",
        );
        assert_eq!(ws.tasks_for_project("proj").len(), 2, "and nothing went");
    }

    /// The close is the other removal door, and the question park is the
    /// other ask (#2340): a grandchild waiting on a question, under a
    /// branch already cancelled, is not archived by the root's close.
    #[test]
    fn a_root_close_cannot_take_a_grandchild_waiting_on_a_question() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-close-question");
        ws.push_task(sample_task("root", "proj"));
        ws.push_task(sample_task_with_parent("branch", Some("root"), "proj"));
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(sample_task_with_parent("asked", Some("branch"), "proj"));
        ws.claim_task("proj", &thread, &TaskId::from("asked")).expect("claim");
        ws.wait_request_task_at_version(
            "proj",
            &TaskId::from("asked"),
            &thread,
            Some("which shape".to_owned()),
            Request {
                kind: AskKind::Clarification,
                question: "which shape?".to_owned(),
                options: Vec::new(),
                class: None,
                answer: None,
            },
            None,
            None,
        )
        .expect("the owner may wait its own row");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.update_task("proj", &TaskId::from("branch"), By::Seat(orchestrator.clone()), |task| {
            task.status = TaskStatus::Canceled;
        })
        .expect("no refusal")
        .expect("the row is there");

        let refused = ws
            .update_task("proj", &TaskId::from("root"), By::Seat(orchestrator), |task| {
                task.status = TaskStatus::Completed;
            })
            .expect_err("the archive is not a way to settle a pending question");
        assert_eq!(refused, MoveError::ClosingLook("subject asked".to_owned()));
        assert_eq!(ws.tasks_for_project("proj").len(), 3, "and nothing was archived");
    }

    /// The gate protects the look, not the row's life: once the approve has
    /// settled it, the epics and rows around it are the caller's to clear,
    /// the same as any finished work.
    #[test]
    fn a_delete_lands_once_the_look_is_given() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-delete-approved");
        ws.push_task(sample_task("epic", "proj"));
        ws.push_task(Task {
            parent: Some(TaskId::from("epic")),
            verify: Some(Verify::User),
            ..sample_task("t-1", "proj")
        });
        ws.update_task("proj", &TaskId::from("t-1"), By::System, |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the row is there");
        ws.approve_task("proj", &TaskId::from("t-1")).expect("no refusal").expect("the row");

        let removed = ws
            .remove_task_tree("proj", &TaskId::from("epic"))
            .expect("the look landed; the tree is the caller's to clear");
        assert_eq!(subjects(&removed).len(), 2, "the epic and its approved child");
    }

    /// A row merely BOUND by the user's verify - never parked on the look,
    /// because nothing ever tried to complete it - is still work the caller
    /// may abandon: the gate fires on the transition into completed, so an
    /// unstarted row's delete skips no look.
    #[test]
    fn a_delete_lands_on_a_user_bound_row_that_never_reached_the_look() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-delete-pending");
        ws.push_task(Task { verify: Some(Verify::User), ..sample_task("t-1", "proj") });

        let removed = ws
            .remove_task_tree("proj", &TaskId::from("t-1"))
            .expect("no look is pending on an unstarted row");
        assert_eq!(removed.len(), 1, "the row went");
    }

    /// A dependency wait is on the task or tasks it names, not on the user: a row's
    /// `verify: user` gates that row's own completion, so neither it nor
    /// its epic's gate makes the waiting child a user ask the delete must
    /// refuse (#2415, #2423).
    #[test]
    fn a_dependency_wait_under_a_verify_user_epic_is_deletable() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-under-epic");
        ws.push_task(Task { verify: Some(Verify::User), ..sample_task("epic", "proj") });
        ws.push_task(sample_task_with_parent("blocker", Some("epic"), "proj"));
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::Dependency),
                detail: Some("the blocker lands first".to_owned()),
                on: vec![TaskId::from("blocker")],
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
            ..sample_task_with_parent("t-1", Some("epic"), "proj")
        });

        let rows = ws.tasks_for_project("proj");
        let index = rows.iter().position(|task| task.id == TaskId::from("t-1")).expect("the row");
        assert_eq!(
            effective_verify(&rows, index),
            Verify::None,
            "premise: the epic's gate does not bind the waiting child",
        );

        let removed = ws
            .remove_task_tree("proj", &TaskId::from("t-1"))
            .expect("a dependency wait is not an ask on the user");
        assert_eq!(subjects(&removed), ["subject t-1".to_owned()], "the waiting row went alone");
    }

    /// A parked row in ANOTHER project sharing the named id is not this
    /// delete's business: the guard's project test is what keeps a foreign
    /// row from refusing (or being named by) this project's delete.
    #[test]
    fn a_parked_row_in_another_project_does_not_refuse_the_delete() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-delete-foreign");
        // The row's own project is loaded too: the evidence gate checks a
        // completion against the repository the claim names, its project
        // root by default.
        ws.seed_test_project("elsewhere", "/tmp/tp-delete-foreign-e");
        ws.push_task(Task { verify: Some(Verify::User), ..sample_task("t-1", "elsewhere") });
        ws.update_task("elsewhere", &TaskId::from("t-1"), By::System, |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the row is there");
        ws.push_task(sample_task("t-1", "proj"));

        let removed = ws
            .remove_task_tree("proj", &TaskId::from("t-1"))
            .expect("another project's parked row is not this delete's business");
        assert_eq!(removed.len(), 1, "this project's row went");
        assert_eq!(ws.tasks_for_project("elsewhere").len(), 1, "and the parked one stayed");
    }

    /// The close guard's two scoping clauses, one control each: a parked
    /// row in ANOTHER project sharing a doomed row's id must not refuse
    /// this project's close, and a parked row in the SAME project but
    /// outside the closing tree must not either. Without them a close
    /// anywhere refuses on an unrelated row's look, naming a subject the
    /// caller never touched.
    #[test]
    fn a_parked_row_outside_the_closing_tree_does_not_refuse_the_close() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-close-scope");
        ws.seed_test_project("elsewhere", "/tmp/tp-close-scope-e");
        // The tree being closed: a root and its child, both unparked.
        ws.push_task(sample_task("root", "proj"));
        ws.push_task(sample_task_with_parent("child", Some("root"), "proj"));
        // A parked row sharing a doomed id, in another project: a child, so
        // completing it parks on the look instead of closing a tree of its own.
        ws.push_task(Task {
            parent: Some(TaskId::from("epic-e")),
            verify: Some(Verify::User),
            ..sample_task("child", "elsewhere")
        });
        ws.update_task("elsewhere", &TaskId::from("child"), By::System, |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the row is there");
        // And a parked row in this project, outside the tree.
        ws.push_task(Task {
            parent: Some(TaskId::from("epic-p")),
            verify: Some(Verify::User),
            ..sample_task("outside", "proj")
        });
        ws.update_task("proj", &TaskId::from("outside"), By::System, |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the row is there");
        // The root's own child is abandoned, so only the parked rows could
        // stand in the close's way.
        ws.update_task("proj", &TaskId::from("child"), By::System, |task| {
            task.status = TaskStatus::Canceled;
        })
        .expect("no refusal")
        .expect("the row is there");

        let closed = ws
            .update_task(
                "proj",
                &TaskId::from("root"),
                By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
                |task| {
                    task.status = TaskStatus::Completed;
                },
            )
            .expect("neither parked row is the closing tree's to refuse")
            .expect("the row is there");
        assert_eq!(closed.status, TaskStatus::Completed, "the root closed");
        assert_eq!(
            subjects(&ws.tasks_for_project("proj")),
            ["subject outside".to_owned()],
            "the tree went and the parked row outside it stayed",
        );
        assert_eq!(ws.tasks_for_project("elsewhere").len(), 1, "and the foreign one stayed");
    }

    /// The close is the other verb that removes rows (#2251's class, found
    /// reviewing the delete's guard): completing a ROOT row archives its
    /// whole tree, and the open-children check sees direct children only -
    /// so a grandchild parked on the look, under a branch already cancelled,
    /// used to be archived with its look pending.
    #[test]
    fn a_root_close_cannot_take_a_grandchild_waiting_on_the_look() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-close-look");
        ws.push_task(sample_task("root", "proj"));
        ws.push_task(sample_task_with_parent("branch", Some("root"), "proj"));
        ws.push_task(Task {
            parent: Some(TaskId::from("branch")),
            verify: Some(Verify::User),
            ..sample_task("gated", "proj")
        });
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        // The grandchild reaches the look and is parked on it.
        ws.update_task("proj", &TaskId::from("gated"), By::System, |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the row is there");
        // The branch is abandoned: terminal, so the open-children check passes.
        ws.update_task("proj", &TaskId::from("branch"), By::Seat(orchestrator.clone()), |task| {
            task.status = TaskStatus::Canceled;
        })
        .expect("no refusal")
        .expect("the row is there");

        let refused = ws
            .update_task("proj", &TaskId::from("root"), By::Seat(orchestrator), |task| {
                task.status = TaskStatus::Completed;
            })
            .expect_err("the archive is not a way to settle the parked look");
        assert_eq!(refused, MoveError::ClosingLook("subject gated".to_owned()));
        assert_eq!(ws.tasks_for_project("proj").len(), 3, "and nothing was archived");
    }

    #[test]
    fn completing_a_root_archives_the_tree_and_a_child_completion_does_not() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-archive");
        install_db(&ws, dir.path());
        ws.push_task(sample_task_with_parent("epic", None, "proj"));
        ws.push_task(Task {
            status: TaskStatus::Completed,
            ..sample_task_with_parent("child", Some("epic"), "proj")
        });
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");

        // A child completing on its own archives nothing.
        ws.update_task("proj", &TaskId::from("child"), By::Seat(orchestrator.clone()), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal");
        assert_eq!(ws.tasks_for_project("proj").len(), 2, "a completed child stays live");

        // Completing the root closes it: the tree leaves the live set and
        // lands in the archive with its stamp.
        ws.update_task("proj", &TaskId::from("epic"), By::Seat(orchestrator), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal");
        assert!(ws.tasks_for_project("proj").is_empty(), "the closed tree is off the live board");
        let archived = archived_of(&ws, "proj");
        assert_eq!(archived.len(), 2, "the epic and its child went to the archive: {archived:?}");
        assert!(archived.iter().all(|t| t.archived_at.is_some()), "each row carries its stamp");
    }

    /// A terminal tree stands quiet past the retention window and then
    /// leaves the live board on its own, stamped into the archive - the
    /// rows were history the moment they ended, and the window is only how
    /// long they stay readable before the archive takes them.
    #[test]
    fn a_terminal_tree_past_the_window_archives_itself() {
        let dir = tempdir().expect("tempdir");
        let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-retain");
        install_db(&ws, dir.path());
        let mut root = sample_task("epic", "proj");
        root.status = TaskStatus::Completed;
        ws.push_task(root);
        let mut child = sample_task_with_parent("child", Some("epic"), "proj");
        child.status = TaskStatus::Completed;
        ws.push_task(child);

        let now = std::time::SystemTime::UNIX_EPOCH
            + std::time::Duration::from_secs(crate::tasks::RETENTION_SECS + 1);
        let archived = ws.retain_terminal_rows(now);
        assert_eq!(archived.len(), 2, "the whole tree leaves together: {archived:?}");
        assert!(ws.tasks_for_project("proj").is_empty(), "nothing terminal is left on the board");
        let kept = archived_of(&ws, "proj");
        assert_eq!(kept.len(), 2, "both rows are in the archive: {kept:?}");
        assert!(kept.iter().all(|t| t.archived_at == Some(now)), "each row carries the stamp");
        assert!(kept.iter().all(|t| t.version == 1), "archiving is a write");
        let (_, announced) = last_tasks_changed(&mut rx);
        assert!(announced.is_empty(), "the board is told the row left: {announced:?}");
    }

    /// A row inside its window stays: the retention is a delay, not an
    /// instant sweep.
    #[test]
    fn a_terminal_row_inside_its_window_stays() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-retain-window");
        install_db(&ws, dir.path());
        let mut done = sample_task("done", "proj");
        done.status = TaskStatus::Completed;
        done.updated_at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(100);
        ws.push_task(done);

        let now = std::time::SystemTime::UNIX_EPOCH
            + std::time::Duration::from_secs(100 + crate::tasks::RETENTION_SECS - 1);
        assert!(ws.retain_terminal_rows(now).is_empty(), "the window has not passed");
        assert_eq!(ws.tasks_for_project("proj").len(), 1, "the row is still live");
        assert!(archived_of(&ws, "proj").is_empty(), "and not archived");
    }

    /// A terminal root with an open child is still a tree in play: the
    /// archive never takes a parent out from under work that has not
    /// ended.
    #[test]
    fn a_terminal_root_with_an_open_child_stays() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-retain-open");
        install_db(&ws, dir.path());
        let mut root = sample_task("epic", "proj");
        root.status = TaskStatus::Canceled;
        ws.push_task(root);
        ws.push_task(sample_task_with_parent("child", Some("epic"), "proj"));

        let now = std::time::SystemTime::UNIX_EPOCH
            + std::time::Duration::from_secs(crate::tasks::RETENTION_SECS + 1);
        assert!(
            ws.retain_terminal_rows(now).is_empty(),
            "an open child holds the tree where it is",
        );
        assert_eq!(ws.tasks_for_project("proj").len(), 2, "nothing moved");
    }

    /// A completed child of a live epic stays: the epic's rollup reads it
    /// until the epic itself closes.
    #[test]
    fn a_completed_child_of_a_live_epic_stays_live() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-retain-child");
        install_db(&ws, dir.path());
        ws.push_task(sample_task("epic", "proj"));
        let mut child = sample_task_with_parent("child", Some("epic"), "proj");
        child.status = TaskStatus::Completed;
        ws.push_task(child);

        let now = std::time::SystemTime::UNIX_EPOCH
            + std::time::Duration::from_secs(crate::tasks::RETENTION_SECS + 1);
        assert!(ws.retain_terminal_rows(now).is_empty(), "the epic still holds its child");
        assert_eq!(ws.tasks_for_project("proj").len(), 2, "nothing moved");
    }

    /// A restored tree comes back to the live board whole, with its stamp
    /// cleared and the write recorded - the archive is a shelf, not a
    /// grave.
    #[test]
    fn a_restored_tree_returns_to_the_live_board() {
        let dir = tempdir().expect("tempdir");
        let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-restore");
        install_db(&ws, dir.path());
        ws.push_task(sample_task_with_parent("epic", None, "proj"));
        ws.push_task(Task {
            status: TaskStatus::Completed,
            ..sample_task_with_parent("child", Some("epic"), "proj")
        });
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.update_task("proj", &TaskId::from("epic"), By::Seat(orchestrator), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal");
        assert!(ws.tasks_for_project("proj").is_empty(), "precondition: the tree is archived");

        let restored = ws
            .restore_task("proj", &TaskId::from("epic"))
            .expect("no refusal")
            .expect("the archive holds the tree");
        assert_eq!(restored.id, TaskId::from("epic"));
        assert_eq!(restored.archived_at, None, "the restored row is live again");
        assert_eq!(ws.tasks_for_project("proj").len(), 2, "the whole tree came back");
        assert!(archived_of(&ws, "proj").is_empty(), "and left the archive");
        // A restored row is still terminal, so it belongs to the closed
        // shelf (re-read when that toggle opens), never to the live set the
        // frame carries: announcing it here re-added finished rows to the
        // drawn lanes after every write.
        let (_, announced) = last_tasks_changed(&mut rx);
        assert!(announced.is_empty(), "no finished row rides the live set: {announced:?}");
    }

    #[test]
    fn restoring_an_id_the_archive_does_not_hold_is_absent() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-restore-absent");
        install_db(&ws, dir.path());

        assert_eq!(
            ws.restore_task("proj", &TaskId::from("nope")),
            Ok(None),
            "an id the archive does not hold is absent, not an error",
        );
    }

    /// **A board move is the person's own drag.** No session and no tool
    /// catalogue stands behind it, so its refusal names the row's owner to
    /// move it with a claim, never a session to restart; the board draws
    /// this line as a service status, and the seat-authored refusal's
    /// catalogue paragraph would be nonsense there.
    #[test]
    fn a_board_move_without_evidence_names_the_owner_not_a_session() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-gate-board");
        ws.push_task(Task {
            owner: Some(SessionSlot::thread("TestOrg", "proj", "w-1")),
            evidence: None,
            ..sample_task("t-1", "proj")
        });

        let refused = ws
            .update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect_err("a board move carries no claim");
        assert_eq!(
            refused,
            MoveError::EvidenceMissingBoard(Some("w-1".to_owned())),
            "the board's refusal names the row's owner",
        );
        let said = refused.to_string();
        assert!(
            said.contains("cannot state one; its owner `w-1` moves it again with a claim"),
            "the line points the owner at the fix, mid-sentence: {said}",
        );
        assert!(
            !said.contains("this session's catalogue") && !said.contains("restart the session"),
            "a board move has no session to restart: {said}",
        );

        ws.push_task(Task { evidence: None, ..sample_task("t-2", "proj") });
        let unowned = ws
            .update_task("proj", &TaskId::from("t-2"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect_err("still no claim");
        assert_eq!(unowned, MoveError::EvidenceMissingBoard(None));
        let unowned_said = unowned.to_string();
        assert!(
            unowned_said.contains(
                "cannot state one; the project orchestrator moves it again, since the row has no owner"
            ),
            "an unowned row names the orchestrator, mid-sentence: {unowned_said}",
        );
    }

    /// Absence is never success: a row with no evidence at all cannot
    /// claim completion, whatever door it is moved through.
    #[test]
    fn a_completion_without_evidence_is_refused() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-gate-missing");
        ws.push_task(Task { evidence: None, ..sample_task("t-1", "proj") });
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");

        assert_eq!(
            ws.update_task("proj", &TaskId::from("t-1"), By::Seat(thread), |task| {
                task.status = TaskStatus::Completed;
            }),
            Err(MoveError::EvidenceMissing),
            "there is nothing to check, so the claim is refused",
        );
        assert_eq!(
            ws.tasks_for_project("proj")[0].status,
            TaskStatus::Pending,
            "the row did not move",
        );
    }

    /// An evidence block naming no artifact is the same absence wearing a
    /// shape: refused, not accepted as a checked claim.
    #[test]
    fn a_completion_whose_evidence_names_nothing_is_refused() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-gate-empty");
        ws.install_evidence_verifier(FixedVerifier::accepting());
        ws.push_task(Task {
            evidence: Some(Evidence {
                commit: None,
                repo: None,
                path: None,
                orchestrator_verified: None,
                excerpt: Some("looks fine to me".to_owned()),
                verified_at: None,
                verified_repo: None,
                problem: None,
            }),
            ..sample_task("t-1", "proj")
        });

        let refused = ws
            .update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect_err("an excerpt is the reader's evidence, never the claim");
        assert_eq!(
            refused,
            MoveError::EvidenceClaimless,
            "the block arrived, so the refusal is the claimless one rather than the missing one",
        );
        let said = refused.to_string();
        assert!(
            said.contains("this row's `evidence` object named no claim")
                && said.contains("\"evidence\": {"),
            "the refusal says the object arrived and named no claim, and shows the shape: {said}",
        );
    }

    /// A claim the repository cannot back refuses, naming the check's own
    /// reason so the caller can fix the artifact.
    #[test]
    fn a_completion_with_unverifiable_evidence_is_refused_naming_the_check() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-gate-refused");
        ws.install_evidence_verifier(FixedVerifier::refusing(
            "commit deadbeef does not exist in /tmp/tp-gate-refused",
        ));
        ws.push_task(sample_task("t-1", "proj"));

        let refused = ws
            .update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect_err("the artifact is not there");
        assert_eq!(
            refused,
            MoveError::EvidenceUnverified(
                "commit deadbeef does not exist in /tmp/tp-gate-refused".to_owned()
            ),
        );
        assert!(
            refused.to_string().contains("deadbeef"),
            "the refusal carries the check's reason: {refused}",
        );
    }

    /// A verified completion carries the stamp of the check that passed,
    /// which is the wire's `verified at`.
    #[test]
    fn a_verified_completion_stamps_the_check() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-gate-stamp");
        ws.install_evidence_verifier(FixedVerifier::accepting());
        ws.push_task(sample_task("t-1", "proj"));

        let done = ws
            .update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(done.status, TaskStatus::Completed);
        let evidence = done.evidence.expect("the claim rides the row");
        assert!(evidence.verified_at.is_some(), "the passing check is stamped");
        assert_eq!(evidence.problem, None);
    }

    /// The look gate follows the same rule: a verify=user row's completion
    /// verifies before it parks, so the row the user is asked to approve
    /// carries a claim forge has already checked.
    #[test]
    fn a_look_park_carries_verified_evidence() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-gate-park");
        ws.install_evidence_verifier(FixedVerifier::accepting());
        let mut row = sample_task("t-1", "proj");
        row.verify = Some(Verify::User);
        ws.push_task(row);

        let parked = ws
            .update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(parked.status, TaskStatus::Waiting, "the look gate parks it");
        assert!(
            parked.evidence.as_ref().is_some_and(|evidence| evidence.verified_at.is_some()),
            "the park carries a verified claim",
        );
    }

    /// The approve door re-runs the check on the move: a repository that no
    /// longer holds the artifact refuses the approve even though the park's
    /// stamp is on the row.
    #[test]
    fn an_approve_reverifies_the_evidence() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-gate-approve");
        ws.install_evidence_verifier(FixedVerifier::accepting());
        let mut row = sample_task("t-1", "proj");
        row.verify = Some(Verify::User);
        ws.push_task(row);
        ws.update_task("proj", &TaskId::from("t-1"), By::User, |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the row is there");

        ws.install_evidence_verifier(FixedVerifier::refusing("the commit was force-pushed away"));
        let refused =
            ws.approve_task("proj", &TaskId::from("t-1")).expect_err("the artifact is gone now");
        assert_eq!(
            refused,
            MoveError::EvidenceUnverified("the commit was force-pushed away".to_owned()),
        );
        assert_eq!(
            ws.tasks_for_project("proj")[0].status,
            TaskStatus::Waiting,
            "the row stays parked for the look",
        );
    }

    /// A project that opted into the GitHub connector waits on its pull
    /// requests too: an unchecked link is the wire's unknown, and unknown
    /// does not complete a row.
    #[test]
    fn a_connector_project_refuses_a_completion_on_an_unchecked_pull_request() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project_with_connector(
            "proj",
            "/tmp/tp-connector",
            crate::config::ConnectorKind::Github,
        );
        ws.install_evidence_verifier(FixedVerifier::accepting());
        let mut row = sample_task("t-1", "proj");
        row.links.push(pr_link("https://example.invalid/pull/7"));
        ws.push_task(row);

        let refused = ws
            .update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect_err("the connector has not seen the pull request");
        assert!(
            matches!(&refused, MoveError::EvidenceUnverified(reason)
                if reason.contains("connector") && reason.contains("pull/7")),
            "the refusal names the connector and the link: {refused}",
        );
    }

    /// A fresh red check is a refusal of its own: a failing pull request
    /// does not complete a row.
    #[test]
    fn a_connector_project_refuses_a_completion_on_failing_ci() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project_with_connector(
            "proj",
            "/tmp/tp-connector-red",
            crate::config::ConnectorKind::Github,
        );
        ws.install_evidence_verifier(FixedVerifier::accepting());
        let mut row = sample_task("t-1", "proj");
        row.links.push(pr_link_checked("https://example.invalid/pull/7", Some("failing")));
        ws.push_task(row);

        let refused = ws
            .update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect_err("red CI cannot complete a row");
        assert!(
            matches!(&refused, MoveError::EvidenceUnverified(reason)
                if reason.contains("failing CI")),
            "the refusal names the verdict: {refused}",
        );
    }

    /// **Absence is never success**: a pull request whose CI rollup is
    /// absent or unknown does not vouch for a completion, even with a fresh
    /// check and a green-looking state.
    #[test]
    fn a_connector_project_refuses_a_completion_with_no_ci_verdict() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project_with_connector(
            "proj",
            "/tmp/tp-connector-none",
            crate::config::ConnectorKind::Github,
        );
        ws.install_evidence_verifier(FixedVerifier::accepting());
        let mut row = sample_task("t-1", "proj");
        row.links.push(pr_link_checked("https://example.invalid/pull/7", None));
        ws.push_task(row);

        let refused = ws
            .update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect_err("an absent CI verdict cannot complete a row");
        assert!(
            matches!(&refused, MoveError::EvidenceUnverified(reason)
                if reason.contains("no CI verdict")),
            "the refusal names the absence: {refused}",
        );
    }

    /// A connector read that found the same answer again is not news: the
    /// check's `at` moves so it stays fresh, while `changed_at` and the
    /// row's version do not - so a steady connector neither refuses a live
    /// agent's versioned write nor re-fires the new-input chase.
    #[test]
    fn an_unchanged_connector_read_keeps_changed_at_and_the_version() {
        let epoch =
            |secs: u64| std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        let prior = LinkCheck {
            at: epoch(1_000),
            changed_at: Some(epoch(900)),
            state: Some("open".to_owned()),
            head: Some("abc123".to_owned()),
            ci: Some("passing".to_owned()),
            problem: None,
        };
        let same = crate::env::git_diff::PullRequestState {
            state: Some("open".to_owned()),
            head: Some("abc123".to_owned()),
            ci: Some("passing".to_owned()),
            problem: None,
        };
        let (check, differs) = merge_check(Some(&prior), &same, epoch(2_000));
        assert!(!differs, "the same answer is not news");
        assert_eq!(check.at, epoch(2_000), "the freshness stamp moves");
        assert_eq!(check.changed_at, Some(epoch(900)), "and the change stamp does not");

        let moved = crate::env::git_diff::PullRequestState {
            state: same.state.clone(),
            head: Some("def456".to_owned()),
            ci: same.ci.clone(),
            problem: None,
        };
        let (check, differs) = merge_check(Some(&prior), &moved, epoch(2_000));
        assert!(differs, "a new head is news");
        assert_eq!(check.changed_at, Some(epoch(2_000)), "and stamps the change");

        let (first, differs) = merge_check(None, &same, epoch(2_000));
        assert!(differs, "a first read is always news");
        assert_eq!(first.changed_at, Some(epoch(2_000)));
    }

    /// A fresh green check lets the completion through, and the same row
    /// with no connector is not asked about its link at all.
    #[test]
    fn a_connector_project_completes_on_a_fresh_green_check() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project_with_connector(
            "proj",
            "/tmp/tp-connector-green",
            crate::config::ConnectorKind::Github,
        );
        ws.install_evidence_verifier(FixedVerifier::accepting());
        let mut row = sample_task("t-1", "proj");
        row.links.push(pr_link_checked("https://example.invalid/pull/7", Some("passing")));
        ws.push_task(row);

        let done = ws
            .update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect("no refusal")
            .expect("the row is there");
        assert_eq!(done.status, TaskStatus::Completed);

        // The control: the same unchecked link in a project with no
        // connector completes, because nothing there asks for a PR.
        let (plain, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        plain.seed_test_project("proj", "/tmp/tp-connector-none");
        plain.install_evidence_verifier(FixedVerifier::accepting());
        let mut row = sample_task("t-1", "proj");
        row.links.push(pr_link("https://example.invalid/pull/7"));
        plain.push_task(row);
        plain
            .update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect("a self-contained project asks for no pull request");
    }

    /// An old check is not fresh: a cached verdict is evidence only while
    /// it is current, so a link checked past the window refuses.
    #[test]
    fn an_expired_connector_check_is_not_evidence() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project_with_connector(
            "proj",
            "/tmp/tp-connector-stale",
            crate::config::ConnectorKind::Github,
        );
        ws.install_evidence_verifier(FixedVerifier::accepting());
        let mut row = sample_task("t-1", "proj");
        let mut link = pr_link_checked("https://example.invalid/pull/7", Some("passing"));
        if let Some(check) = link.last_check.as_mut() {
            check.at = SystemTime::now()
                - std::time::Duration::from_secs(crate::tasks::CONNECTOR_REFRESH_SECS + 1);
        }
        row.links.push(link);
        ws.push_task(row);

        assert!(
            matches!(
                ws.update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                    task.status = TaskStatus::Completed;
                }),
                Err(MoveError::EvidenceUnverified(reason)) if reason.contains("connector")
            ),
            "an expired check is refused",
        );
    }

    /// A real git repository at `path` holding one commit, its head
    /// returned. The sibling-repo case is the field's whole reason, so
    /// the test drives git itself rather than a verifier that answers
    /// what the test says.
    fn repo_with_commit(path: &std::path::Path, words: &str) -> String {
        let run = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(path)
                .args(args)
                .env("GIT_AUTHOR_NAME", "forge")
                .env("GIT_AUTHOR_EMAIL", "forge@example.invalid")
                .env("GIT_COMMITTER_NAME", "forge")
                .env("GIT_COMMITTER_EMAIL", "forge@example.invalid")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .expect("git runs");
            assert!(status.success(), "git {args:?} failed");
        };
        std::fs::create_dir_all(path).expect("mkdir");
        run(&["init", "-q"]);
        std::fs::write(path.join("done.txt"), words).expect("write");
        run(&["add", "."]);
        run(&["-c", "commit.gpgsign=false", "commit", "-q", "-m", words]);
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(path)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("git runs");
        String::from_utf8(out.stdout).expect("utf8").trim().to_owned()
    }

    /// Work whose artifact lives in a sibling repository cannot complete
    /// a row through the mechanical check, and the project's orchestrator is the
    /// one seat that can vouch for it. A real repository backs both
    /// halves: the commit exists, just not in the project's own repo.
    ///
    /// Mutant: accept `orchestrator_verified` from any seat - the thread test
    /// beside this one is what catches it - or keep the mechanical check
    /// running when the orchestrator has vouched, which fails here because the
    /// project repo does not hold the sibling's commit.
    #[test]
    fn a_project_orchestrator_vouches_for_a_sibling_repositories_artifact() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let project_repo = dir.path().join("project");
        let project_head = repo_with_commit(&project_repo, "project work");
        ws.seed_test_project("proj", project_repo.to_str().expect("utf8 path"));
        ws.install_evidence_verifier(std::sync::Arc::new(crate::env::evidence::GitEvidence));
        let sibling_commit = repo_with_commit(&dir.path().join("sibling"), "sibling work");
        // The premise the test rests on: the project's repository really
        // does not hold the sibling's commit. An inherited GIT_DIR or an
        // alternates file would make the mechanical check pass and let
        // the mutant the test guards against walk through.
        assert_ne!(project_head, sibling_commit, "the two repositories' heads differ");
        let spec = format!("{sibling_commit}^{{commit}}");
        let lookup = std::process::Command::new("git")
            .arg("-C")
            .arg(&project_repo)
            .args(["cat-file", "-e", &spec])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("git runs");
        assert!(!lookup.success(), "the project repo must not hold the sibling's commit");

        let quote = "read the sibling repo at this sha: the five port rows pass";
        ws.push_task(Task {
            evidence: Some(Evidence {
                commit: Some(sibling_commit),
                repo: None,
                path: None,
                orchestrator_verified: Some(quote.to_owned()),
                excerpt: None,
                verified_at: None,
                verified_repo: None,
                // A prior refusal rides the block: the orchestrator's word is
                // what clears it.
                problem: Some("commit deadbeef is not in the project repo".to_owned()),
            }),
            ..sample_task("t-1", "proj")
        });

        let done = ws
            .update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
                |task| {
                    task.status = TaskStatus::Completed;
                },
            )
            .expect("the orchestrator's word is the verification")
            .expect("the row is there");
        assert_eq!(done.status, TaskStatus::Completed);
        let evidence = done.evidence.expect("the claim rides the row");
        assert!(
            evidence.verified_at.is_some(),
            "the orchestrator's check is stamped like any other"
        );
        assert_eq!(evidence.problem, None, "the orchestrator's word clears the last refusal");
        assert_eq!(
            evidence.orchestrator_verified.as_deref(),
            Some(quote),
            "the quote stays on the block"
        );
    }

    /// A deliverable that lives in another git repository is checked
    /// there: the claim names the repository in `repo`, the project's own
    /// repo does not hold the commit, and the verified block records
    /// which repository the check read. A path-only claim reads it at
    /// the repository's `HEAD`.
    ///
    /// Mutant: drop `evidence.repo` from the check and always read the
    /// project root - the project repo does not hold the foreign commit,
    /// so this test refuses where it expects a completion.
    #[test]
    fn a_foreign_repository_scopes_the_completion_check() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let project_repo = dir.path().join("project");
        repo_with_commit(&project_repo, "project work");
        ws.seed_test_project("proj", project_repo.to_str().expect("utf8 path"));
        ws.install_evidence_verifier(std::sync::Arc::new(crate::env::evidence::GitEvidence));
        let foreign_repo = dir.path().join("port");
        let foreign_commit = repo_with_commit(&foreign_repo, "port work");
        let foreign_path = foreign_repo.to_str().expect("utf8 path").to_owned();
        // The premise the test rests on: the project's repository really
        // does not hold the foreign commit. An inherited GIT_DIR or an
        // alternates file would let the mutant walk through.
        let spec = format!("{foreign_commit}^{{commit}}");
        let lookup = std::process::Command::new("git")
            .arg("-C")
            .arg(&project_repo)
            .args(["cat-file", "-e", &spec])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("git runs");
        assert!(!lookup.success(), "the project repo must not hold the foreign commit");

        ws.push_task(Task {
            evidence: Some(Evidence {
                commit: Some(foreign_commit),
                repo: Some(foreign_path.clone()),
                path: None,
                orchestrator_verified: None,
                excerpt: None,
                verified_at: None,
                verified_repo: None,
                problem: None,
            }),
            ..sample_task("t-1", "proj")
        });
        ws.push_task(Task {
            evidence: Some(Evidence {
                commit: None,
                repo: Some(foreign_path.clone()),
                path: Some("done.txt".to_owned()),
                orchestrator_verified: None,
                excerpt: None,
                verified_at: None,
                verified_repo: None,
                problem: None,
            }),
            ..sample_task("t-2", "proj")
        });

        let done = ws
            .update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect("the named repository holds the commit")
            .expect("the row is there");
        assert_eq!(done.status, TaskStatus::Completed);
        let evidence = done.evidence.expect("the claim rides the row");
        assert!(evidence.verified_at.is_some(), "the passing check is stamped");
        assert_eq!(
            evidence.verified_repo.as_deref(),
            Some(foreign_path.as_str()),
            "the verified block records the repository the check read",
        );

        let done = ws
            .update_task("proj", &TaskId::from("t-2"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect("the named repository holds the path at HEAD")
            .expect("the row is there");
        assert_eq!(done.status, TaskStatus::Completed, "a path-only claim reads HEAD");
    }

    /// A stated repository that does not hold the artifact refuses: the
    /// check runs rather than trusting the named path, the refusal names
    /// both the artifact and the repository, the row stays put, and no
    /// verification is stamped.
    #[test]
    fn a_stated_repository_that_lacks_the_commit_is_refused_by_name() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let project_repo = dir.path().join("project");
        repo_with_commit(&project_repo, "project work");
        ws.seed_test_project("proj", project_repo.to_str().expect("utf8 path"));
        ws.install_evidence_verifier(std::sync::Arc::new(crate::env::evidence::GitEvidence));
        let foreign_repo = dir.path().join("port");
        repo_with_commit(&foreign_repo, "port work");
        let foreign_path = foreign_repo.to_str().expect("utf8 path").to_owned();
        ws.push_task(Task {
            evidence: Some(Evidence {
                commit: Some("deadbeefdeadbeef".to_owned()),
                repo: Some(foreign_path.clone()),
                path: None,
                orchestrator_verified: None,
                excerpt: None,
                verified_at: None,
                verified_repo: None,
                problem: None,
            }),
            ..sample_task("t-1", "proj")
        });

        let refused = ws
            .update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect_err("the stated repository does not hold the commit");
        assert!(
            matches!(&refused, MoveError::EvidenceUnverified(reason)
                if reason.contains("deadbeefdeadbeef") && reason.contains(&foreign_path)),
            "the refusal names the artifact and the repository: {refused}",
        );
        let stored = ws.tasks_for_project("proj");
        assert_eq!(stored[0].status, TaskStatus::Pending, "the row did not move");
        assert_eq!(
            stored[0].evidence.as_ref().and_then(|evidence| evidence.verified_repo.as_deref()),
            None,
            "a refused check stamps no repository",
        );
    }

    /// A move the project orchestrator's word carries reads no repository, so it
    /// clears the repository path a prior mechanical stamp recorded.
    #[test]
    fn an_orchestrator_move_clears_the_verified_repository() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-vouch-clear");
        ws.push_task(Task {
            evidence: Some(Evidence {
                commit: Some("test-commit".to_owned()),
                repo: None,
                path: None,
                orchestrator_verified: Some("I read the report; it holds".to_owned()),
                excerpt: None,
                verified_at: Some(SystemTime::UNIX_EPOCH),
                verified_repo: Some("/tmp/tp-prior".to_owned()),
                problem: None,
            }),
            ..sample_task("t-1", "proj")
        });

        let done = ws
            .update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
                |task| {
                    task.status = TaskStatus::Completed;
                },
            )
            .expect("the orchestrator's word needs no artifact")
            .expect("the row is there");
        let evidence = done.evidence.expect("the claim rides the row");
        assert!(evidence.verified_at.is_some(), "the orchestrator's move is stamped");
        assert_eq!(
            evidence.verified_repo, None,
            "no repository was read on the move the orchestrator's word carried",
        );
    }

    /// With no `repo` stated, the check still reads the row's own project
    /// repository, and the verified block records that root.
    #[test]
    fn the_project_root_is_the_default_evidence_repository() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let project_repo = dir.path().join("project");
        let project_commit = repo_with_commit(&project_repo, "project work");
        let project_path = project_repo.to_str().expect("utf8 path").to_owned();
        ws.seed_test_project("proj", &project_path);
        ws.install_evidence_verifier(std::sync::Arc::new(crate::env::evidence::GitEvidence));
        ws.push_task(Task {
            evidence: Some(Evidence {
                commit: Some(project_commit),
                repo: None,
                path: None,
                orchestrator_verified: None,
                excerpt: None,
                verified_at: None,
                verified_repo: None,
                problem: None,
            }),
            ..sample_task("t-1", "proj")
        });

        let done = ws
            .update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect("the project's own repository holds the commit")
            .expect("the row is there");
        let evidence = done.evidence.expect("the claim rides the row");
        assert_eq!(
            evidence.verified_repo.as_deref(),
            Some(project_path.as_str()),
            "the default repository is the row's project root",
        );
    }

    /// `repo` is an absolute path: a relative one resolves against the
    /// server's launch directory, which forge never reads state from, so
    /// it is refused by name rather than checked.
    #[test]
    fn a_relative_evidence_repo_is_refused_by_name() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let project_repo = dir.path().join("project");
        repo_with_commit(&project_repo, "project work");
        ws.seed_test_project("proj", project_repo.to_str().expect("utf8 path"));
        ws.install_evidence_verifier(std::sync::Arc::new(crate::env::evidence::GitEvidence));
        ws.push_task(Task {
            evidence: Some(Evidence {
                commit: Some("deadbeef".to_owned()),
                repo: Some("port".to_owned()),
                path: None,
                orchestrator_verified: None,
                excerpt: None,
                verified_at: None,
                verified_repo: None,
                problem: None,
            }),
            ..sample_task("t-1", "proj")
        });

        let refused = ws
            .update_task("proj", &TaskId::from("t-1"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect_err("a relative repository is not an absolute path");
        assert!(
            matches!(&refused, MoveError::EvidenceUnverified(reason)
                if reason.contains("port") && reason.contains("absolute")),
            "the refusal names the repository and the rule: {refused}",
        );
        let stored = ws.tasks_for_project("proj");
        assert_eq!(stored[0].status, TaskStatus::Pending, "the row did not move");
        assert_eq!(
            stored[0].evidence.as_ref().and_then(|evidence| evidence.verified_repo.as_deref()),
            None,
            "a refused check stamps no repository",
        );
    }

    /// Vouching is the orchestrator's own act: a thread stating `orchestrator_verified` is
    /// refused, and so is another project's orchestrator. The refusal names the
    /// rule, and the row does not move. The artifact named here EXISTS in
    /// the project repo, so a guard that ran after the mechanical check
    /// would let the thread's move land - the seat is consulted first.
    #[test]
    fn only_the_projects_orchestrator_may_vouch_for_an_artifact() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let project_repo = dir.path().join("project");
        let project_head = repo_with_commit(&project_repo, "project work");
        ws.seed_test_project("proj", project_repo.to_str().expect("utf8 path"));
        ws.install_evidence_verifier(std::sync::Arc::new(crate::env::evidence::GitEvidence));
        let quote = "read the sibling repo at this sha";
        ws.push_task(Task {
            evidence: Some(Evidence {
                commit: Some(project_head),
                path: None,
                orchestrator_verified: Some(quote.to_owned()),
                ..passing_evidence().expect("a sample claim")
            }),
            ..sample_task("t-1", "proj")
        });

        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        let refused = ws
            .update_task("proj", &TaskId::from("t-1"), By::Seat(thread), |task| {
                task.status = TaskStatus::Completed;
            })
            .expect_err("a thread cannot vouch for its own artifact");
        assert_eq!(refused, MoveError::OrchestratorVerificationOnly);
        assert!(
            refused.to_string().contains("only the orchestrator may complete it"),
            "the refusal says whose completion it is: {refused}",
        );

        let foreign_orchestrator = SessionSlot::orchestrator("TestOrg", "other");
        assert_eq!(
            ws.update_task("proj", &TaskId::from("t-1"), By::Seat(foreign_orchestrator), |task| {
                task.status = TaskStatus::Completed;
            }),
            Err(MoveError::OrchestratorVerificationOnly),
            "an orchestrator of another project is not this project's orchestrator",
        );
        assert_eq!(
            ws.tasks_for_project("proj")[0].status,
            TaskStatus::Pending,
            "the row did not move",
        );
    }

    /// A row whose claim is the orchestrator's word keeps it: a thread's evidence
    /// replacement is refused by the move's own rule, on the row its lock
    /// resolved, so a stated prefix cannot slip past; the orchestrator restates
    /// freely.
    #[test]
    fn only_the_orchestrator_may_restate_a_vouched_claim() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-vouch-restate");
        let quote = "read the sibling repo; it holds";
        ws.push_task(Task {
            evidence: Some(Evidence {
                commit: None,
                repo: None,
                path: None,
                orchestrator_verified: Some(quote.to_owned()),
                excerpt: None,
                verified_at: None,
                verified_repo: None,
                problem: None,
            }),
            ..sample_task("t-1", "proj")
        });
        let restated = |task: &mut Task| {
            task.evidence = Some(Evidence {
                commit: Some("test-commit".to_owned()),
                repo: None,
                path: None,
                orchestrator_verified: None,
                excerpt: None,
                verified_at: None,
                verified_repo: None,
                problem: None,
            });
        };
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");

        assert_eq!(
            ws.update_task("proj", &TaskId::from("t-1"), By::Seat(thread.clone()), restated),
            Err(MoveError::OrchestratorVerificationRestate),
            "a thread cannot draw the orchestrator's word away",
        );
        assert_eq!(
            ws.update_task("proj", &TaskId::from("t-"), By::Seat(thread), restated),
            Err(MoveError::OrchestratorVerificationRestate),
            "a stated prefix resolves to the same row before the rule reads it",
        );
        let stored = ws.tasks_for_project("proj");
        assert_eq!(
            stored[0]
                .evidence
                .as_ref()
                .and_then(|evidence| evidence.orchestrator_verified.as_deref()),
            Some(quote),
            "the claim the row carried is still there",
        );

        ws.update_task(
            "proj",
            &TaskId::from("t-1"),
            By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
            restated,
        )
        .expect("the orchestrator restates freely");
    }

    /// The orchestrator's word is a claim form of its own: no commit and no path,
    /// and the mechanical check - which would find nothing - never runs.
    #[test]
    fn the_orchestrator_verification_alone_completes_a_row() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let project_repo = dir.path().join("project");
        std::fs::create_dir_all(&project_repo).expect("mkdir");
        ws.seed_test_project("proj", project_repo.to_str().expect("utf8 path"));
        ws.install_evidence_verifier(std::sync::Arc::new(crate::env::evidence::GitEvidence));
        ws.push_task(Task {
            evidence: Some(Evidence {
                commit: None,
                repo: None,
                path: None,
                orchestrator_verified: Some("I read the report; it holds".to_owned()),
                excerpt: None,
                verified_at: None,
                verified_repo: None,
                problem: None,
            }),
            ..sample_task("t-1", "proj")
        });

        let done = ws
            .update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
                |task| {
                    task.status = TaskStatus::Completed;
                },
            )
            .expect("the orchestrator's word needs no artifact")
            .expect("the row is there");
        assert_eq!(done.status, TaskStatus::Completed);
        assert!(
            done.evidence.as_ref().is_some_and(|evidence| evidence.verified_at.is_some()),
            "the orchestrator's check is stamped like any other",
        );
    }

    /// A claim that ARRIVED and failed its check is not a catalogue case:
    /// the field reached forge, so the refusal names the repository path
    /// for an artifact that lives elsewhere and never claims the session
    /// dropped the field (#3194: the parameter reaches every catalogue,
    /// and a false stale-schema hint sent a fresh orchestrator chasing a serving
    /// bug that was not there).
    #[test]
    fn the_orchestrators_failed_check_names_the_repo_not_a_stale_catalogue() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let project_repo = dir.path().join("project");
        repo_with_commit(&project_repo, "project work");
        ws.seed_test_project("proj", project_repo.to_str().expect("utf8 path"));
        ws.install_evidence_verifier(std::sync::Arc::new(crate::env::evidence::GitEvidence));
        ws.push_task(sample_task("t-1", "proj"));

        let refused = ws
            .update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
                |task| {
                    task.status = TaskStatus::Completed;
                },
            )
            .expect_err("the project repo does not hold the claim");
        assert!(
            matches!(&refused, MoveError::EvidenceUnverifiedOrchestrator(reason)
                if reason.contains("test-commit")),
            "the orchestrator's refusal carries the check's own reason: {refused}",
        );
        let said = refused.to_string();
        assert!(
            said.contains("the completion's evidence did not verify: commit test-commit"),
            "today's text is unchanged: {said}",
        );
        assert!(
            said.contains(
                "If the artifact lives in another repository, state it in `evidence.repo` as \
                 an absolute path"
            ),
            "the refusal names the one field that fixes a foreign-repo claim: {said}",
        );
        assert!(
            said.contains("write the claim with `tasks__update`")
                && said.contains(
                    "the row in that call; a row that owes the user's look is parked by \
                           that completion"
                )
                && said.contains("approve it with the version the call returned"),
            "the failed-check refusal names the claim route and both doors: {said}",
        );
        assert!(
            !said.contains("resumed or not") && !said.contains("spawn-time tool schema"),
            "a claim that arrived is never a stale-catalogue case: {said}",
        );

        let thread_refused = ws
            .update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::thread("TestOrg", "proj", "w-1")),
                |task| {
                    task.status = TaskStatus::Completed;
                },
            )
            .expect_err("a thread's claim fails the same check");
        assert!(
            matches!(&thread_refused, MoveError::EvidenceUnverified(_)),
            "a thread's refusal keeps today's variant: {thread_refused}",
        );
        let thread_said = thread_refused.to_string();
        assert!(
            !thread_said.contains("orchestrator_verified"),
            "a thread's refusal does not carry the hint: {thread_said}",
        );
        assert!(
            !thread_said.contains("resumed or not")
                && !thread_said.contains("spawn-time tool schema"),
            "a thread's claim that arrived is never a stale-catalogue case: {thread_said}",
        );
    }

    /// A quote-only claim whose field was dropped arrives as NO claim at
    /// all, in three shapes: no block carries the missing refusal, while a
    /// block naming nothing and a block whose quote is blank (the write
    /// seams drop blank words, so a stored one reads the same) carry the
    /// claimless one - the object arrived, so the refusal must not say it
    /// never did. The orchestrator's refusals name `orchestrator_verified` - "state the
    /// commit or the path" cannot work for a sibling-repo artifact - and
    /// all of them show the exact shape to send, since a model that read
    /// the schema and still omitted the object has nothing else to copy
    /// (#3194).
    #[test]
    fn an_orchestrator_whose_quote_was_dropped_is_told_about_the_field() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-vouch-dropped");
        ws.push_task(Task { evidence: None, ..sample_task("t-absent", "proj") });
        ws.push_task(Task {
            evidence: Some(Evidence {
                commit: None,
                repo: None,
                path: None,
                orchestrator_verified: None,
                excerpt: None,
                verified_at: None,
                verified_repo: None,
                problem: None,
            }),
            ..sample_task("t-empty", "proj")
        });
        ws.push_task(Task {
            evidence: Some(Evidence {
                commit: None,
                repo: None,
                path: None,
                orchestrator_verified: Some("   ".to_owned()),
                excerpt: None,
                verified_at: None,
                verified_repo: None,
                problem: None,
            }),
            ..sample_task("t-blank", "proj")
        });

        for (id, claimless) in [("t-absent", false), ("t-empty", true), ("t-blank", true)] {
            let refused = ws
                .update_task(
                    "proj",
                    &TaskId::from(id),
                    By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
                    |task| {
                        task.status = TaskStatus::Completed;
                    },
                )
                .expect_err("there is nothing to check");
            if claimless {
                assert_eq!(refused, MoveError::EvidenceClaimlessOrchestrator, "the shape of {id}");
            } else {
                assert_eq!(refused, MoveError::EvidenceMissingOrchestrator, "the shape of {id}");
            }
            let said = refused.to_string();
            assert!(
                said.contains("`orchestrator_verified`") && said.contains("\"evidence\": {"),
                "the orchestrator hears every claim form and the shape to send on {id}: {said}",
            );
            assert!(
                !said.contains("resumed or not") && !said.contains("spawn-time tool schema"),
                "no refusal claims a fresh session drops the field (#3194) on {id}: {said}",
            );
            if claimless {
                assert!(
                    said.contains("this row's `evidence` object named no claim"),
                    "the orchestrator's claimless refusal says the object arrived and named no claim \
                     on {id}: {said}",
                );
                assert!(
                    said.contains("Write the claim with `tasks__update`")
                        && said.contains(
                            "move the row in that call; a row that owes the user's look is \
                             parked by that completion"
                        )
                        && said.contains("approve it with the version the call returned"),
                    "the claimless refusal names the claim route and both doors on {id}: {said}",
                );
                assert!(
                    !said.contains("resumed across the field's addition"),
                    "a claimless block means the field was offered, so no catalogue case \
                     applies on {id}: {said}",
                );
            } else {
                assert!(
                    said.contains(
                        "this row names no evidence for its completion: the move stated no \
                         `evidence` object"
                    ),
                    "the orchestrator's missing refusal names the absent object on {id}: {said}",
                );
                assert!(
                    said.contains("Write the claim with `tasks__update`"),
                    "the orchestrator's missing refusal names the claim's route on {id}: {said}",
                );
                assert!(
                    said.contains(
                        "then move the row in that call; a row that owes the user's \
                                  look is parked by that completion, and you then approve it \
                                  with the version the call returned"
                    ),
                    "the missing refusal states which door completes the row on {id}: {said}",
                );
                assert!(
                    said.contains("If this session's catalogue does not offer `evidence` at all")
                        && said.contains(
                            "then state it and move the row in that call; a row that owes the \
                             user's look is parked by that completion, and you then approve it \
                             with the version the call returned"
                        ),
                    "the catalogue condition and its follow-through are pinned on {id}: {said}",
                );
                assert!(
                    said.contains(
                        "it was resumed across the field's addition and resends the tool list \
                         its transcript recorded: have the user restart the session"
                    ),
                    "the orchestrator's missing refusal carries the scoped stale-catalogue case on \
                     {id}: {said}",
                );
            }
        }

        let thread_refused = ws
            .update_task(
                "proj",
                &TaskId::from("t-empty"),
                By::Seat(SessionSlot::thread("TestOrg", "proj", "w-1")),
                |task| {
                    task.status = TaskStatus::Completed;
                },
            )
            .expect_err("the same absence, from a thread");
        assert_eq!(
            thread_refused,
            MoveError::EvidenceClaimless,
            "a thread's claimless block gets the claimless refusal",
        );
        let thread_said = thread_refused.to_string();
        assert!(
            thread_said.contains("\"evidence\": {")
                && !thread_said.contains("orchestrator_verified"),
            "a thread hears the shape and not the orchestrator's hint: {thread_said}",
        );
        assert!(
            thread_said.contains("this row's `evidence` object named no claim"),
            "a thread's claimless refusal says the object arrived and named no claim: \
             {thread_said}",
        );
        assert!(
            !thread_said.contains("If this session's catalogue does not offer `evidence` at all"),
            "a claimless block means the field was offered, so no catalogue case applies: \
             {thread_said}",
        );
    }

    /// A thread whose move carries no `evidence` at all hears the same
    /// scoped catalogue case the orchestrator does, worded for a thread: the field
    /// it never sent is the one a resumed session's recorded tool list
    /// lacks, and the doors out are the orchestrator completing the row or a
    /// restart. Deleting the paragraph must fail here, not leave the suite
    /// green.
    #[test]
    fn a_threads_missing_evidence_refusal_names_the_catalogue_case() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-thread-missing");
        ws.install_evidence_verifier(std::sync::Arc::new(crate::env::evidence::GitEvidence));
        ws.push_task(Task { evidence: None, ..sample_task("t-1", "proj") });

        let refused = ws
            .update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::thread("TestOrg", "proj", "w-1")),
                |task| {
                    task.status = TaskStatus::Completed;
                },
            )
            .expect_err("there is nothing to check");
        assert_eq!(refused, MoveError::EvidenceMissing);
        let said = refused.to_string();
        assert!(
            said.contains(
                "If this session's catalogue does not offer `evidence` at all, it was resumed \
                 across the field's addition and resends the tool list its transcript recorded: \
                 the orchestrator can complete the row with the claim, or the user can restart the \
                 session to bring the current schema"
            ),
            "a thread's missing refusal names the scoped catalogue case: {said}",
        );
    }

    /// The orchestrator's word stands for the artifact, never for the connector: a
    /// project that opted into one still waits on its pull requests, so an
    /// orchestrator-vouched completion with an unchecked link is refused.
    #[test]
    fn an_orchestrator_vouched_completion_still_waits_on_the_connector() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project_with_connector(
            "proj",
            "/tmp/tp-vouch-connector",
            crate::config::ConnectorKind::Github,
        );
        ws.install_evidence_verifier(std::sync::Arc::new(crate::env::evidence::GitEvidence));
        let mut row = sample_task("t-1", "proj");
        row.links.push(pr_link("https://example.invalid/pull/7"));
        row.evidence = Some(Evidence {
            commit: None,
            repo: None,
            path: None,
            orchestrator_verified: Some("read the sibling repo; the port rows pass".to_owned()),
            excerpt: None,
            verified_at: None,
            verified_repo: None,
            problem: None,
        });
        ws.push_task(row);

        let refused = ws
            .update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
                |task| {
                    task.status = TaskStatus::Completed;
                },
            )
            .expect_err("the connector has not seen the pull request");
        assert!(
            matches!(&refused, MoveError::EvidenceUnverified(reason)
                if reason.contains("connector") && reason.contains("pull/7")),
            "the connector's half runs behind the orchestrator's word: {refused}",
        );
        assert_eq!(
            ws.tasks_for_project("proj")[0].status,
            TaskStatus::Pending,
            "the row did not move",
        );
    }

    /// An ordinary edit of a row already completed is not a completion
    /// claim: a thread fixing the detail of a vouched row lands, and the
    /// claim the row carries is untouched.
    #[test]
    fn an_ordinary_edit_of_a_completed_vouched_row_lands() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-vouch-edit");
        let quote = "read the sibling repo; it holds";
        ws.push_task(Task {
            status: TaskStatus::Completed,
            evidence: Some(Evidence {
                commit: None,
                repo: None,
                path: None,
                orchestrator_verified: Some(quote.to_owned()),
                excerpt: None,
                verified_at: Some(SystemTime::now()),
                verified_repo: None,
                problem: None,
            }),
            ..sample_task("t-1", "proj")
        });

        let edited = ws
            .update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::thread("TestOrg", "proj", "w-1")),
                |task| {
                    task.detail = Some("the port rows, annotated".to_owned());
                },
            )
            .expect("an ordinary edit is not a completion claim")
            .expect("the row is there");
        assert_eq!(edited.status, TaskStatus::Completed);
        assert_eq!(edited.detail.as_deref(), Some("the port rows, annotated"));
        assert_eq!(
            edited.evidence.as_ref().and_then(|evidence| evidence.orchestrator_verified.as_deref()),
            Some(quote),
            "the claim the row carried is untouched",
        );
    }

    /// The same for an artifact row: a detail edit is not re-checked, so
    /// a verifier that would refuse proves the gate did not run.
    #[test]
    fn an_ordinary_edit_of_a_completed_row_does_not_recheck_the_artifact() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-edit-artifact");
        ws.install_evidence_verifier(FixedVerifier::refusing("the artifact moved"));
        ws.push_task(Task { status: TaskStatus::Completed, ..sample_task("t-1", "proj") });

        let edited = ws
            .update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::thread("TestOrg", "proj", "w-1")),
                |task| {
                    task.detail = Some("annotated".to_owned());
                },
            )
            .expect("a detail edit skips the evidence gate")
            .expect("the row is there");
        assert_eq!(edited.detail.as_deref(), Some("annotated"));
    }

    /// The orchestrator's verification lets a gated row park for the look; it
    /// never stands in for the look. The user's own approve completes it,
    /// and the quote stays on the block.
    #[test]
    fn an_orchestrator_vouched_look_still_waits_for_the_users_approve() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-vouch-look");
        let quote = "I read the sibling repo; the report holds";
        let mut row = sample_task("t-1", "proj");
        row.verify = Some(Verify::User);
        row.evidence = Some(Evidence {
            commit: None,
            repo: None,
            path: None,
            orchestrator_verified: Some(quote.to_owned()),
            excerpt: None,
            verified_at: None,
            verified_repo: None,
            problem: None,
        });
        ws.push_task(row);

        let parked = ws
            .update_task(
                "proj",
                &TaskId::from("t-1"),
                By::Seat(SessionSlot::orchestrator("TestOrg", "proj")),
                |task| {
                    task.status = TaskStatus::Completed;
                },
            )
            .expect("the orchestrator's word is the verification")
            .expect("the row is there");
        assert_eq!(parked.status, TaskStatus::Waiting, "the look is not bypassed");
        assert!(
            parked.waiting_on.as_ref().is_some_and(|wait| wait.verification),
            "it waits on the user's look",
        );

        let approved = ws
            .approve_task("proj", &TaskId::from("t-1"))
            .expect("the user's approve is its own verification")
            .expect("the row is there");
        assert_eq!(approved.status, TaskStatus::Completed, "the approve completes it");
        let evidence = approved.evidence.expect("the claim rides the row");
        assert_eq!(evidence.orchestrator_verified.as_deref(), Some(quote), "the quote stays");
        assert!(evidence.verified_at.is_some(), "the approve re-stamps the check");
    }

    /// The default is off: a project with no connector refreshes nothing,
    /// so no child runs and no link moves.
    #[tokio::test]
    async fn a_project_without_a_connector_refreshes_nothing() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-no-connector");
        let mut row = sample_task("t-1", "proj");
        row.links.push(pr_link("https://example.invalid/pull/7"));
        ws.push_task(row);

        ws.refresh_connectors(SystemTime::now()).await;
        let stored = &ws.tasks_for_project("proj")[0];
        assert_eq!(stored.links[0].last_check, None, "nothing checked the link");
        assert_eq!(stored.version, 0, "and nothing was written");
    }

    #[test]
    fn completing_a_root_with_open_children_is_refused() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-open-children");
        install_db(&ws, dir.path());
        ws.push_task(sample_task_with_parent("epic", None, "proj"));
        ws.push_task(sample_task_with_parent("child", Some("epic"), "proj"));
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");

        assert_eq!(
            ws.update_task("proj", &TaskId::from("epic"), By::Seat(orchestrator), |task| {
                task.status = TaskStatus::Completed;
            }),
            Err(MoveError::OpenChildren(vec!["subject child".to_owned()])),
            "the refusal names the child that still has to be cancelled",
        );
        assert_eq!(ws.tasks_for_project("proj").len(), 2, "nothing moved");
        assert!(archived_of(&ws, "proj").is_empty(), "nothing archived");

        // Thirty open children is one line on the board's service line: the
        // message names the first few and counts the rest rather than
        // inlining a thirty-subject sentence.
        for n in 0..30 {
            ws.push_task(sample_task_with_parent(&format!("c{n}"), Some("epic"), "proj"));
        }
        let said = ws
            .update_task("proj", &TaskId::from("epic"), By::User, |task| {
                task.status = TaskStatus::Completed;
            })
            .expect_err("the root is refused")
            .to_string();
        assert!(said.contains("28 more"), "the tail was not counted: {said}");
        assert!(
            !said.contains("c20"),
            "the message inlines every subject rather than eliding: {said}"
        );
    }

    #[test]
    fn every_move_lands_in_the_history_with_its_by() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-history");
        install_db(&ws, dir.path());
        ws.push_task(sample_task("t-1", "proj"));
        let thread = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.claim_task("proj", &thread, &TaskId::from("t-1")).expect("claim");
        ws.update_task("proj", &TaskId::from("t-1"), By::Seat(thread.clone()), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal");

        let history = history_of(&ws, "proj");
        assert_eq!(history.len(), 3, "creation, claim and completion: {history:?}");
        assert_eq!(
            (history[1].from, history[1].to, history[1].by.clone()),
            (Some(TaskStatus::Pending), TaskStatus::InProgress, By::Seat(thread.clone())),
        );
        assert_eq!(
            (history[2].from, history[2].to, history[2].by.clone()),
            (Some(TaskStatus::InProgress), TaskStatus::Completed, By::Seat(thread)),
        );
    }

    /// Put a row in the test project `proj` on a dependency wait naming
    /// `blockers`.
    fn wait_task_on_set(
        ws: &Workspace,
        id: &str,
        slot: &SessionSlot,
        blockers: &[&str],
    ) -> Result<Task, MoveError> {
        let blockers: Vec<TaskId> = blockers.iter().map(|id| TaskId::from(*id)).collect();
        ws.wait_task_at_version(
            "proj",
            &TaskId::from(id),
            slot,
            WaitingKind::Dependency,
            None,
            None,
            &blockers,
            None,
        )
    }

    /// A dependency wait naming `blockers`, for a row seeded straight into
    /// the live set.
    fn waiting_on_blockers(blockers: &[&str]) -> Waiting {
        Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: None,
            question: None,
            on: blockers.iter().map(|id| TaskId::from(*id)).collect(),
            verification: false,
            parked: false,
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
    fn a_dependency_wait_refuses_the_row_itself() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-self");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });

        let refused = wait_task_on_set(&ws, "t-1", &seat, &["t-1"])
            .expect_err("a row cannot be its own blocker");
        assert_eq!(refused, MoveError::DependencyWaitOnItself(TaskId::from("t-1")));
        assert_eq!(
            refused.to_string(),
            "a row cannot wait on itself: t-1 cannot be its own blocker",
            "the refusal names the row",
        );
        let row = ws.tasks_for_project("proj").into_iter().next().expect("the row");
        assert_eq!(row.status, TaskStatus::Pending, "the refused wait moved nothing");
        assert_eq!(row.waiting_on, None, "and left no wait behind");
    }

    #[test]
    fn a_dependency_wait_refuses_a_terminal_blocker_naming_it() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-ended");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { status: TaskStatus::Completed, ..sample_task("blocker", "proj") });
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });

        let refused = wait_task_on_set(&ws, "t-1", &seat, &["blocker"])
            .expect_err("a terminal blocker cannot end again");
        assert_eq!(
            refused,
            MoveError::BlockerEnded { id: TaskId::from("blocker"), status: TaskStatus::Completed }
        );
        assert_eq!(
            refused.to_string(),
            "blocker blocker has already ended (completed); a dependency wait names open rows",
            "the refusal names the blocker and its state",
        );
    }

    #[test]
    fn a_dependency_wait_refuses_a_transitive_cycle_naming_the_path() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-cycle");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("a", "proj") });
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(waiting_on_blockers(&["c"])),
            ..sample_task("b", "proj")
        });
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(waiting_on_blockers(&["a"])),
            ..sample_task("c", "proj")
        });

        let refused = wait_task_on_set(&ws, "a", &seat, &["b"])
            .expect_err("b waits through c on a, so a waiting on b closes a cycle");
        assert_eq!(
            refused,
            MoveError::DependencyCycle(vec![
                TaskId::from("a"),
                TaskId::from("b"),
                TaskId::from("c"),
                TaskId::from("a"),
            ]),
            "the refusal carries the path from the waiting row back to itself",
        );
        assert!(refused.to_string().contains("a -> b -> c -> a"), "and spells the path: {refused}");
    }

    #[test]
    fn a_dependency_wait_collapses_duplicate_and_unordered_blockers() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-set");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(sample_task("blocker-a", "proj"));
        ws.push_task(sample_task("blocker-b", "proj"));
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });

        let waited = wait_task_on_set(&ws, "t-1", &seat, &["blocker-b", "blocker-a", "blocker-b"])
            .expect("the owner may wait on a set");
        let wait = waited.waiting_on.as_ref().expect("the wait it holds");
        assert_eq!(
            wait.on,
            vec![TaskId::from("blocker-a"), TaskId::from("blocker-b")],
            "the set is sorted and deduplicated before it is stored",
        );
    }

    /// Validation checks every blocker in the set, not only the first: a
    /// terminal blocker or a cycle found on a later id still refuses the wait.
    #[test]
    fn a_multi_blocker_wait_validates_every_blocker_past_the_first() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-past-first");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(sample_task("open", "proj"));
        ws.push_task(Task { status: TaskStatus::Completed, ..sample_task("done", "proj") });
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("a", "proj") });
        let refused = wait_task_on_set(&ws, "a", &seat, &["open", "done"])
            .expect_err("the second blocker has ended");
        assert_eq!(
            refused,
            MoveError::BlockerEnded { id: TaskId::from("done"), status: TaskStatus::Completed },
            "a terminal blocker found second refuses the wait",
        );

        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(waiting_on_blockers(&["a"])),
            ..sample_task("b", "proj")
        });
        let refused = wait_task_on_set(&ws, "a", &seat, &["open", "b"])
            .expect_err("the second blocker closes a cycle through b");
        assert_eq!(
            refused,
            MoveError::DependencyCycle(vec![
                TaskId::from("a"),
                TaskId::from("b"),
                TaskId::from("a"),
            ]),
            "a cycle found on the second blocker is refused with its path",
        );
        assert!(refused.to_string().contains("a -> b -> a"), "and spells the path: {refused}");
        let row = ws
            .tasks_for_project("proj")
            .into_iter()
            .find(|task| task.id == TaskId::from("a"))
            .expect("the row");
        assert_eq!(row.waiting_on, None, "neither refused wait moved the row");
    }

    /// Every stated id resolves, not just the first: a missing or ambiguous
    /// later id refuses the wait and leaves the row alone, and a unique
    /// later prefix lands as the full blocker id.
    #[test]
    fn a_multi_blocker_wait_resolves_every_stated_id_past_the_first() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-resolve-past-first");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(sample_task("open", "proj"));
        ws.push_task(sample_task("beta", "proj"));
        ws.push_task(sample_task("amb-1", "proj"));
        ws.push_task(sample_task("amb-2", "proj"));
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("a", "proj") });

        let refused = wait_task_on_set(&ws, "a", &seat, &["open", "ghost"])
            .expect_err("the second blocker names no row");
        assert_eq!(refused, MoveError::BlockerNotFound(TaskId::from("ghost")));
        let row = ws
            .tasks_for_project("proj")
            .into_iter()
            .find(|task| task.id == TaskId::from("a"))
            .expect("the row");
        assert_eq!(row.waiting_on, None, "the refused wait left the row unchanged");

        let refused = wait_task_on_set(&ws, "a", &seat, &["open", "amb"])
            .expect_err("the second blocker matches two rows");
        assert!(
            matches!(refused, MoveError::Ambiguous(ref candidates) if candidates.len() == 2),
            "an ambiguous second prefix is refused with its candidates: {refused:?}",
        );
        let row = ws
            .tasks_for_project("proj")
            .into_iter()
            .find(|task| task.id == TaskId::from("a"))
            .expect("the row");
        assert_eq!(row.waiting_on, None, "the ambiguous wait left the row unchanged");

        let waited = wait_task_on_set(&ws, "a", &seat, &["op", "be"])
            .expect("unique prefixes for both blockers resolve");
        assert_eq!(
            waited.waiting_on.as_ref().expect("the wait").on,
            vec![TaskId::from("beta"), TaskId::from("open")],
            "unique prefixes land as the sorted full ids",
        );
    }

    /// The blocker set is bounded: 16 blockers land, and 17 is refused with
    /// the limit named.
    #[test]
    fn a_dependency_wait_accepts_sixteen_blockers_and_refuses_seventeen() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-cap");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        let ids: Vec<String> = (0..17).map(|n| format!("b-{n:02}")).collect();
        for id in &ids {
            ws.push_task(sample_task(id, "proj"));
        }
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        let sorted = |range: std::ops::Range<usize>| {
            ids[range].iter().map(|id| TaskId::from(id.as_str())).collect::<Vec<_>>()
        };
        let accepted: Vec<&str> = ids[..16].iter().map(String::as_str).collect();
        let landed = wait_task_on_set(&ws, "t-1", &seat, &accepted)
            .expect("a wait on the full sixteen-blocker set lands");
        let wait = landed.waiting_on.as_ref().expect("the wait it holds");
        assert_eq!(wait.on, sorted(0..16), "all sixteen blockers are stored sorted");

        let over: Vec<&str> = ids[..17].iter().map(String::as_str).collect();
        let refused =
            wait_task_on_set(&ws, "t-1", &seat, &over).expect_err("17 blockers exceed the limit");
        assert_eq!(refused, MoveError::TooManyBlockers { count: 17, max: 16 });
        assert_eq!(
            refused.to_string(),
            "a dependency wait names 17 blockers; the limit is 16 - wait on one row that waits \
             on the others, or split the wait",
        );
        let held = ws.tasks_for_project("proj");
        let waiter = held.iter().find(|task| task.id == TaskId::from("t-1")).expect("waiter");
        assert_eq!(
            waiter.waiting_on.as_ref().map(|wait| wait.on.clone()),
            Some(sorted(0..16)),
            "the refused write left the sixteen-blocker wait intact",
        );

        // Sixteen unique ids plus a duplicate entry dedupe to sixteen raw
        // ids, so the wait is accepted.
        let mut with_duplicate: Vec<&str> = ids[..16].iter().map(String::as_str).collect();
        with_duplicate.push(ids[0].as_str());
        let repeated = wait_task_on_set(&ws, "t-1", &seat, &with_duplicate)
            .expect("sixteen unique ids plus a duplicate stays within the limit");
        assert_eq!(
            repeated.waiting_on.as_ref().expect("the wait").on,
            sorted(0..16),
            "and lands as the deduplicated set",
        );
    }

    /// The raw-id cap is checked before any id is resolved: an oversized
    /// array of ids naming nothing is refused as too many blockers rather
    /// than paying one project scan per entry to report the first missing id.
    #[test]
    fn a_dependency_wait_refuses_an_oversized_raw_set_before_resolving() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-cap-raw");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        let ghosts: Vec<String> = (0..17).map(|n| format!("ghost-{n:02}")).collect();
        let stated: Vec<&str> = ghosts.iter().map(String::as_str).collect();

        let refused =
            wait_task_on_set(&ws, "t-1", &seat, &stated).expect_err("17 raw ids exceed the cap");
        assert_eq!(refused, MoveError::TooManyBlockers { count: 17, max: 16 });
        let row = ws.tasks_for_project("proj").into_iter().next().expect("the row");
        assert_eq!(row.waiting_on, None, "the refused wait left the row unchanged");
    }

    #[test]
    fn a_dependency_wait_needs_at_least_one_blocker() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-empty");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });

        let refused = wait_task_on_set(&ws, "t-1", &seat, &[])
            .expect_err("a dependency wait over nothing would never release");
        assert_eq!(refused, MoveError::DependencyNeedsBlockers);
        assert_eq!(
            refused.to_string(),
            "a dependency wait names at least one blocker in `on`: a wait on nothing has \
             nothing to end",
        );
        assert_eq!(ws.tasks_for_project("proj")[0].waiting_on, None, "nothing was written");
    }

    #[test]
    fn a_non_dependency_wait_takes_no_blockers() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-kind");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });

        for kind in [WaitingKind::User, WaitingKind::Resource, WaitingKind::Orchestrator] {
            let refused = ws
                .wait_task_at_version(
                    "proj",
                    &TaskId::from("t-1"),
                    &seat,
                    kind,
                    None,
                    None,
                    &[TaskId::from("ghost")],
                    None,
                )
                .expect_err("only a dependency wait names blockers");
            assert_eq!(refused, MoveError::BlockersNeedADependency(kind));
            assert_eq!(
                refused.to_string(),
                blockers_need_a_dependency(kind),
                "the engine states the one refusal sentence for {kind:?}",
            );
        }
        assert_eq!(ws.tasks_for_project("proj")[0].waiting_on, None, "nothing was written");
    }

    #[test]
    fn a_partial_blocker_end_shrinks_the_wait_without_release() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-shrink");
        install_db(&ws, dir.path());
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.push_task(sample_task("epic", "proj"));
        ws.push_task(sample_task_with_parent("b-1", Some("epic"), "proj"));
        ws.push_task(sample_task_with_parent("b-2", Some("epic"), "proj"));
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        let initial = wait_task_on_set(&ws, "t-1", &seat, &["b-1", "b-2"])
            .expect("the owner may wait on both blockers");
        let held = initial.waiting_on.clone().expect("the wait it holds");
        let releases_for = |id: &str| {
            history_of(&ws, "proj")
                .into_iter()
                .filter(|transition| {
                    transition.task_id == TaskId::from(id)
                        && transition.from == Some(TaskStatus::Waiting)
                        && transition.to == TaskStatus::Pending
                })
                .collect::<Vec<_>>()
        };
        assert!(releases_for("t-1").is_empty());
        let past = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let backdate_waiter = || {
            ws.with_tasks_mut(|tasks| {
                let waiter = tasks
                    .iter_mut()
                    .find(|task| task.id == TaskId::from("t-1"))
                    .expect("the waiter");
                waiter.updated_at = past;
            });
        };
        backdate_waiter();

        ws.update_task("proj", &TaskId::from("b-1"), By::Seat(orchestrator.clone()), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the blocker is there");
        let rows = ws.tasks_for_project("proj");
        let waiter = rows.iter().find(|task| task.id == TaskId::from("t-1")).expect("the waiter");
        assert_eq!(waiter.status, TaskStatus::Waiting, "one blocker ending keeps the row waiting");
        let shrunk = waiter.waiting_on.as_ref().expect("the shrunk wait stays");
        assert_eq!(shrunk.on, vec![TaskId::from("b-2")], "only the ended blocker left the set");
        assert_eq!(
            *shrunk,
            Waiting { on: vec![TaskId::from("b-2")], ..held.clone() },
            "the shrink moves nothing but the set",
        );
        assert_eq!(waiter.version, initial.version + 1, "the shrink bumps the version");
        assert!(
            waiter.updated_at > past,
            "the shrink advances updated_at: {:?}",
            waiter.updated_at
        );
        assert!(
            releases_for("t-1").is_empty(),
            "the shrink records no Waiting to Pending transition, so no WaitResolved fires",
        );

        backdate_waiter();
        ws.update_task("proj", &TaskId::from("b-2"), By::Seat(orchestrator), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the blocker is there");
        let rows = ws.tasks_for_project("proj");
        let waiter = rows.iter().find(|task| task.id == TaskId::from("t-1")).expect("the waiter");
        assert_eq!(waiter.status, TaskStatus::Pending, "the last blocker ending releases the row");
        assert_eq!(waiter.waiting_on, None, "and clears the wait");
        assert_eq!(waiter.version, initial.version + 2, "the release bumps the version again");
        assert!(
            waiter.updated_at > past,
            "the release advances updated_at: {:?}",
            waiter.updated_at
        );
        let releases = releases_for("t-1");
        assert_eq!(releases.len(), 1, "one Waiting to Pending release transition");
        assert_eq!(releases[0].by, By::System, "driven by the core");
    }

    /// A partial shrink moves only `on`: every other wait field - a parked
    /// deferral, the chase's re-plan marker, the detail, a deadline, an
    /// acknowledgement, a snooze and a spent stamp - rides through intact.
    #[test]
    fn a_partial_shrink_preserves_every_other_wait_field() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-shrink-fields");
        install_db(&ws, dir.path());
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.push_task(sample_task("b-1", "proj"));
        ws.push_task(sample_task("b-2", "proj"));
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        wait_task_on_set(&ws, "t-1", &seat, &["b-1", "b-2"])
            .expect("the owner may wait on both blockers");
        let at = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        ws.update_task("proj", &TaskId::from("t-1"), By::System, |task| {
            if let Some(wait) = task.waiting_on.as_mut() {
                wait.detail = Some("waiting on both".to_owned());
                wait.parked = true;
                wait.replan = true;
                wait.due = Some(forge_primitives::tasks::Deadline {
                    at,
                    default: forge_primitives::tasks::DefaultIfIgnored::Escalate,
                    ran_at: None,
                    period_secs: Some(1_800),
                });
                wait.acknowledged_at = Some(at);
                wait.snoozed = Some(forge_primitives::tasks::Snooze {
                    until: forge_primitives::tasks::SnoozeUntil::At(at),
                    since: at,
                });
                wait.expired_at = Some(at);
            }
        })
        .expect("no refusal")
        .expect("the row is there");
        let held = ws
            .tasks_for_project("proj")
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .and_then(|task| task.waiting_on)
            .expect("the decorated wait holds");
        assert!(held.parked && held.replan, "the markers are seeded: {held:?}");
        assert!(
            held.detail.is_some()
                && held.due.is_some()
                && held.acknowledged_at.is_some()
                && held.snoozed.is_some()
                && held.expired_at.is_some(),
            "every optional field is seeded: {held:?}",
        );

        ws.update_task("proj", &TaskId::from("b-1"), By::Seat(orchestrator), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the blocker is there");
        let shrunk = ws
            .tasks_for_project("proj")
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .and_then(|task| task.waiting_on)
            .expect("the shrunk wait stays");
        assert_eq!(
            shrunk,
            Waiting { on: vec![TaskId::from("b-2")], ..held.clone() },
            "the shrink moves only the blocker set",
        );
    }

    #[test]
    fn deleting_one_blocker_shrinks_and_the_last_releases() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-delete");
        install_db(&ws, dir.path());
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(sample_task("b-1", "proj"));
        ws.push_task(sample_task("b-2", "proj"));
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        wait_task_on_set(&ws, "t-1", &seat, &["b-1", "b-2"])
            .expect("the owner may wait on both blockers");

        assert_eq!(
            ws.remove_task_tree("proj", &TaskId::from("b-1")).expect("deleted").len(),
            1,
            "the first blocker is gone",
        );
        let rows = ws.tasks_for_project("proj");
        let waiter = rows.iter().find(|task| task.id == TaskId::from("t-1")).expect("the waiter");
        assert_eq!(waiter.status, TaskStatus::Waiting, "one blocker deleted keeps the row waiting");
        let wait = waiter.waiting_on.as_ref().expect("the shrunk wait stays");
        assert_eq!(wait.on, vec![TaskId::from("b-2")], "no dangling id is left in the set");

        assert_eq!(
            ws.remove_task_tree("proj", &TaskId::from("b-2")).expect("deleted").len(),
            1,
            "the last blocker is gone",
        );
        let rows = ws.tasks_for_project("proj");
        let waiter = rows.iter().find(|task| task.id == TaskId::from("t-1")).expect("the waiter");
        assert_eq!(waiter.status, TaskStatus::Pending, "the last deletion releases the row");
        assert_eq!(waiter.waiting_on, None);
        let releases: Vec<_> = history_of(&ws, "proj")
            .into_iter()
            .filter(|transition| {
                transition.task_id == TaskId::from("t-1")
                    && transition.from == Some(TaskStatus::Waiting)
                    && transition.to == TaskStatus::Pending
            })
            .collect();
        assert_eq!(releases.len(), 1, "one release transition for the row");
        assert_eq!(releases[0].by, By::System);
    }

    #[test]
    fn canceling_a_blocker_completes_the_set_release() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-cancel");
        install_db(&ws, dir.path());
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(sample_task("b-1", "proj"));
        ws.push_task(sample_task("b-2", "proj"));
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        wait_task_on_set(&ws, "t-1", &seat, &["b-1", "b-2"])
            .expect("the owner may wait on both blockers");

        for id in ["b-1", "b-2"] {
            ws.update_task("proj", &TaskId::from(id), By::System, |task| {
                task.status = TaskStatus::Canceled;
            })
            .expect("no refusal")
            .expect("the blocker is there");
        }
        let rows = ws.tasks_for_project("proj");
        let waiter = rows.iter().find(|task| task.id == TaskId::from("t-1")).expect("the waiter");
        assert_eq!(
            waiter.status,
            TaskStatus::Pending,
            "canceling the last blocker releases the row"
        );
        assert_eq!(waiter.waiting_on, None, "with the wait cleared");
        let releases: Vec<_> = history_of(&ws, "proj")
            .into_iter()
            .filter(|transition| {
                transition.task_id == TaskId::from("t-1")
                    && transition.from == Some(TaskStatus::Waiting)
                    && transition.to == TaskStatus::Pending
            })
            .collect();
        assert_eq!(releases.len(), 1, "one release transition, not one per cancel");
        assert_eq!(releases[0].by, By::System);
    }

    #[test]
    fn expiry_cancels_a_blocker_and_releases_its_waiter() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-expire");
        install_db(&ws, dir.path());
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some("which shape".to_owned()),
                question: None,
                on: Vec::new(),
                verification: false,
                parked: false,
                replan: false,
                since: None,
                raised_at: None,
                due: None,
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
            }),
            ..sample_task("ask-blocker", "proj")
        });
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        wait_task_on_set(&ws, "t-1", &seat, &["ask-blocker"])
            .expect("the owner may wait on the ask row");

        let expired = ws
            .expire_ask("proj", &TaskId::from("ask-blocker"), SystemTime::now(), "the ask expired")
            .expect("the ask row expires");
        assert_eq!(expired.status, TaskStatus::Canceled, "the expiry cancels the blocker");
        let rows = ws.tasks_for_project("proj");
        let waiter = rows.iter().find(|task| task.id == TaskId::from("t-1")).expect("the waiter");
        assert_eq!(waiter.status, TaskStatus::Pending, "and releases its waiter");
        assert_eq!(waiter.waiting_on, None, "with no dangling blocker left");
        let releases: Vec<_> = history_of(&ws, "proj")
            .into_iter()
            .filter(|transition| {
                transition.task_id == TaskId::from("t-1")
                    && transition.from == Some(TaskStatus::Waiting)
                    && transition.to == TaskStatus::Pending
            })
            .collect();
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].by, By::System);
    }

    #[test]
    fn closing_a_tree_resolves_every_removed_row() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-close-tree");
        install_db(&ws, dir.path());
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.push_task(sample_task("epic", "proj"));
        ws.push_task(Task {
            status: TaskStatus::Completed,
            parent: Some(TaskId::from("epic")),
            ..sample_task("done", "proj")
        });
        ws.push_task(Task {
            status: TaskStatus::Completed,
            parent: Some(TaskId::from("done")),
            ..sample_task("deep", "proj")
        });
        for (waiter, blocker) in [("w-root", "epic"), ("w-child", "done"), ("w-deep", "deep")] {
            ws.push_task(Task {
                status: TaskStatus::Waiting,
                waiting_on: Some(waiting_on_blockers(&[blocker])),
                ..sample_task(waiter, "proj")
            });
        }

        ws.update_task("proj", &TaskId::from("epic"), By::Seat(orchestrator), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the root is there");
        let rows = ws.tasks_for_project("proj");
        assert_eq!(rows.len(), 3, "the tree is gone and only the waiters are left: {rows:?}");
        for id in ["w-root", "w-child", "w-deep"] {
            let waiter = rows.iter().find(|task| task.id == TaskId::from(id)).expect("the waiter");
            assert_eq!(
                waiter.status,
                TaskStatus::Pending,
                "{id} is released when the row it waited on is removed with the tree",
            );
            assert_eq!(waiter.waiting_on, None, "{id} keeps no dangling blocker");
        }
    }

    /// A blocker's end shrinks the wait in the same pass as the end itself,
    /// so one action emits one `TasksChanged` frame, not one per resolve plus
    /// the move's own.
    #[test]
    fn a_shrinking_blocker_end_emits_one_tasks_changed_frame() {
        let dir = tempdir().expect("tempdir");
        let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-announce-shrink");
        install_db(&ws, dir.path());
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.push_task(sample_task("b-1", "proj"));
        ws.push_task(sample_task("b-2", "proj"));
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(waiting_on_blockers(&["b-1", "b-2"])),
            ..sample_task("t-1", "proj")
        });
        while rx.try_recv().is_ok() {}

        ws.update_task("proj", &TaskId::from("b-1"), By::Seat(orchestrator), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the blocker is there");

        let (_key, tasks) = next_tasks_changed(&mut rx);
        assert!(
            tasks
                .iter()
                .any(|task| task.id == TaskId::from("t-1") && task.status == TaskStatus::Waiting),
            "the announced set carries the shrunk waiter",
        );
        let extra = rx.try_recv();
        assert!(
            extra.is_err(),
            "one shrinking blocker end emits one TasksChanged frame: {extra:?}",
        );
    }

    /// Closing a tree resolves every removed row in the close's own critical
    /// section, and the whole action announces once.
    #[test]
    fn a_closing_tree_releasing_two_waiters_emits_one_tasks_changed_frame() {
        let dir = tempdir().expect("tempdir");
        let (ws, mut rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-announce-close");
        install_db(&ws, dir.path());
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.push_task(sample_task("epic", "proj"));
        ws.push_task(Task {
            status: TaskStatus::Completed,
            parent: Some(TaskId::from("epic")),
            ..sample_task("done", "proj")
        });
        for (waiter, blocker) in [("w-root", "epic"), ("w-child", "done")] {
            ws.push_task(Task {
                status: TaskStatus::Waiting,
                waiting_on: Some(waiting_on_blockers(&[blocker])),
                ..sample_task(waiter, "proj")
            });
        }
        while rx.try_recv().is_ok() {}

        ws.update_task("proj", &TaskId::from("epic"), By::Seat(orchestrator), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the root is there");

        let (_key, tasks) = next_tasks_changed(&mut rx);
        for id in ["w-root", "w-child"] {
            let waiter =
                tasks.iter().find(|task| task.id == TaskId::from(id)).expect("waiter in the set");
            assert_eq!(
                waiter.status,
                TaskStatus::Pending,
                "{id} is released in the one announced set",
            );
        }
        let extra = rx.try_recv();
        assert!(
            extra.is_err(),
            "closing a tree releases its waiters with one TasksChanged frame: {extra:?}",
        );
    }

    /// A legacy wait stored before the kind split could carry `on` on any
    /// kind; its blocker ending releases it exactly as it did before the
    /// blocker-set cut, so no stored row is stranded on a row that is gone.
    #[test]
    fn a_legacy_non_dependency_wait_releases_on_its_blockers_end() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-legacy-kind");
        install_db(&ws, dir.path());
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.push_task(sample_task("blocker", "proj"));
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::Resource),
                detail: Some("a legacy wait that stored its blocker".to_owned()),
                ..waiting_on_blockers(&["blocker"])
            }),
            ..sample_task("t-1", "proj")
        });

        ws.update_task("proj", &TaskId::from("blocker"), By::Seat(orchestrator), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the blocker is there");

        let rows = ws.tasks_for_project("proj");
        let waiter = rows.iter().find(|task| task.id == TaskId::from("t-1")).expect("the waiter");
        assert_eq!(
            waiter.status,
            TaskStatus::Pending,
            "a legacy non-dependency wait with `on` releases on its blocker's end",
        );
        assert_eq!(waiter.waiting_on, None, "and its wait clears");
    }

    /// A blocker leaving a waiting set takes its per-blocker `WaitStall`
    /// chase row with it: a shrink forgets the blocker that left and keeps
    /// the rest, and the final release forgets the last one.
    #[test]
    fn a_shrink_and_release_forget_the_removed_blockers_wait_stall() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-forget-shrink");
        install_db(&ws, dir.path());
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.push_task(sample_task("epic", "proj"));
        ws.push_task(sample_task_with_parent("b-1", Some("epic"), "proj"));
        ws.push_task(sample_task_with_parent("b-2", Some("epic"), "proj"));
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(waiting_on_blockers(&["b-1", "b-2"])),
            ..sample_task("t-1", "proj")
        });
        seed_wait_stall(&ws, "proj", "t-1", Some("b-1"));
        seed_wait_stall(&ws, "proj", "t-1", Some("b-2"));
        seed_wait_stall(&ws, "proj", "t-other", Some("b-9"));
        let held_entries = |ws: &Workspace| {
            wait_stall_chases(ws, "proj")
                .into_iter()
                .filter(|chase| chase.rung == ChaseRung::WaitStall)
                .map(|chase| (chase.task_id.clone(), chase.subject.clone()))
                .collect::<Vec<_>>()
        };

        ws.update_task("proj", &TaskId::from("b-1"), By::Seat(orchestrator.clone()), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the blocker is there");
        let held = held_entries(&ws);
        assert!(
            !held.contains(&(Some(TaskId::from("t-1")), Some("b-1".to_owned()))),
            "the shrunk-out blocker's wait-stall entry is forgotten: {held:?}",
        );
        assert!(
            held.contains(&(Some(TaskId::from("t-1")), Some("b-2".to_owned()))),
            "the remaining blocker's entry stays: {held:?}",
        );
        assert!(
            held.contains(&(Some(TaskId::from("t-other")), Some("b-9".to_owned()))),
            "another row's entries are untouched: {held:?}",
        );

        ws.update_task("proj", &TaskId::from("b-2"), By::Seat(orchestrator), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the blocker is there");
        let held = held_entries(&ws);
        assert!(
            !held.contains(&(Some(TaskId::from("t-1")), Some("b-2".to_owned()))),
            "the released blocker's wait-stall entry is forgotten too: {held:?}",
        );
    }

    /// Seed one waiting row `t-1` on blocker `b-1` with the blocker-keyed
    /// and legacy subject-less `WaitStall` entries, release it through
    /// `release`, and assert both entries are forgotten while another row's
    /// entry stays.
    fn assert_release_forgets_the_wait_stalls(
        door: &str,
        blocker: Task,
        release: impl Fn(&Workspace, &SessionSlot),
    ) {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-forget-release");
        install_db(&ws, dir.path());
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.push_task(blocker);
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(waiting_on_blockers(&["b-1"])),
            ..sample_task("t-1", "proj")
        });
        seed_wait_stall(&ws, "proj", "t-1", Some("b-1"));
        seed_wait_stall(&ws, "proj", "t-1", None);
        seed_wait_stall(&ws, "proj", "t-other", Some("b-keep"));
        release(&ws, &orchestrator);
        let held: Vec<(Option<TaskId>, Option<String>)> = wait_stall_chases(&ws, "proj")
            .into_iter()
            .filter(|chase| chase.rung == ChaseRung::WaitStall)
            .map(|chase| (chase.task_id.clone(), chase.subject.clone()))
            .collect();
        assert!(
            !held.contains(&(Some(TaskId::from("t-1")), Some("b-1".to_owned()))),
            "{door}: the released blocker's WaitStall entry is forgotten: {held:?}",
        );
        assert!(
            !held.contains(&(Some(TaskId::from("t-1")), None)),
            "{door}: the released waiter's legacy subject-less entry is forgotten: {held:?}",
        );
        assert!(
            held.contains(&(Some(TaskId::from("t-other")), Some("b-keep".to_owned()))),
            "{door}: another row's WaitStall entry is untouched: {held:?}",
        );
    }

    /// A full release forgets the released waiter's legacy subject-less
    /// `WaitStall` entry whichever door drove the release, beside the removed
    /// pair entries.
    #[test]
    fn a_release_forgets_the_released_waiters_legacy_wait_stall() {
        assert_release_forgets_the_wait_stalls(
            "a blocker ending",
            sample_task("b-1", "proj"),
            |ws, orchestrator| {
                ws.update_task(
                    "proj",
                    &TaskId::from("b-1"),
                    By::Seat(orchestrator.clone()),
                    |task| {
                        task.status = TaskStatus::Completed;
                    },
                )
                .expect("no refusal")
                .expect("the blocker is there");
            },
        );
        assert_release_forgets_the_wait_stalls(
            "an ask expiring",
            Task {
                status: TaskStatus::Waiting,
                waiting_on: Some(Waiting {
                    kind: Some(WaitingKind::User),
                    detail: Some("which shape".to_owned()),
                    question: None,
                    on: Vec::new(),
                    verification: false,
                    parked: false,
                    replan: false,
                    since: None,
                    raised_at: None,
                    due: None,
                    acknowledged_at: None,
                    snoozed: None,
                    expired_at: None,
                }),
                ..sample_task("b-1", "proj")
            },
            |ws, _orchestrator| {
                ws.expire_ask("proj", &TaskId::from("b-1"), SystemTime::now(), "the ask expired")
                    .expect("the ask row expires");
            },
        );
        assert_release_forgets_the_wait_stalls(
            "a blocker deleted",
            sample_task("b-1", "proj"),
            |ws, _orchestrator| {
                ws.remove_task_tree("proj", &TaskId::from("b-1")).expect("deleted");
            },
        );
    }

    /// A row that ends or is deleted forgets its own `WaitStall` entries -
    /// the blockers its wait named and its legacy subject-less entry - and
    /// leaves every other row's and every other subject's entries alone.
    #[test]
    fn an_ended_or_deleted_row_forgets_its_own_wait_stall_entries() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-forget-end");
        install_db(&ws, dir.path());
        ws.push_task(sample_task("b-1", "proj"));
        ws.push_task(sample_task("b-2", "proj"));
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(waiting_on_blockers(&["b-1"])),
            ..sample_task("t-end", "proj")
        });
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(waiting_on_blockers(&["b-2"])),
            ..sample_task("t-del", "proj")
        });
        seed_wait_stall(&ws, "proj", "t-end", Some("b-1"));
        seed_wait_stall(&ws, "proj", "t-end", None);
        seed_wait_stall(&ws, "proj", "t-end", Some("b-keep"));
        seed_wait_stall(&ws, "proj", "t-del", Some("b-2"));
        seed_wait_stall(&ws, "proj", "t-del", None);
        let held_entries = |ws: &Workspace| {
            wait_stall_chases(ws, "proj")
                .into_iter()
                .filter(|chase| chase.rung == ChaseRung::WaitStall)
                .map(|chase| (chase.task_id.clone(), chase.subject.clone()))
                .collect::<Vec<_>>()
        };

        ws.update_task("proj", &TaskId::from("t-end"), By::System, |task| {
            task.status = TaskStatus::Canceled;
        })
        .expect("no refusal")
        .expect("the row is there");
        let held = held_entries(&ws);
        assert!(
            !held.contains(&(Some(TaskId::from("t-end")), Some("b-1".to_owned()))),
            "the ended row's blocker entry is forgotten: {held:?}",
        );
        assert!(
            !held.contains(&(Some(TaskId::from("t-end")), None)),
            "the ended row's legacy subject-less entry is forgotten: {held:?}",
        );
        assert!(
            held.contains(&(Some(TaskId::from("t-end")), Some("b-keep".to_owned()))),
            "a subject naming no blocker of the row's own wait is not the forget's: {held:?}",
        );
        assert!(
            held.contains(&(Some(TaskId::from("t-del")), Some("b-2".to_owned()))),
            "another row's entries stay: {held:?}",
        );

        ws.remove_task_tree("proj", &TaskId::from("t-del")).expect("deleted");
        let held = held_entries(&ws);
        assert!(
            !held.contains(&(Some(TaskId::from("t-del")), Some("b-2".to_owned()))),
            "the deleted row's blocker entry is forgotten: {held:?}",
        );
        assert!(
            !held.contains(&(Some(TaskId::from("t-del")), None)),
            "the deleted row's legacy subject-less entry is forgotten: {held:?}",
        );
    }

    /// Restating a wait onto a changed set or words forgets the old wait's
    /// `WaitStall` entries, while an identical restate keeps them.
    #[test]
    fn a_restated_wait_forgets_the_wait_stalls_it_dropped() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-forget-restate");
        install_db(&ws, dir.path());
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(sample_task("b-1", "proj"));
        ws.push_task(sample_task("b-2", "proj"));
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        wait_task_on_set(&ws, "t-1", &seat, &["b-1"]).expect("the owner may wait");
        seed_wait_stall(&ws, "proj", "t-1", Some("b-1"));
        seed_wait_stall(&ws, "proj", "t-1", None);
        seed_wait_stall(&ws, "proj", "t-1", Some("b-keep"));
        let held_entries = |ws: &Workspace| {
            wait_stall_chases(ws, "proj")
                .into_iter()
                .filter(|chase| chase.rung == ChaseRung::WaitStall)
                .map(|chase| (chase.task_id.clone(), chase.subject.clone()))
                .collect::<Vec<_>>()
        };

        wait_task_on_set(&ws, "t-1", &seat, &["b-1"]).expect("identical restate");
        let held = held_entries(&ws);
        assert!(
            held.contains(&(Some(TaskId::from("t-1")), Some("b-1".to_owned()))),
            "an identical restate keeps the blocker's wait-stall entry: {held:?}",
        );
        assert!(
            held.contains(&(Some(TaskId::from("t-1")), None)),
            "and the legacy subject-less entry: {held:?}",
        );

        ws.wait_task_at_version(
            "proj",
            &TaskId::from("t-1"),
            &seat,
            WaitingKind::Dependency,
            Some("different words".to_owned()),
            None,
            &[TaskId::from("b-1")],
            None,
        )
        .expect("a wait with changed words is a new wait");
        let held = held_entries(&ws);
        assert!(
            !held.contains(&(Some(TaskId::from("t-1")), Some("b-1".to_owned()))),
            "a replaced wait forgets the old blocker's entry: {held:?}",
        );
        assert!(
            !held.contains(&(Some(TaskId::from("t-1")), None)),
            "and the legacy subject-less entry: {held:?}",
        );
        assert!(
            held.contains(&(Some(TaskId::from("t-1")), Some("b-keep".to_owned()))),
            "a subject naming no blocker of the dropped wait is left alone: {held:?}",
        );

        seed_wait_stall(&ws, "proj", "t-1", Some("b-1"));
        wait_task_on_set(&ws, "t-1", &seat, &["b-2"]).expect("restate onto b-2");
        let held = held_entries(&ws);
        assert!(
            !held.contains(&(Some(TaskId::from("t-1")), Some("b-1".to_owned()))),
            "a changed blocker set forgets the dropped blocker's entry: {held:?}",
        );
        assert!(
            !held.contains(&(Some(TaskId::from("t-1")), None)),
            "and the legacy subject-less entry again: {held:?}",
        );
    }

    /// A non-terminal move off `waiting` clears the wait, so its
    /// `WaitStall` entries go with it just as a terminal end's do.
    #[test]
    fn a_non_terminal_move_off_waiting_forgets_its_wait_stalls() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-forget-move");
        install_db(&ws, dir.path());
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(sample_task("b-1", "proj"));
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        wait_task_on_set(&ws, "t-1", &seat, &["b-1"]).expect("the owner may wait");
        seed_wait_stall(&ws, "proj", "t-1", Some("b-1"));
        seed_wait_stall(&ws, "proj", "t-1", None);
        seed_wait_stall(&ws, "proj", "t-1", Some("b-keep"));
        let held_entries = |ws: &Workspace| {
            wait_stall_chases(ws, "proj")
                .into_iter()
                .filter(|chase| chase.rung == ChaseRung::WaitStall)
                .map(|chase| (chase.task_id.clone(), chase.subject.clone()))
                .collect::<Vec<_>>()
        };

        ws.update_task("proj", &TaskId::from("t-1"), By::System, |task| {
            task.status = TaskStatus::Pending;
        })
        .expect("no refusal")
        .expect("the row is there");
        assert_eq!(
            ws.tasks_for_project("proj")
                .into_iter()
                .find(|task| task.id == TaskId::from("t-1"))
                .and_then(|task| task.waiting_on),
            None,
            "the move off waiting cleared the wait",
        );
        let held = held_entries(&ws);
        assert!(
            !held.contains(&(Some(TaskId::from("t-1")), Some("b-1".to_owned()))),
            "the cleared wait's blocker entry is forgotten: {held:?}",
        );
        assert!(
            !held.contains(&(Some(TaskId::from("t-1")), None)),
            "and its legacy subject-less entry: {held:?}",
        );
        assert!(
            held.contains(&(Some(TaskId::from("t-1")), Some("b-keep".to_owned()))),
            "a subject naming no blocker of the dropped wait is left alone: {held:?}",
        );
    }

    /// A move's own transition is recorded in the same tasks lock that
    /// persisted the move, so a concurrent move on the same row cannot land
    /// its newer transition first and leave the older one last in history.
    #[test]
    fn a_move_transition_lands_before_a_concurrent_move_on_the_same_row_can_interleave() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-move-interleave-update");
        install_db(&ws, dir.path());
        ws.push_task(sample_task("t-1", "proj"));

        let hook_ws = std::sync::Arc::clone(&ws);
        *ws.move_interleave.lock() = Some(Box::new(move || {
            hook_ws
                .update_task("proj", &TaskId::from("t-1"), By::System, |task| {
                    task.status = TaskStatus::Pending;
                })
                .expect("the concurrent move lands in the post-lock window")
                .expect("the row is there");
        }));
        ws.update_task("proj", &TaskId::from("t-1"), By::System, |task| {
            task.status = TaskStatus::InProgress;
        })
        .expect("no refusal")
        .expect("the row is there");

        let history: Vec<_> = history_of(&ws, "proj")
            .into_iter()
            .filter(|transition| transition.task_id == TaskId::from("t-1"))
            .collect();
        let moves: Vec<_> = history.iter().map(|t| (t.from, t.to)).collect();
        assert_eq!(
            moves,
            vec![
                (None, TaskStatus::Pending),
                (Some(TaskStatus::Pending), TaskStatus::InProgress),
                (Some(TaskStatus::InProgress), TaskStatus::Pending),
            ],
            "the outer move's transition precedes the move that ran after it: {history:?}",
        );
    }

    /// The expire path's own transition is recorded in the same tasks lock
    /// that cancelled the row, so a concurrent move on that row cannot land
    /// its newer transition first and leave the older one last in history.
    #[test]
    fn an_expire_transition_lands_before_a_concurrent_move_on_the_same_row_can_interleave() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-move-interleave-expire");
        install_db(&ws, dir.path());
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some("which shape".to_owned()),
                question: None,
                on: Vec::new(),
                verification: false,
                parked: false,
                replan: false,
                since: None,
                raised_at: None,
                due: None,
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
            }),
            ..sample_task("b-1", "proj")
        });

        let hook_ws = std::sync::Arc::clone(&ws);
        *ws.move_interleave.lock() = Some(Box::new(move || {
            hook_ws
                .update_task("proj", &TaskId::from("b-1"), By::System, |task| {
                    task.status = TaskStatus::Pending;
                })
                .expect("the concurrent move lands in the post-lock window")
                .expect("the row is there");
        }));
        ws.expire_ask("proj", &TaskId::from("b-1"), SystemTime::now(), "the ask expired")
            .expect("the ask row expires");

        let history: Vec<_> = history_of(&ws, "proj")
            .into_iter()
            .filter(|transition| transition.task_id == TaskId::from("b-1"))
            .collect();
        let moves: Vec<_> = history.iter().map(|t| (t.from, t.to)).collect();
        assert_eq!(
            moves,
            vec![
                (None, TaskStatus::Waiting),
                (Some(TaskStatus::Waiting), TaskStatus::Canceled),
                (Some(TaskStatus::Canceled), TaskStatus::Pending),
            ],
            "the expire's transition precedes the move that ran after it: {history:?}",
        );
    }

    /// The wait path's own transition is recorded in the same tasks lock
    /// that persisted the wait, so a concurrent move on that row cannot land
    /// its newer transition first and leave the older one last in history.
    #[test]
    fn a_wait_transition_lands_before_a_concurrent_move_on_the_same_row_can_interleave() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-move-interleave-wait");
        install_db(&ws, dir.path());
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });

        let hook_ws = std::sync::Arc::clone(&ws);
        *ws.move_interleave.lock() = Some(Box::new(move || {
            hook_ws
                .update_task("proj", &TaskId::from("t-1"), By::System, |task| {
                    task.status = TaskStatus::InProgress;
                })
                .expect("the concurrent move lands in the post-lock window")
                .expect("the row is there");
        }));
        ws.wait_task_at_version(
            "proj",
            &TaskId::from("t-1"),
            &seat,
            WaitingKind::Orchestrator,
            None,
            None,
            &[],
            None,
        )
        .expect("the owner may wait");

        let history: Vec<_> = history_of(&ws, "proj")
            .into_iter()
            .filter(|transition| transition.task_id == TaskId::from("t-1"))
            .collect();
        let moves: Vec<_> = history.iter().map(|t| (t.from, t.to)).collect();
        assert_eq!(
            moves,
            vec![
                (None, TaskStatus::Pending),
                (Some(TaskStatus::Pending), TaskStatus::Waiting),
                (Some(TaskStatus::Waiting), TaskStatus::InProgress),
            ],
            "the wait's transition precedes the move that ran after it: {history:?}",
        );
    }

    /// **An update that leaves the row's status unchanged records no
    /// transition.** The write still lands, and history gains no entry.
    #[test]
    fn an_update_without_a_status_change_records_no_new_transition() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-transition-noop-update");
        install_db(&ws, dir.path());
        ws.push_task(sample_task("t-1", "proj"));
        let before = history_of(&ws, "proj");
        assert_eq!(
            before.iter().map(|t| (t.from, t.to)).collect::<Vec<_>>(),
            vec![(None, TaskStatus::Pending)],
            "precondition: pushing the row recorded its creation",
        );
        ws.update_task("proj", &TaskId::from("t-1"), By::System, |task| {
            task.subject = "renamed".to_owned();
        })
        .expect("no refusal")
        .expect("the row is there");
        let after = history_of(&ws, "proj");
        assert_eq!(
            after.len(),
            before.len(),
            "an update that keeps the status records no transition",
        );
        assert_eq!(
            ws.tasks_for_project("proj")
                .into_iter()
                .find(|task| task.id == TaskId::from("t-1"))
                .map(|task| task.subject),
            Some("renamed".to_owned()),
            "the update still landed",
        );
    }

    /// **Restating an identical wait on an already-Waiting row records no
    /// transition.** The first wait records `Pending -> Waiting`; the repeat
    /// leaves history at that entry.
    #[test]
    fn a_restated_identical_wait_on_a_waiting_row_records_no_new_transition() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-transition-noop-wait");
        install_db(&ws, dir.path());
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        let wait = |ws: &Workspace| {
            ws.wait_task_at_version(
                "proj",
                &TaskId::from("t-1"),
                &seat,
                WaitingKind::Orchestrator,
                None,
                None,
                &[],
                None,
            )
            .expect("the owner may wait")
        };
        wait(&ws);
        let before = history_of(&ws, "proj");
        let moves: Vec<_> = before.iter().map(|t| (t.from, t.to)).collect();
        assert_eq!(
            moves,
            vec![(None, TaskStatus::Pending), (Some(TaskStatus::Pending), TaskStatus::Waiting),],
            "precondition: the first wait recorded its transition",
        );
        wait(&ws);
        let after = history_of(&ws, "proj");
        assert_eq!(
            after.len(),
            before.len(),
            "an identical restate on an already-Waiting row records no transition",
        );
    }

    /// **expire_ask records its transition unconditionally.** A second expire
    /// on the already-canceled row still lands and records
    /// `Canceled -> Canceled`.
    #[test]
    fn expire_ask_records_its_transition_unconditionally() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-transition-expire-unconditional");
        install_db(&ws, dir.path());
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some("which shape".to_owned()),
                question: None,
                on: Vec::new(),
                verification: false,
                parked: false,
                replan: false,
                since: None,
                raised_at: None,
                due: None,
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
            }),
            ..sample_task("b-1", "proj")
        });
        let now = SystemTime::now();
        let first = ws
            .expire_ask("proj", &TaskId::from("b-1"), now, "the ask expired")
            .expect("the ask row expires");
        assert_eq!(first.status, TaskStatus::Canceled, "the first expire cancels the row");
        let second = ws
            .expire_ask("proj", &TaskId::from("b-1"), now, "expired again")
            .expect("a second expire still finds the row");
        assert_eq!(second.status, TaskStatus::Canceled, "the row stays canceled");
        let moves: Vec<_> = history_of(&ws, "proj")
            .into_iter()
            .filter(|transition| transition.task_id == TaskId::from("b-1"))
            .map(|t| (t.from, t.to))
            .collect();
        assert_eq!(
            moves,
            vec![
                (None, TaskStatus::Waiting),
                (Some(TaskStatus::Waiting), TaskStatus::Canceled),
                (Some(TaskStatus::Canceled), TaskStatus::Canceled),
            ],
            "the second expire records its transition unconditionally",
        );
    }

    /// **An answer landing after the drive's snapshot survives the expire.**
    /// The guarded expire refuses a row no longer at the snapshot version,
    /// so the answered row stays in progress instead of being canceled under
    /// the person's answer.
    #[test]
    fn expire_ask_at_version_leaves_an_answered_row_in_progress() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-expire-answered");
        install_db(&ws, dir.path());
        let at = std::time::SystemTime::UNIX_EPOCH;
        let now = at + std::time::Duration::from_secs(1_000);
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some("which shape".to_owned()),
                question: None,
                on: Vec::new(),
                verification: false,
                parked: false,
                replan: false,
                since: Some(at),
                raised_at: None,
                due: Some(forge_primitives::tasks::Deadline {
                    at,
                    default: forge_primitives::tasks::DefaultIfIgnored::Escalate,
                    ran_at: None,
                    period_secs: None,
                }),
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
            }),
            ..sample_task("b-1", "proj")
        });
        let snapshot = ws.tasks_for_project("proj")[0].version;
        ws.answer_decision(
            "proj",
            &TaskId::from("b-1"),
            By::User,
            AnswerValue::Text("the rounded shape".to_owned()),
            None,
            None,
        )
        .expect("no refusal")
        .expect("the row is there");

        let expired =
            ws.expire_ask_at_version("proj", &TaskId::from("b-1"), now, "expired", snapshot);
        assert!(expired.is_none(), "the stale snapshot refuses the expire");
        let rows = ws.tasks_for_project("proj");
        assert_eq!(rows[0].status, TaskStatus::InProgress, "the answer's move stands");
        assert_eq!(rows[0].waiting_on, None, "and its wait stayed cleared");
        assert_eq!(rows[0].detail.as_deref(), Some("the rounded shape"));
    }

    /// **A version-only move also refuses the guarded expire.** The row
    /// still waits on its ask with a valid wait, but its version moved since
    /// the drive's snapshot, so the stale expire leaves it waiting.
    #[test]
    fn expire_ask_at_version_leaves_a_version_moved_ask_waiting() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-expire-version-moved");
        install_db(&ws, dir.path());
        let at = std::time::SystemTime::UNIX_EPOCH;
        let now = at + std::time::Duration::from_secs(1_000);
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some("which shape".to_owned()),
                question: None,
                on: Vec::new(),
                verification: false,
                parked: false,
                replan: false,
                since: Some(at),
                raised_at: None,
                due: Some(forge_primitives::tasks::Deadline {
                    at,
                    default: forge_primitives::tasks::DefaultIfIgnored::Escalate,
                    ran_at: None,
                    period_secs: None,
                }),
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
            }),
            ..sample_task("b-1", "proj")
        });
        let snapshot = ws.tasks_for_project("proj")[0].version;
        ws.update_task("proj", &TaskId::from("b-1"), By::System, |task| {
            task.subject = "a renamed ask".to_owned();
        })
        .expect("no refusal");

        let expired =
            ws.expire_ask_at_version("proj", &TaskId::from("b-1"), now, "expired", snapshot);
        assert!(expired.is_none(), "the stale snapshot refuses the expire");
        let rows = ws.tasks_for_project("proj");
        assert_eq!(rows[0].status, TaskStatus::Waiting, "the still-waiting ask is not canceled");
        assert!(rows[0].waiting_on.is_some(), "and it keeps its wait");
        assert!(rows[0].version > snapshot, "the rename moved the version");
    }

    /// **A retimed due is not overwritten by the drive's default.** Mark and
    /// rearm refuse a row whose version moved since the snapshot, so the
    /// retimed deadline and its unspent state stay as the caller left them.
    #[test]
    fn mark_and_rearm_refuse_a_stale_version_and_keep_the_retimed_due() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-ask-stale-version");
        install_db(&ws, dir.path());
        let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(500);
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some("which shape".to_owned()),
                question: None,
                on: Vec::new(),
                verification: false,
                parked: false,
                replan: false,
                since: Some(std::time::SystemTime::UNIX_EPOCH),
                raised_at: None,
                due: Some(forge_primitives::tasks::Deadline {
                    at,
                    default: forge_primitives::tasks::DefaultIfIgnored::Escalate,
                    ran_at: None,
                    period_secs: None,
                }),
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
            }),
            ..sample_task("b-1", "proj")
        });
        let snapshot = ws.tasks_for_project("proj")[0].version;
        let retimed = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(900);
        ws.update_task("proj", &TaskId::from("b-1"), By::System, |task| {
            task.waiting_on.as_mut().expect("a wait").due.as_mut().expect("a due").at = retimed;
        })
        .expect("no refusal");

        let now = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        assert!(
            !ws.mark_ask_default_ran("proj", &TaskId::from("b-1"), now, snapshot),
            "the stale snapshot does not mark the retimed ask",
        );
        let next_at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(9_000);
        assert!(
            !ws.rearm_ask("proj", &TaskId::from("b-1"), next_at, snapshot),
            "the stale snapshot does not rearm the retimed ask",
        );
        let row = ws.tasks_for_project("proj")[0].clone();
        let due = row.waiting_on.as_ref().and_then(|wait| wait.due).expect("a due");
        assert_eq!(due.at, retimed, "the retimed deadline is untouched");
        assert_eq!(due.ran_at, None, "and still unspent");

        let current = row.version;
        assert!(
            ws.mark_ask_default_ran("proj", &TaskId::from("b-1"), now, current),
            "the current version marks the due run",
        );
        let marked = ws.tasks_for_project("proj")[0].clone();
        let due = marked.waiting_on.as_ref().and_then(|wait| wait.due).expect("a due");
        assert_eq!(due.ran_at, Some(now));
    }

    /// A fresh wait that lands right after the tasks lock drops cannot place
    /// a stale `Waiting -> Pending` release after its own transition: the
    /// release's transition is recorded in the same critical section that
    /// persisted the release.
    #[test]
    fn a_release_transition_lands_before_a_fresh_wait_can_interleave() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-release-race");
        install_db(&ws, dir.path());
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "proj");
        ws.push_task(sample_task("b-1", "proj"));
        ws.push_task(sample_task("c-1", "proj"));
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        wait_task_on_set(&ws, "t-1", &seat, &["b-1"]).expect("the owner may wait");

        let hook_ws = std::sync::Arc::clone(&ws);
        let hook_seat = seat.clone();
        let fresh_blocker = TaskId::from("c-1");
        *ws.move_interleave.lock() = Some(Box::new(move || {
            hook_ws
                .wait_task_at_version(
                    "proj",
                    &TaskId::from("t-1"),
                    &hook_seat,
                    WaitingKind::Dependency,
                    None,
                    None,
                    std::slice::from_ref(&fresh_blocker),
                    Some(2),
                )
                .expect("the fresh wait lands in the post-lock window");
        }));
        ws.update_task("proj", &TaskId::from("b-1"), By::Seat(orchestrator), |task| {
            task.status = TaskStatus::Completed;
        })
        .expect("no refusal")
        .expect("the blocker is there");

        let waiter_history: Vec<_> = history_of(&ws, "proj")
            .into_iter()
            .filter(|transition| transition.task_id == TaskId::from("t-1"))
            .collect();
        assert_eq!(
            waiter_history.iter().filter(|t| t.from == Some(TaskStatus::Waiting)).count(),
            1,
            "the release records exactly one Waiting transition: {waiter_history:?}",
        );
        assert_eq!(
            waiter_history.last().map(|transition| (transition.from, transition.to)),
            Some((Some(TaskStatus::Pending), TaskStatus::Waiting)),
            "the fresh wait is the newest transition, with no stale release after it: \
             {waiter_history:?}",
        );
    }

    /// The expire path records the released rows' transitions in the same
    /// critical section that persisted the release too: a fresh wait landing
    /// right after the lock drops cannot leave a stale release after it.
    #[test]
    fn a_release_transition_lands_before_a_fresh_wait_can_interleave_on_expire() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-release-race-expire");
        install_db(&ws, dir.path());
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some("which shape".to_owned()),
                question: None,
                on: Vec::new(),
                verification: false,
                parked: false,
                replan: false,
                since: None,
                raised_at: None,
                due: None,
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
            }),
            ..sample_task("b-1", "proj")
        });
        ws.push_task(sample_task("c-1", "proj"));
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        let waited = wait_task_on_set(&ws, "t-1", &seat, &["b-1"]).expect("the owner may wait");
        let released_version = waited.version.saturating_add(1);

        let hook_ws = std::sync::Arc::clone(&ws);
        let hook_seat = seat.clone();
        let fresh_blocker = TaskId::from("c-1");
        *ws.move_interleave.lock() = Some(Box::new(move || {
            hook_ws
                .wait_task_at_version(
                    "proj",
                    &TaskId::from("t-1"),
                    &hook_seat,
                    WaitingKind::Dependency,
                    None,
                    None,
                    std::slice::from_ref(&fresh_blocker),
                    Some(released_version),
                )
                .expect("the fresh wait lands in the post-lock window");
        }));
        ws.expire_ask("proj", &TaskId::from("b-1"), SystemTime::now(), "the ask expired")
            .expect("the ask row expires");

        let waiter_history: Vec<_> = history_of(&ws, "proj")
            .into_iter()
            .filter(|transition| transition.task_id == TaskId::from("t-1"))
            .collect();
        assert_eq!(
            waiter_history.iter().filter(|t| t.from == Some(TaskStatus::Waiting)).count(),
            1,
            "the release records exactly one Waiting transition: {waiter_history:?}",
        );
        assert_eq!(
            waiter_history.last().map(|transition| (transition.from, transition.to)),
            Some((Some(TaskStatus::Pending), TaskStatus::Waiting)),
            "the fresh wait is the newest transition, with no stale release after it: \
             {waiter_history:?}",
        );
    }

    /// The delete path records the released rows' transitions in the same
    /// critical section that persisted the release too: a fresh wait landing
    /// right after the lock drops cannot leave a stale release after it.
    #[test]
    fn a_release_transition_lands_before_a_fresh_wait_can_interleave_on_delete() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-release-race-delete");
        install_db(&ws, dir.path());
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(sample_task("b-1", "proj"));
        ws.push_task(sample_task("c-1", "proj"));
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        let waited = wait_task_on_set(&ws, "t-1", &seat, &["b-1"]).expect("the owner may wait");
        let released_version = waited.version.saturating_add(1);

        let hook_ws = std::sync::Arc::clone(&ws);
        let hook_seat = seat.clone();
        let fresh_blocker = TaskId::from("c-1");
        *ws.move_interleave.lock() = Some(Box::new(move || {
            hook_ws
                .wait_task_at_version(
                    "proj",
                    &TaskId::from("t-1"),
                    &hook_seat,
                    WaitingKind::Dependency,
                    None,
                    None,
                    std::slice::from_ref(&fresh_blocker),
                    Some(released_version),
                )
                .expect("the fresh wait lands in the post-lock window");
        }));
        ws.remove_task_tree("proj", &TaskId::from("b-1")).expect("the blocker is deleted");

        let waiter_history: Vec<_> = history_of(&ws, "proj")
            .into_iter()
            .filter(|transition| transition.task_id == TaskId::from("t-1"))
            .collect();
        assert_eq!(
            waiter_history.iter().filter(|t| t.from == Some(TaskStatus::Waiting)).count(),
            1,
            "the release records exactly one Waiting transition: {waiter_history:?}",
        );
        assert_eq!(
            waiter_history.last().map(|transition| (transition.from, transition.to)),
            Some((Some(TaskStatus::Pending), TaskStatus::Waiting)),
            "the fresh wait is the newest transition, with no stale release after it: \
             {waiter_history:?}",
        );
    }

    #[test]
    fn an_identical_restate_keeps_a_multi_blocker_set_whichever_order_it_names() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-restate");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(sample_task("b-1", "proj"));
        ws.push_task(sample_task("b-2", "proj"));
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        let first = wait_task_on_set(&ws, "t-1", &seat, &["b-1", "b-2"])
            .expect("the owner may wait on the set");
        let since = first.waiting_on.as_ref().and_then(|wait| wait.since).expect("stamped");
        ws.update_task("proj", &TaskId::from("t-1"), By::System, |task| {
            if let Some(wait) = task.waiting_on.as_mut() {
                wait.parked = true;
            }
        })
        .expect("no refusal")
        .expect("the row is there");

        let again = wait_task_on_set(&ws, "t-1", &seat, &["b-2", "b-1"])
            .expect("a repeated wait in another order is allowed");
        let wait = again.waiting_on.as_ref().expect("a wait holds");
        assert_eq!(
            wait.on,
            vec![TaskId::from("b-1"), TaskId::from("b-2")],
            "the restated set lands sorted",
        );
        assert_eq!(wait.since, Some(since), "the same set in another order keeps its start");
        assert!(wait.parked, "and the markers travel with it");
    }

    #[test]
    fn adding_a_blocker_to_a_wait_starts_a_new_wait() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("proj", "/tmp/tp-dep-grow");
        let seat = SessionSlot::thread("TestOrg", "proj", "w-1");
        ws.push_task(sample_task("b-1", "proj"));
        ws.push_task(sample_task("b-2", "proj"));
        ws.push_task(sample_task("b-3", "proj"));
        ws.push_task(Task { owner: Some(seat.clone()), ..sample_task("t-1", "proj") });
        wait_task_on_set(&ws, "t-1", &seat, &["b-1"]).expect("the owner may wait");
        let past = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let mark = |ws: &Workspace| {
            ws.update_task("proj", &TaskId::from("t-1"), By::System, |task| {
                if let Some(wait) = task.waiting_on.as_mut() {
                    wait.parked = true;
                    wait.replan = true;
                    wait.since = Some(past);
                }
            })
            .expect("no refusal")
            .expect("the row is there");
        };
        mark(&ws);

        // Adding a blocker is a new wait: the markers clear and the start
        // moves past the old one.
        let added = wait_task_on_set(&ws, "t-1", &seat, &["b-1", "b-2"])
            .expect("the owner may restate with another blocker");
        let wait = added.waiting_on.as_ref().expect("a wait holds");
        assert_eq!(wait.on, vec![TaskId::from("b-1"), TaskId::from("b-2")]);
        assert!(!wait.parked, "an added blocker is a new wait: the park clears");
        assert!(!wait.replan, "and the chase marker clears");
        assert!(
            wait.since.is_some_and(|stamped| stamped > past),
            "and the wait is restamped past its past start: {:?}",
            wait.since,
        );

        // Removing a blocker starts a new wait too.
        mark(&ws);
        let removed = wait_task_on_set(&ws, "t-1", &seat, &["b-1"])
            .expect("the owner may restate without one blocker");
        let wait = removed.waiting_on.as_ref().expect("a wait holds");
        assert_eq!(wait.on, vec![TaskId::from("b-1")]);
        assert!(!wait.parked, "a removed blocker is a new wait: the park clears");
        assert!(!wait.replan, "and the chase marker clears");
        assert!(
            wait.since.is_some_and(|stamped| stamped > past),
            "and the wait is restamped past its past start: {:?}",
            wait.since,
        );

        // Replacing a blocker starts a new wait too.
        mark(&ws);
        let replaced = wait_task_on_set(&ws, "t-1", &seat, &["b-3"])
            .expect("the owner may replace the blocker");
        let wait = replaced.waiting_on.as_ref().expect("a wait holds");
        assert_eq!(wait.on, vec![TaskId::from("b-3")]);
        assert!(!wait.parked, "a replaced blocker is a new wait: the park clears");
        assert!(!wait.replan, "and the chase marker clears");
        assert!(
            wait.since.is_some_and(|stamped| stamped > past),
            "and the wait is restamped past its past start: {:?}",
            wait.since,
        );
    }

    #[test]
    fn a_multi_blocker_chain_ends_on_the_user_when_any_branch_does() {
        let mut top = sample_task("top", "proj");
        top.status = TaskStatus::Waiting;
        top.waiting_on = Some(waiting_on_blockers(&["branch-a", "branch-b"]));
        let mut branch_a = sample_task("branch-a", "proj");
        branch_a.status = TaskStatus::Waiting;
        branch_a.waiting_on = Some(waiting_on_blockers(&["leaf"]));
        let mut branch_b = sample_task("branch-b", "proj");
        branch_b.status = TaskStatus::Waiting;
        branch_b.waiting_on = Some(waiting_on_blockers(&["user"]));
        let leaf = sample_task("leaf", "proj");
        let mut user = sample_task("user", "proj");
        user.status = TaskStatus::Waiting;
        user.waiting_on = Some(Waiting {
            kind: Some(WaitingKind::User),
            detail: Some("which shape".to_owned()),
            question: None,
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            since: None,
            raised_at: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
        });
        let rows = [top, branch_a, branch_b, leaf, user];
        let find = |id: &TaskId| rows.iter().find(|row| row.id == *id);
        assert!(
            chain_waits_on_user(&rows[0], find),
            "a user wait on any branch ends the chain on the user",
        );
    }
}
