//! `TasksFacade` - the seam between the task host-native tools and workspace
//! state. The production impl ([`ProdTasksFacade`]) resolves the caller's
//! project and drives the direct `Workspace` task methods; the mock
//! records calls for tool tests.
//!
//! Task-list mutations are direct `Workspace` methods (lock the `tasks`
//! mutex + persist), NOT Command-bus dispatches - a task is workspace
//! state, like the cron list beside it, not a session action.

use std::sync::{Arc, Weak};
use std::time::SystemTime;

use forge_primitives::tasks::{
    AnswerValue, AskKind, By, Deadline, DefaultIfIgnored, Disposition, Estimate, Evidence,
    LinkKind, Request, Task, TaskId, TaskKind, TaskLink, TaskStatus, Verify, WaitingKind,
};

use crate::SessionSlot;
use crate::mcp::caller_context::caller_context;
use crate::store::policy::PolicyNote;
use crate::tasks::{ClaimError, IdError, MoveError, ORCHESTRATOR_WAIT_TIMER_REFUSAL};
use crate::workspace::Workspace;

/// Why a `tasks__*` call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TasksError {
    /// The caller couldn't be mapped to a project (transient race, or the
    /// session ended). Shouldn't happen for a live session.
    UnknownCallerProject,
    /// The estimate words do not parse as a duration; named rather than
    /// stored so a caller hears it instead of losing the value.
    BadEstimate(String),
    /// The core refused the move (open children on a close).
    Refused(String),
    /// No task in the caller's project carries that id.
    NoSuchTask { id: String },
    /// The id names a row another project owns. The last two are the
    /// cases a refusal keeps apart: a caller told only "no such task"
    /// takes a typo and another project's row for the same answer.
    TaskInAnotherProject { id: String, project: String },
    /// This run's boot could not load the durable board. A read would claim
    /// the caller has nothing in flight, and a write would land on a set
    /// missing every on-disk row.
    Unavailable,
}

/// One link as a caller states it: the kind is derived from the target's
/// shape when it is not given.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub(crate) struct TaskLinkDraft {
    #[serde(default)]
    pub kind: Option<LinkKind>,
    #[serde(default)]
    pub label: Option<String>,
    pub target: String,
}

impl TaskLinkDraft {
    fn to_link(&self, at: SystemTime) -> TaskLink {
        TaskLink {
            kind: self.kind.unwrap_or_else(|| LinkKind::for_target(&self.target)),
            label: self.label.clone(),
            target: self.target.clone(),
            state: None,
            last_check: None,
            added_at: at,
        }
    }
}

/// What a completion rests on, as a caller states it. The verdict is
/// forge's own: a stated claim always arrives unchecked, so a new claim
/// never inherits the last one's stamp.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub(crate) struct EvidenceDraft {
    #[serde(default)]
    pub commit: Option<String>,
    /// The repository the commit and path are checked in, as an absolute
    /// path. Absent reads the row's project root.
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    /// The project orchestrator's own verification, in words. Bound like the
    /// excerpt it stands in for: trimmed, with blank words read as no
    /// claim at all.
    #[serde(default)]
    pub orchestrator_verified: Option<String>,
    #[serde(default)]
    pub excerpt: Option<String>,
}

/// Whether an evidence draft states the orchestrator's verification, read through
/// the one seam that defines a blank quote as no claim.
fn states_orchestrator_verification(evidence: Option<&EvidenceDraft>) -> bool {
    forge_primitives::tasks::orchestrator_verification(
        evidence.and_then(|evidence| evidence.orchestrator_verified.as_deref()),
    )
    .is_some()
}

impl EvidenceDraft {
    fn to_evidence(&self) -> Evidence {
        let named = |value: &Option<String>| {
            value.as_deref().map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned)
        };
        Evidence {
            commit: named(&self.commit),
            repo: named(&self.repo),
            path: named(&self.path),
            orchestrator_verified: named(&self.orchestrator_verified)
                .map(|words| Evidence::bounded_excerpt(&words)),
            excerpt: self
                .excerpt
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(Evidence::bounded_excerpt),
            verified_at: None,
            verified_repo: None,
            problem: None,
        }
    }
}

/// A task as `tasks__create` states it: the fields the caller supplies,
/// before the project, the id and the timestamps are stamped on.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskDraft {
    pub subject: String,
    #[serde(default)]
    pub active_form: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub status: Option<TaskStatus>,
    /// The label of the session holding it, in the caller's project.
    /// Absent is `unclaimed`.
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub estimate: Option<String>,
    /// Finite work or standing work; omitted reads as finite.
    #[serde(default)]
    pub kind: Option<forge_primitives::tasks::TaskKind>,
    /// A standing row's check interval, in the estimate grammar.
    #[serde(default)]
    pub cadence: Option<String>,
    /// Queue order; lower reads first.
    #[serde(default)]
    pub rank: Option<i64>,
    /// The gate the row is minted with; an epic's is never inherited.
    #[serde(default)]
    pub verify: Option<forge_primitives::tasks::Verify>,
    /// The user reserved this pick: the sweep leaves it for them.
    #[serde(default)]
    pub reserved: Option<forge_primitives::tasks::ReservedBy>,
    #[serde(default)]
    pub links: Vec<TaskLinkDraft>,
    /// What the completion will rest on. Stated at create so a row can be
    /// minted with its claim, or later by an update.
    #[serde(default)]
    pub evidence: Option<EvidenceDraft>,
}

/// An ask on the person as `tasks__wait` states it: the kind, the question,
/// and what the kind needs - a decision's options, a teaching's class, a
/// deadline with its named default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AskDraft {
    pub kind: AskKind,
    pub question: String,
    pub options: Vec<String>,
    pub class: Option<String>,
    /// Duration words ("2h", "1d"); `None` means no deadline.
    pub due: Option<String>,
    pub default: Option<DefaultIfIgnored>,
}

/// The tree a `tasks__delete` removed: the named task as it stood, and how
/// many descendants went with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemovedTaskTree {
    pub task: Task,
    pub descendants_removed: usize,
}

/// The fields `tasks__update` may change. An absent field is left alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub(crate) struct TaskPatch {
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub active_form: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub status: Option<TaskStatus>,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub estimate: Option<String>,
    #[serde(default)]
    pub rank: Option<i64>,
    #[serde(default)]
    pub verify: Option<forge_primitives::tasks::Verify>,
    /// Whether the orchestrator parks this wait by design: the chase leaves it
    /// alone rather than nudging it. Applies to a row that is waiting.
    #[serde(default)]
    pub parked: Option<bool>,
    /// Links to attach; a target already present on the row is left as it
    /// is, so the same PR linked twice stays one link.
    #[serde(default)]
    pub links_add: Vec<TaskLinkDraft>,
    /// Links to take off, by exact target.
    #[serde(default)]
    pub links_remove: Vec<String>,
    /// A new completion claim. It arrives unchecked, so restating it
    /// clears any earlier verdict - the gate stamps the next check.
    #[serde(default)]
    pub evidence: Option<EvidenceDraft>,
    /// A deadline for the row's current wait, in the estimate grammar; it
    /// arrives with `default`.
    #[serde(default)]
    pub due: Option<String>,
    /// The named default that runs when `due` passes.
    #[serde(default)]
    pub default: Option<DefaultIfIgnored>,
    /// The version the caller read. A stated version the row is not at
    /// refuses the write, so a lost update is visible.
    #[serde(default)]
    pub version: Option<u64>,
}

impl TaskPatch {
    /// Whether the patch states a field to move. `version` is the write's
    /// lock, not a move, and the defaulted link lists state nothing.
    fn moves_nothing(&self) -> bool {
        self.subject.is_none()
            && self.active_form.is_none()
            && self.detail.is_none()
            && self.status.is_none()
            && self.owner.is_none()
            && self.parent.is_none()
            && self.estimate.is_none()
            && self.rank.is_none()
            && self.verify.is_none()
            && self.parked.is_none()
            && self.links_add.is_empty()
            && self.links_remove.is_empty()
            && self.evidence.is_none()
            && self.due.is_none()
            && self.default.is_none()
    }

    /// Apply the stated fields to `task`. `org` and `project` name the
    /// caller's project, which is where an owner label is resolved;
    /// `estimate` arrives pre-parsed so an unparseable one is refused
    /// before any field moves.
    fn apply(
        &self,
        task: &mut Task,
        org: &str,
        project: &str,
        estimate: Option<Estimate>,
        at: SystemTime,
    ) {
        if let Some(subject) = &self.subject {
            task.subject.clone_from(subject);
        }
        if let Some(active_form) = &self.active_form {
            task.active_form = Some(active_form.clone());
        }
        if let Some(detail) = &self.detail {
            task.detail = Some(detail.clone());
        }
        if let Some(status) = self.status {
            task.status = status;
        }
        if let Some(owner) = &self.owner {
            task.owner = Some(SessionSlot::new(org, project, owner.clone()));
        }
        if let Some(parent) = &self.parent {
            task.parent = Some(TaskId::from(parent.as_str()));
        }
        if let Some(rank) = self.rank {
            task.rank = Some(rank);
        }
        if let Some(verify) = self.verify {
            task.verify = Some(verify);
        }
        if let Some(parked) = self.parked
            && let Some(wait) = task.waiting_on.as_mut()
        {
            wait.parked = parked;
        }
        for draft in &self.links_add {
            if !task.links.iter().any(|l| l.target == draft.target) {
                task.links.push(draft.to_link(at));
            }
        }
        task.links.retain(|l| !self.links_remove.contains(&l.target));
        if let Some(evidence) = &self.evidence {
            task.evidence = Some(evidence.to_evidence());
        }
        if let Some(estimate) = estimate {
            task.estimate = Some(estimate);
        }
    }
}

/// The refusal for a stated id that names nothing in the caller's
/// project: an id another project owns is named as such, so a caller
/// cannot read "no such task" as proof the row was never there.
fn missing_task_error(ws: &Workspace, project_name: &str, id: &TaskId) -> TasksError {
    let stated = id.as_str().to_owned();
    match ws.task_project_outside(project_name, id) {
        Some(project) => TasksError::TaskInAnotherProject { id: stated, project },
        None => TasksError::NoSuchTask { id: stated },
    }
}

/// The parent a write stores: the row a stated id names when it lands on
/// one, the words as stated when it names nothing (a child may point at a
/// row that is gone), and a refusal naming the rows when it names several.
fn resolve_parent(
    ws: &Workspace,
    project_name: &str,
    stated: Option<&str>,
) -> Result<Option<TaskId>, TasksError> {
    let Some(stated) = stated else { return Ok(None) };
    match ws.resolve_task_id(project_name, &TaskId::from(stated)) {
        Ok(id) => Ok(Some(id)),
        Err(IdError::NotFound) => Ok(Some(TaskId::from(stated))),
        Err(error @ IdError::Ambiguous(_)) => Err(TasksError::Refused(error.to_string())),
    }
}

/// The list's narrowing, one definition for the real path and the mock:
/// `owner` by label, `parent` by id, `status` by state, `kind` by the
/// row's work shape, and `ready` by the board's own mark.
fn narrow_rows(
    rows: Vec<crate::board::BoardRow>,
    owner: Option<&str>,
    parent: Option<&TaskId>,
    status: Option<TaskStatus>,
    kind: Option<forge_primitives::tasks::TaskKind>,
    ready: Option<bool>,
) -> Vec<crate::board::BoardRow> {
    rows.into_iter()
        .filter(|row| {
            owner.is_none_or(|label| row.task.owner.as_ref().is_some_and(|o| o.label() == label))
        })
        .filter(|row| parent.is_none_or(|id| row.task.parent.as_ref() == Some(id)))
        .filter(|row| status.is_none_or(|wanted| row.task.status == wanted))
        .filter(|row| kind.is_none_or(|wanted| row.task.kind == wanted))
        .filter(|row| ready.is_none_or(|wanted| row.marks.ready == wanted))
        .collect()
}

/// The archived row a stated id names: an exact id first, then a unique
/// prefix. `IdError` carries the same two cases the live resolution does.
fn find_archived(
    archived: &[forge_primitives::tasks::Task],
    stated: &TaskId,
) -> Result<forge_primitives::tasks::Task, IdError> {
    if let Some(found) = archived.iter().find(|task| task.id == *stated) {
        return Ok(found.clone());
    }
    if stated.as_str().is_empty() {
        return Err(IdError::NotFound);
    }
    let matched: Vec<&forge_primitives::tasks::Task> =
        archived.iter().filter(|task| task.id.as_str().starts_with(stated.as_str())).collect();
    match matched.as_slice() {
        [found] => Ok((*found).clone()),
        [] => Err(IdError::NotFound),
        several => Err(IdError::Ambiguous(
            several
                .iter()
                .map(|task| crate::tasks::IdCandidate {
                    id: task.id.clone(),
                    subject: task.subject.clone(),
                })
                .collect(),
        )),
    }
}

/// The task tools' view of the workspace. Sync - task-list mutations are
/// direct state writes with no async handler to await.
pub(crate) trait TasksFacade: Send + Sync {
    /// Register a task for the caller's project and return the new
    /// record, with its id and timestamps stamped.
    fn create_task(&self, caller: &SessionSlot, draft: TaskDraft) -> Result<Task, TasksError>;

    /// The caller's project's board rows, narrowed by `owner` (a label),
    /// `parent` (a task id), `status`, `kind` and `ready` when supplied.
    ///
    /// **A board this run could not load is `Unavailable`, never an empty
    /// list.** The in-memory set is empty while rows may be on disk, and a
    /// successor reads "no tasks in flight" as fact.
    fn list_tasks(
        &self,
        caller: &SessionSlot,
        owner: Option<&str>,
        parent: Option<&TaskId>,
        status: Option<TaskStatus>,
        kind: Option<forge_primitives::tasks::TaskKind>,
        ready: Option<bool>,
    ) -> Result<Vec<crate::board::BoardRow>, TasksError>;

    /// One row, whole: the record, its derived facts and its history; the
    /// archive's rows come back with their `archived_at` set and no
    /// history. Backs `tasks__get`.
    fn get_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
    ) -> Result<crate::board::BoardRow, TasksError>;

    /// Apply `patch` to the task `id` in the caller's project and return
    /// the record as the write left it. A missing id names its case:
    /// [`TasksError::NoSuchTask`] when the project has no such id,
    /// [`TasksError::TaskInAnotherProject`] when another project holds it.
    /// Open to every session in the project.
    fn update_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        patch: TaskPatch,
    ) -> Result<Task, TasksError>;

    /// Remove the task `id` and its descendants within the caller's
    /// project, returning the named task as it stood and how many
    /// descendants went with it. A missing id names its case the way
    /// [`TasksFacade::update_task`] does. `version` is the row as the
    /// caller read it.
    fn delete_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        version: u64,
    ) -> Result<RemovedTaskTree, TasksError>;

    /// Claim `id` for the caller at the version they read. Backs
    /// `tasks__claim`.
    fn claim_task(&self, caller: &SessionSlot, id: &str, version: u64) -> Result<Task, TasksError>;

    /// Put the caller's row `id` into waiting. Backs `tasks__wait`; an ask
    /// on the person arrives as a draft carrying the kind and what the
    /// kind needs. `version` is the row as the caller read it.
    fn wait_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        kind: WaitingKind,
        detail: Option<String>,
        question: Option<String>,
        on: &[TaskId],
        ask: Option<AskDraft>,
        version: u64,
    ) -> Result<Task, TasksError>;

    /// Record the person's answer to an ask: the value the kind needed -
    /// a decision's `choice`, a clarification's `text`, an exception's
    /// `disposition` - the note they left, and a teaching's `lesson`.
    /// Backs `tasks__answer`.
    fn answer_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        choice: Option<&str>,
        text: Option<&str>,
        disposition: Option<&str>,
        note: Option<&str>,
        lesson: Option<&str>,
        version: u64,
    ) -> Result<Task, TasksError>;

    /// The caller's project's settled policy notes. Backs `tasks__policy`.
    ///
    /// A read that cannot name its caller or reach the store is an error,
    /// never an empty set: `{"notes": []}` reads as "this project has no
    /// policy", which is a claim the caller cannot make when the store did
    /// not answer.
    fn policy_notes(&self, caller: &SessionSlot) -> Result<Vec<PolicyNote>, TasksError>;

    /// Add a policy note directly - the orchestrator's own write, beside the one a
    /// teaching answer lands.
    fn add_policy_note(
        &self,
        caller: &SessionSlot,
        class: &str,
        text: &str,
    ) -> Result<PolicyNote, TasksError>;

    /// The orchestrator completes a look wait with the approval the user gave,
    /// quoted. Backs `tasks__approve`; the core refuses a non-orchestrator.
    fn attest_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        approval: &str,
        version: u64,
    ) -> Result<Task, TasksError>;

    /// Re-raise a row waiting on the user so the person's wait notification
    /// fires again. Backs `tasks__raise`; the orchestrator's door only.
    fn raise_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        version: u64,
    ) -> Result<Task, TasksError>;
}

/// Production facade over `Weak<Workspace>` (weak to avoid a cycle with
/// the host tool catalogue the workspace owns).
pub(crate) struct ProdTasksFacade {
    workspace: Weak<Workspace>,
}

impl ProdTasksFacade {
    pub(crate) fn from_arc(workspace: &Arc<Workspace>) -> Arc<dyn TasksFacade> {
        Arc::new(Self { workspace: Arc::downgrade(workspace) })
    }
}

impl TasksFacade for ProdTasksFacade {
    fn create_task(&self, caller: &SessionSlot, draft: TaskDraft) -> Result<Task, TasksError> {
        let ws = self.workspace.upgrade().ok_or(TasksError::UnknownCallerProject)?;
        let cx = caller_context(&ws, caller).ok_or(TasksError::UnknownCallerProject)?;
        // **A failed boot load is not a fresh board.** Writing a row into a
        // set missing every on-disk row would duplicate one already there.
        if ws.durable_tasks_unavailable() {
            return Err(TasksError::Unavailable);
        }
        let now = SystemTime::now();
        let estimate = match draft.estimate.as_deref() {
            Some(words) => Some(
                Estimate::parse(words).ok_or_else(|| TasksError::BadEstimate(words.to_owned()))?,
            ),
            None => None,
        };
        let cadence = match draft.cadence.as_deref() {
            Some(words) => Some(
                Estimate::parse(words).ok_or_else(|| TasksError::BadEstimate(words.to_owned()))?,
            ),
            None => None,
        };
        let links = draft.links.iter().map(|draft| draft.to_link(now)).collect();
        // **Only the orchestrator mints a user gate.** The tool descriptions say
        // so; creation is where a thread would otherwise route around it.
        if draft.verify == Some(Verify::User) && caller.label() != crate::ORCHESTRATOR_LABEL {
            return Err(TasksError::Refused(
                "only the project orchestrator mints a user gate; hand the ask to your orchestrator, \
                 and it creates or gates the row"
                    .to_owned(),
            ));
        }
        // **Only the orchestrator writes its own verification.** The gate refuses a
        // thread's completion on the quote, but a thread that plants one on
        // a row it never completes leaves a later orchestrator move stamping the
        // thread's words as its own - so the write doors refuse it too.
        if states_orchestrator_verification(draft.evidence.as_ref())
            && caller.label() != crate::ORCHESTRATOR_LABEL
        {
            return Err(TasksError::Refused(
                "only the project orchestrator states `orchestrator_verified` when it creates a row: \
                 it is the orchestrator's own word for an artifact the gate cannot check, and a \
                 thread cannot vouch for its own work"
                    .to_owned(),
            ));
        }
        let mut task = Task {
            id: TaskId::from(uuid::Uuid::new_v4().to_string()),
            project_name: cx.project_name.clone(),
            subject: draft.subject,
            active_form: draft.active_form,
            detail: draft.detail,
            status: draft.status.unwrap_or(TaskStatus::Pending),
            kind: draft.kind.unwrap_or_default(),
            owner: draft
                .owner
                .map(|label| SessionSlot::new(&cx.project_org, &cx.project_name, label)),
            parent: resolve_parent(&ws, &cx.project_name, draft.parent.as_deref())?,
            waiting_on: None,
            request: None,
            estimate,
            cadence,
            rank: draft.rank,
            verify: draft.verify,
            attested: None,
            reserved: draft.reserved,
            links,
            evidence: draft.evidence.as_ref().map(EvidenceDraft::to_evidence),
            version: 0,
            archived_at: None,
            created_at: now,
            updated_at: now,
        };
        // A row's kind fixes its clock: standing work is checked on a
        // cadence, finite work against an estimate. Neither can be
        // corrected after creation, so a mismatched pair is refused here
        // rather than stored as a row that reads wrong forever.
        match (task.kind, task.cadence.is_some(), task.estimate.is_some()) {
            (TaskKind::Standing, false, _) => {
                return Err(TasksError::Refused(
                    "a standing row needs a `cadence` (30m, 2h, 1d, 1w): it is the interval its \
                     check comes due on"
                        .to_owned(),
                ));
            }
            (TaskKind::Standing, _, true) => {
                return Err(TasksError::Refused(
                    "a standing row is checked on its `cadence`, not an `estimate`; state the \
                     interval instead"
                        .to_owned(),
                ));
            }
            (TaskKind::Finite, true, _) => {
                return Err(TasksError::Refused(
                    "`cadence` is standing work's; a finite row takes an `estimate` and is \
                     chased when it overruns"
                        .to_owned(),
                ));
            }
            _ => {}
        }
        // A row minted straight into `completed` is a completion claim
        // like any other, and goes through the same gate: creation is not
        // a way around the evidence.
        if task.status == TaskStatus::Completed {
            ws.verify_completion_evidence(&cx.project_name, &mut task, &By::Seat(caller.clone()))
                .map_err(|refused| TasksError::Refused(refused.to_string()))?;
            // Nor a way around the look park: a finished row whose own
            // completion waits on the user lands waiting on that look.
            if task.verify == Some(Verify::User) {
                task.waiting_on = Some(crate::tasks::look_park(now));
                task.status = TaskStatus::Waiting;
            }
        }
        // **A row in `waiting` holds a wait, and every wait has a door.**
        // A create states no wait, and a fresh row holds none to revive:
        // on a row minted verify=user the waiting start is the look the
        // gate owes, so it mints the same park a completion lands; on any
        // other row it is refused by name (#3260).
        if task.status == TaskStatus::Waiting && task.waiting_on.is_none() {
            if task.verify == Some(Verify::User) {
                task.waiting_on = Some(crate::tasks::look_park(now));
            } else {
                // The create door's own words: no row exists yet, so the
                // move's refusal - which points at `tasks__wait` on the
                // row - cannot be the whole answer.
                return Err(TasksError::Refused(
                    "a row cannot start in `waiting` unless it is minted `verify: \"user\"` \
                     (that row parks on its look, and `tasks__approve` records it): create it \
                     in `pending` with `owner` naming its holder - an unclaimed row refuses \
                     `tasks__wait` - then state the wait with `tasks__wait`; or, as the \
                     project orchestrator, mint the gate"
                        .to_owned(),
                ));
            }
        }
        ws.push_task(task.clone());
        Ok(task)
    }

    fn list_tasks(
        &self,
        caller: &SessionSlot,
        owner: Option<&str>,
        parent: Option<&TaskId>,
        status: Option<TaskStatus>,
        kind: Option<forge_primitives::tasks::TaskKind>,
        ready: Option<bool>,
    ) -> Result<Vec<crate::board::BoardRow>, TasksError> {
        // **A vanished workspace and an unresolvable caller are errors, not
        // empty boards.** Every sibling verb answers UnknownCallerProject;
        // this one used to answer an empty list, which reads as a healthy
        // board with no rows.
        let ws = self.workspace.upgrade().ok_or(TasksError::UnknownCallerProject)?;
        let cx = caller_context(&ws, caller).ok_or(TasksError::UnknownCallerProject)?;
        // **A failed boot load is not an empty board.** The cron facade
        // refuses on its own flag; this one is the board's only reader, so
        // the refusal lives here rather than in each caller.
        if ws.durable_tasks_unavailable() {
            return Err(TasksError::Unavailable);
        }
        let rows =
            ws.board_rows(&cx.project_name, SystemTime::now(), crate::board::DEFAULT_STALE_SECS);
        // The filter names a row the same way an id does. An id naming
        // nothing, or several, keeps the literal comparison - the empty
        // answer a filter gives a name that is not there.
        let parent = parent.map(|stated| {
            ws.resolve_task_id(&cx.project_name, stated).unwrap_or_else(|_| stated.clone())
        });
        Ok(narrow_rows(rows, owner, parent.as_ref(), status, kind, ready))
    }

    fn get_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
    ) -> Result<crate::board::BoardRow, TasksError> {
        let ws = self.workspace.upgrade().ok_or(TasksError::UnknownCallerProject)?;
        let cx = caller_context(&ws, caller).ok_or(TasksError::UnknownCallerProject)?;
        // **A failed boot load is not a row that does not exist.** The board's
        // in-memory set is missing every on-disk row, so resolving an id here
        // would answer "no such task" for a row that is there. The refusal is
        // the same one `list_tasks` gives, by name.
        if ws.durable_tasks_unavailable() {
            return Err(TasksError::Unavailable);
        }
        let rows =
            ws.board_rows(&cx.project_name, SystemTime::now(), crate::board::DEFAULT_STALE_SECS);
        let live = match ws.resolve_task_id(&cx.project_name, id) {
            Ok(resolved) => rows.into_iter().find(|row| row.task.id == resolved),
            Err(IdError::Ambiguous(candidates)) => {
                return Err(TasksError::Refused(crate::tasks::ambiguous_words(&candidates)));
            }
            Err(IdError::NotFound) => None,
        };
        if let Some(row) = live {
            return Ok(row);
        }
        // The archive: a row that has left the live set is still readable,
        // and reads as what it is - closed, with no live history.
        // **An unreadable archive is not an absent row.** Answering "no such
        // task" for a store that could not be read would tell a caller the
        // record never existed.
        let archived = match ws.archived_tasks_for_project_checked(&cx.project_name) {
            Ok(rows) => rows,
            Err(reason) => {
                return Err(TasksError::Refused(format!(
                    "the task archive could not be read ({reason}), so the row may be there; \
                     the read is retryable"
                )));
            }
        };
        match find_archived(&archived, id) {
            Ok(task) => Ok(crate::board::BoardRow {
                task,
                worked_secs: 0,
                updated_secs_ago: 0,
                owner_live: true,
                wait_secs: None,
                marks: crate::board::Marks::default(),
                rollup: None,
                parent_subject: None,
                blocks: Vec::new(),
                history: Vec::new(),
                history_total: 0,
            }),
            Err(error) => Err(match error {
                IdError::NotFound => missing_task_error(&ws, &cx.project_name, id),
                IdError::Ambiguous(candidates) => {
                    TasksError::Refused(crate::tasks::ambiguous_words(&candidates))
                }
            }),
        }
    }

    fn update_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        patch: TaskPatch,
    ) -> Result<Task, TasksError> {
        // **A write that names no field is refused, not landed.** `id` and
        // `version` alone move nothing; landing them bumps the version and
        // answers with the unchanged row, so a caller whose payload lost
        // every field reads success and believes it wrote (measured
        // 2026-12-01: 11 no-field writes landed in one thread's transcript,
        // 16 no-field writes were emitted in another and 15 landed, the
        // longest run 12). The refusal is loud, and the row stays where
        // the caller read it. A partial payload is the documented contract
        // and is never refused: the server cannot tell a field left
        // unstated on purpose from one the caller meant to send.
        if patch.moves_nothing() {
            return Err(TasksError::Refused(
                "a write names the field it moves: `id` and `version` alone change nothing, so \
                 this would land as a no-op and bump the version. State at least one of \
                 `subject`, `active_form`, `detail`, `status`, `owner`, `parent`, `rank`, \
                 `verify`, `parked`, `links_add` (with a target), `links_remove` (by exact \
                 target), `evidence`, `estimate`, or `due` with `default`"
                    .to_owned(),
            ));
        }
        let ws = self.workspace.upgrade().ok_or(TasksError::UnknownCallerProject)?;
        let cx = caller_context(&ws, caller).ok_or(TasksError::UnknownCallerProject)?;
        // **A failed boot load is not a row to update.** The set is missing
        // every on-disk row, so an update would land on a row that is not
        // there, or on the wrong one.
        if ws.durable_tasks_unavailable() {
            return Err(TasksError::Unavailable);
        }
        // The gate is the orchestrator's to mint here as well: an update is the
        // other door creation has, and the descriptions promise one rule.
        if patch.verify == Some(Verify::User) && caller.label() != crate::ORCHESTRATOR_LABEL {
            return Err(TasksError::Refused(
                "only the project orchestrator mints a user gate; hand the ask to your orchestrator, \
                 and it gates the row"
                    .to_owned(),
            ));
        }
        // The write door refuses the field for the same reason the gate
        // refuses the completion: the quote is the orchestrator's own word, and an
        // update is the other way to plant one.
        if states_orchestrator_verification(patch.evidence.as_ref())
            && caller.label() != crate::ORCHESTRATOR_LABEL
        {
            return Err(TasksError::Refused(
                "only the project orchestrator states `orchestrator_verified` on an update: it is \
                 the orchestrator's own word for an artifact the gate cannot check, and a thread \
                 cannot vouch for its own work"
                    .to_owned(),
            ));
        }
        // **A wait's park is the orchestrator's record of the user's deferral.** Any
        // seat reaches this door, so the field is gated like the gate and
        // the quote above: a thread parking a teammate's - or its own - wait
        // would silence the drive, the chase and the overdue mark on a wait
        // nobody deferred.
        if patch.parked.is_some() && caller.label() != crate::ORCHESTRATOR_LABEL {
            return Err(TasksError::Refused(
                "only the project orchestrator parks a wait: `parked` records the user's own \
                 deferral, and the orchestrator is the one who heard it"
                    .to_owned(),
            ));
        }
        // The vouched-row restatement rule is the move's own (tasks.rs):
        // it runs inside the lock that resolved the row, so a stated
        // prefix cannot slip past a separate scan here.
        let estimate = match patch.estimate.as_deref() {
            Some(words) => Some(
                Estimate::parse(words).ok_or_else(|| TasksError::BadEstimate(words.to_owned()))?,
            ),
            None => None,
        };
        let mut patch = patch;
        if let Some(parent) = resolve_parent(&ws, &cx.project_name, patch.parent.as_deref())? {
            patch.parent = Some(parent.as_str().to_owned());
        }
        // A deadline arrives whole: a duration with its named default.
        let deadline = match (patch.due.as_deref(), patch.default) {
            (None, None) => None,
            (Some(words), Some(default)) => {
                let Some(period) = Estimate::parse(words) else {
                    return Err(TasksError::BadEstimate(words.to_owned()));
                };
                Some(Deadline {
                    at: SystemTime::now() + std::time::Duration::from_secs(period.secs),
                    default,
                    ran_at: None,
                    period_secs: Some(period.secs),
                })
            }
            (Some(_), None) => {
                return Err(TasksError::Refused(
                    "a deadline names its default-if-ignored: escalate, expire or reask".to_owned(),
                ));
            }
            (None, Some(_)) => {
                return Err(TasksError::Refused(
                    "a default-if-ignored needs the `due` it runs at".to_owned(),
                ));
            }
        };
        let at = SystemTime::now();
        let expected = patch.version;
        ws.update_task_at_version(
            &cx.project_name,
            id,
            By::Seat(caller.clone()),
            expected,
            |task| {
                // **The timer rule runs on the row the write lands on.**
                // The drive runs a wait's named default on a wait on the
                // person whose row stays waiting - a parked user ask keeps
                // the due it holds rather than taking a new one, and runs it
                // past its due - so a timer on any other would read as a
                // live deadline that never fires. The rule sits here, inside
                // the move's own lock, beside the rule that drops a wait the
                // move ends: a caller whose row changed under its pre-read -
                // even a versionless one - cannot time a wait it never
                // read.
                if deadline.is_some() {
                    let Some(wait) = task.waiting_on.as_ref() else {
                        return Err(MoveError::TimerWithoutWait);
                    };
                    // The kind is the sentence a caller gets even when the
                    // wait is also parked: a orchestrator wait's refusal is its
                    // own, wherever it stands.
                    match wait.kind {
                        Some(WaitingKind::User) => {}
                        Some(WaitingKind::Orchestrator) => {
                            return Err(MoveError::TimerOnOrchestratorWait);
                        }
                        Some(WaitingKind::Dependency) => {
                            return Err(MoveError::TimerOnDependencyWait);
                        }
                        Some(WaitingKind::Resource) => {
                            return Err(MoveError::TimerOnResourceWait);
                        }
                        None => return Err(MoveError::TimerOnKindlessWait),
                    }
                    // **A parked user ask keeps its minted due: the drive
                    // leaves it alone within the waiting period and initiates
                    // past it; a parked look stays exempt past its due and
                    // never runs a default; an unparked look's due default
                    // still runs but never becomes a due-initiated direct ask
                    // and keeps its own approve/send-back path; a snoozed look
                    // is not named in the drive's nudge and no thread is
                    // nudged for it while its snooze holds.**
                    // The park is the user's own deferral, so a newly stated
                    // deadline
                    // beside it - or by the same write that parks it - is
                    // refused: a parked wait keeps the `due` it holds.
                    if patch.parked.unwrap_or(wait.parked) {
                        return Err(MoveError::TimerOnParkedWait);
                    }
                    // **A deadline rides a wait the write keeps.** The
                    // gate keys on the patch's stated status, and a
                    // completion that parks on the user's look replaces
                    // the wait, so a stated timer cannot ride it. A timer
                    // on a row whose wait this write does not keep - moved
                    // off `waiting`, or a terminal row that kept its spent
                    // wait (`expire_ask`) - would read as a live deadline
                    // that never runs.
                    let stays_waiting =
                        patch.status.map_or(task.status == TaskStatus::Waiting, |status| {
                            status == TaskStatus::Waiting
                        });
                    if !stays_waiting {
                        return Err(MoveError::TimerOffWait);
                    }
                }
                // **A non-orchestrator seat cannot reassign an ask row.** A
                // row waiting on a user ask is answered and recorded by its
                // holder, so a thread taking another's row by `owner` would
                // steal the holder door; only the project orchestrator takes
                // an ask row over, and it does so to ask and record it.
                let owner_changes = patch.owner.as_deref().is_some_and(|owner| {
                    task.owner.as_ref().map(SessionSlot::label) != Some(owner)
                });
                let on_user_ask = task.status == TaskStatus::Waiting
                    && task.waiting_on.as_ref().is_some_and(|wait| {
                        !wait.verification && wait.kind == Some(WaitingKind::User)
                    });
                if caller.label() != crate::ORCHESTRATOR_LABEL && owner_changes && on_user_ask {
                    return Err(MoveError::UserAskOwnerOrchestratorOnly);
                }
                patch.apply(task, &cx.project_org, &cx.project_name, estimate, at);
                if let Some(deadline) = deadline
                    && let Some(wait) = task.waiting_on.as_mut()
                {
                    wait.due = Some(deadline);
                }
                Ok(())
            },
        )
        .map_err(|refused| TasksError::Refused(refused.to_string()))?
        .ok_or_else(|| missing_task_error(&ws, &cx.project_name, id))
    }

    fn delete_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        version: u64,
    ) -> Result<RemovedTaskTree, TasksError> {
        let ws = self.workspace.upgrade().ok_or(TasksError::UnknownCallerProject)?;
        let cx = caller_context(&ws, caller).ok_or(TasksError::UnknownCallerProject)?;
        // **A failed boot load is not a row to remove.** The set is missing
        // every on-disk row, so a delete would remove nothing or the wrong
        // tree.
        if ws.durable_tasks_unavailable() {
            return Err(TasksError::Unavailable);
        }
        // The stated id resolves before anything is removed: the cascade
        // also collects orphans pointing at the id, so "something was
        // removed" would be true for an id that never existed.
        let resolved = match ws.resolve_task_id(&cx.project_name, id) {
            Ok(resolved) => resolved,
            Err(IdError::NotFound) => return Err(missing_task_error(&ws, &cx.project_name, id)),
            Err(error @ IdError::Ambiguous(_)) => {
                return Err(TasksError::Refused(error.to_string()));
            }
        };
        let removed = ws
            .remove_task_tree_at_version(&cx.project_name, &resolved, Some(version))
            .map_err(|refused| TasksError::Refused(refused.to_string()))?;
        // The tree can be gone by the time the removal runs only if
        // another seat removed it between the resolve and the lock.
        let Some(task) = removed.iter().find(|t| t.id == resolved).cloned() else {
            return Err(missing_task_error(&ws, &cx.project_name, id));
        };
        Ok(RemovedTaskTree { task, descendants_removed: removed.len() - 1 })
    }

    fn claim_task(&self, caller: &SessionSlot, id: &str, version: u64) -> Result<Task, TasksError> {
        let ws = self.workspace.upgrade().ok_or(TasksError::UnknownCallerProject)?;
        let cx = caller_context(&ws, caller).ok_or(TasksError::UnknownCallerProject)?;
        // **A failed boot load is not a row to claim.** The set is missing
        // every on-disk row, so a claim would answer "no such task" for a
        // row that is there.
        if ws.durable_tasks_unavailable() {
            return Err(TasksError::Unavailable);
        }
        let stated = TaskId::from(id);
        match ws.claim_task_at_version(&cx.project_name, caller, &stated, Some(version)) {
            Ok(task) => Ok(task),
            Err(ClaimError::NotFound) => Err(missing_task_error(&ws, &cx.project_name, &stated)),
            Err(refused) => Err(TasksError::Refused(refused.to_string())),
        }
    }

    fn wait_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        kind: WaitingKind,
        detail: Option<String>,
        question: Option<String>,
        on: &[TaskId],
        ask: Option<AskDraft>,
        version: u64,
    ) -> Result<Task, TasksError> {
        // **The request rides every bulk row it is on**, so its record is
        // bounded where it enters: a question one sentence, its options a
        // few short phrases, its class a slug.
        const MAX_OPTION: usize = 120;
        const MAX_OPTIONS: usize = 8;
        const MAX_CLASS: usize = 64;
        let ws = self.workspace.upgrade().ok_or(TasksError::UnknownCallerProject)?;
        let cx = caller_context(&ws, caller).ok_or(TasksError::UnknownCallerProject)?;
        // **A failed boot load is not a row to wait on.** The set is missing
        // every on-disk row, so a wait would answer "no such task" for a row
        // that is there.
        if ws.durable_tasks_unavailable() {
            return Err(TasksError::Unavailable);
        }
        // **A wait that is not a dependency names no blockers**, including
        // the ask path, which never reaches the engine: refuse it here with
        // the sentence the tool and engine use, before any kind-specific
        // refusal so every non-dependency kind hears the same sentence.
        if kind != WaitingKind::Dependency && !on.is_empty() {
            return Err(TasksError::Refused(crate::tasks::blockers_need_a_dependency(kind)));
        }
        // **The raw-id cap is checked before any id resolves**, after a
        // cheap dedupe of the stated ids, so an oversized array never
        // reaches the engine's resolve loop. Prefix collapse can only shrink
        // the distinct count, so the engine's post-resolve cap is a
        // defensive invariant that cannot fire after its raw-deduped cap.
        if kind == WaitingKind::Dependency {
            let mut seen = std::collections::HashSet::new();
            let mut distinct = 0usize;
            for id in on {
                if seen.insert(id) {
                    distinct += 1;
                }
            }
            if distinct > crate::tasks::MAX_DEPENDENCY_BLOCKERS {
                return Err(TasksError::Refused(
                    MoveError::TooManyBlockers {
                        count: distinct,
                        max: crate::tasks::MAX_DEPENDENCY_BLOCKERS,
                    }
                    .to_string(),
                ));
            }
        }
        // **An orchestrator wait is a thread's block on its orchestrator.** The
        // orchestrator cannot park a row on itself, and the kind names no row and carries no
        // timer: it is answered, not waited out - except a hand-over wait, which carries no
        // question and is held to the cut's merge or close.
        if kind == WaitingKind::Orchestrator {
            if caller.label() == crate::ORCHESTRATOR_LABEL {
                return Err(TasksError::Refused(
                    "an orchestrator cannot wait on itself; a thread's block goes to its \
                     orchestrator, and a block on the person is a user wait"
                        .to_owned(),
                ));
            }
            if ask.is_some() {
                return Err(TasksError::Refused(ORCHESTRATOR_WAIT_TIMER_REFUSAL.to_owned()));
            }
        }
        // **An ask on the person is the orchestrator's to raise.** The
        // instructions and the wait description both say so; a thread's
        // ask goes through its orchestrator, which owns what the user is shown.
        if (kind == WaitingKind::User || ask.is_some())
            && caller.label() != crate::ORCHESTRATOR_LABEL
        {
            return Err(TasksError::Refused(
                "only the project orchestrator raises an ask on the user; report the question to \
                 your orchestrator and let it put the row to them"
                    .to_owned(),
            ));
        }
        let waited = if let Some(draft) = ask {
            let question = draft.question.trim();
            if question.is_empty() {
                // **A stated question that never arrives names its own
                // case.** A seat resumed across the field's addition
                // resends the tool list its transcript recorded, and the
                // call layer drops what that list does not carry, so the
                // refusal must not read as "you forgot it" alone.
                return Err(TasksError::Refused(
                    "an ask needs `question`: this call arrived with a missing or blank \
                     `question`, so state the ask in one sentence and send it again. If this \
                     session's catalogue does not offer `question` at all, it was resumed \
                     across the field's addition and resends the tool list its transcript \
                     recorded: have the user restart the session, then state the ask again"
                        .to_owned(),
                ));
            }
            if question.chars().count() > crate::tasks::MAX_QUESTION {
                return Err(TasksError::Refused(format!(
                    "the question is {} characters; keep it to {}",
                    question.chars().count(),
                    crate::tasks::MAX_QUESTION,
                )));
            }
            match draft.kind {
                AskKind::Decision => {
                    if draft.options.is_empty() {
                        return Err(TasksError::Refused(
                            "a decision enumerates at least one option; a question with a \
                             free-text answer is a clarification"
                                .to_owned(),
                        ));
                    }
                    if draft.options.len() > MAX_OPTIONS {
                        return Err(TasksError::Refused(format!(
                            "{} options is more than a card can carry; list at most {MAX_OPTIONS}",
                            draft.options.len(),
                        )));
                    }
                    if let Some(over) = draft
                        .options
                        .iter()
                        .find(|o| o.trim().is_empty() || o.chars().count() > MAX_OPTION)
                    {
                        return Err(TasksError::Refused(format!(
                            "every option is a short phrase of at most {MAX_OPTION} characters; \
                             \"{over}\" is not"
                        )));
                    }
                }
                AskKind::Clarification | AskKind::Exception => {
                    if !draft.options.is_empty() {
                        return Err(TasksError::Refused(
                            "only a decision carries options; a clarification is answered in \
                             words and an exception by a disposition"
                                .to_owned(),
                        ));
                    }
                }
                AskKind::Teaching => {
                    if !draft.options.is_empty() {
                        return Err(TasksError::Refused(
                            "only a decision carries options; a teaching is answered with the \
                             lesson"
                                .to_owned(),
                        ));
                    }
                }
            }
            let class = if draft.kind == AskKind::Teaching {
                let Some(class) = draft.class.as_deref().map(str::trim).filter(|c| !c.is_empty())
                else {
                    return Err(TasksError::Refused(
                        "a teaching names its `class`: the recurring trouble the lesson settles"
                            .to_owned(),
                    ));
                };
                if class.chars().count() > MAX_CLASS {
                    return Err(TasksError::Refused(format!(
                        "the class is {} characters; keep it to {MAX_CLASS}",
                        class.chars().count(),
                    )));
                }
                Some(class.to_owned())
            } else {
                if draft.class.is_some() {
                    return Err(TasksError::Refused(
                        "only a teaching carries a `class`".to_owned(),
                    ));
                }
                None
            };
            // **A deadline names the default that runs when it passes**,
            // and there is no approve default: the pair arrives together.
            let due = match (draft.due.as_deref(), draft.default) {
                (None, None) => None,
                (Some(words), Some(default)) => {
                    let Some(period) = Estimate::parse(words) else {
                        return Err(TasksError::BadEstimate(words.to_owned()));
                    };
                    Some(Deadline {
                        at: SystemTime::now() + std::time::Duration::from_secs(period.secs),
                        default,
                        ran_at: None,
                        period_secs: Some(period.secs),
                    })
                }
                (Some(_), None) => {
                    return Err(TasksError::Refused(
                        "a deadline names its default-if-ignored: escalate, expire or reask"
                            .to_owned(),
                    ));
                }
                (None, Some(_)) => {
                    return Err(TasksError::Refused(
                        "a default-if-ignored needs the `due` it runs at".to_owned(),
                    ));
                }
            };
            ws.wait_request_task_at_version(
                &cx.project_name,
                id,
                caller,
                detail,
                Request {
                    kind: draft.kind,
                    question: question.to_owned(),
                    options: draft.options,
                    class,
                    answer: None,
                },
                due,
                Some(version),
            )
        } else {
            ws.wait_task_at_version(
                &cx.project_name,
                id,
                caller,
                kind,
                detail,
                question,
                on,
                Some(version),
            )
        };
        match waited {
            Ok(task) => Ok(task),
            Err(MoveError::NotFound) => Err(missing_task_error(&ws, &cx.project_name, id)),
            Err(MoveError::BlockerNotFound(blocker)) => {
                Err(missing_task_error(&ws, &cx.project_name, &blocker))
            }
            Err(refused) => Err(TasksError::Refused(refused.to_string())),
        }
    }

    fn answer_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        choice: Option<&str>,
        text: Option<&str>,
        disposition: Option<&str>,
        note: Option<&str>,
        lesson: Option<&str>,
        version: u64,
    ) -> Result<Task, TasksError> {
        let ws = self.workspace.upgrade().ok_or(TasksError::UnknownCallerProject)?;
        let cx = caller_context(&ws, caller).ok_or(TasksError::UnknownCallerProject)?;
        // **A failed boot load is not a row to answer.** The set is missing
        // every on-disk row, so an answer would land on a row that is not
        // there.
        if ws.durable_tasks_unavailable() {
            return Err(TasksError::Unavailable);
        }
        // **The stated id resolves once, here in the facade.** The row the
        // caller named - a full id or a unique prefix - resolves to the one
        // full id the answer moves on; resolution does not run again inside
        // the move.
        let resolved = match ws.resolve_task_id(&cx.project_name, id) {
            Ok(resolved) => resolved,
            Err(IdError::NotFound) => {
                return Err(missing_task_error(&ws, &cx.project_name, id));
            }
            Err(error @ IdError::Ambiguous(_)) => {
                return Err(TasksError::Refused(error.to_string()));
            }
        };
        // **A thread records only the answer to an ask on a row it holds.**
        // The orchestrator stands behind any ask in its project; a thread
        // holds its own rows and asks the person directly once the waiting
        // period has passed.
        if caller.label() != crate::ORCHESTRATOR_LABEL {
            let holds = ws
                .tasks_for_project(&cx.project_name)
                .iter()
                .any(|task| task.id == resolved && task.owner.as_ref() == Some(caller));
            if !holds {
                return Err(TasksError::Refused(
                    "a thread records the answer only to an ask on a row it holds; report the \
                     answer to the row's holder or your orchestrator"
                        .to_owned(),
                ));
            }
        }
        // **One door, one value for the kind**: a decision's choice, a
        // clarification's text, an exception's disposition. A teaching's
        // text doubles as the lesson the policy note is written from.
        let value = match (choice, text, disposition) {
            (Some(choice), None, None) => AnswerValue::Choice(choice.trim().to_owned()),
            (None, Some(text), None) => AnswerValue::Text(text.trim().to_owned()),
            (None, None, Some(disposition)) => {
                let Some(disposition) = Disposition::parse(disposition) else {
                    return Err(TasksError::Refused(format!(
                        "a disposition is one of {}; \"{disposition}\" is not",
                        Disposition::ALL.map(Disposition::as_str).join(", "),
                    )));
                };
                AnswerValue::Disposition(disposition)
            }
            _ => {
                return Err(TasksError::Refused(
                    "an answer states exactly one of `choice`, `text` or `disposition`".to_owned(),
                ));
            }
        };
        // The answer is the person's own act, relayed through a session:
        // recording it as that session's move would attribute the value to
        // the thread that typed it.
        match ws.answer_decision_at_version(
            &cx.project_name,
            &resolved,
            By::User,
            value,
            note,
            lesson,
            Some(version),
        ) {
            Ok(Some(task)) => Ok(task),
            Ok(None) => Err(missing_task_error(&ws, &cx.project_name, id)),
            Err(refused) => Err(TasksError::Refused(refused.to_string())),
        }
    }

    fn policy_notes(&self, caller: &SessionSlot) -> Result<Vec<PolicyNote>, TasksError> {
        // **A vanished workspace and an unresolvable caller are errors, not
        // an empty policy set.** Every sibling read answers
        // `UnknownCallerProject`; an empty set here would read as "this
        // project has no policy", which is a claim neither case can make.
        let ws = self.workspace.upgrade().ok_or(TasksError::UnknownCallerProject)?;
        let cx = caller_context(&ws, caller).ok_or(TasksError::UnknownCallerProject)?;
        // **A failed policy read is not an empty set.** The store's own
        // refusal carries the reason, mirroring the archive's checked read.
        ws.policy_notes_for_project(&cx.project_name).map_err(|error| {
            TasksError::Refused(format!(
                "the policy store could not be read ({error}), so the set may be there; \
                 the read is retryable"
            ))
        })
    }

    fn add_policy_note(
        &self,
        caller: &SessionSlot,
        class: &str,
        text: &str,
    ) -> Result<PolicyNote, TasksError> {
        let ws = self.workspace.upgrade().ok_or(TasksError::UnknownCallerProject)?;
        let cx = caller_context(&ws, caller).ok_or(TasksError::UnknownCallerProject)?;
        // **Policy notes are their own store.** The tasks table's boot
        // failure says nothing about the policy table, so this door does not
        // read `durable_tasks_unavailable`: a tasks-store failure must not
        // refuse a policy write that would succeed. The write's own failure
        // (the store unavailable, or the write refused) is what this door
        // reports, below.
        if caller.label() != crate::ORCHESTRATOR_LABEL {
            return Err(TasksError::Refused(
                "only the project orchestrator writes a policy note; hand the lesson to your orchestrator"
                    .to_owned(),
            ));
        }
        let class = class.trim();
        let text = text.trim();
        if class.is_empty() || class.chars().count() > 64 {
            return Err(TasksError::Refused(
                "a policy class is a short slug, 1 to 64 characters".to_owned(),
            ));
        }
        if text.is_empty() || text.chars().count() > 1_000 {
            return Err(TasksError::Refused(
                "a policy note is the lesson itself, 1 to 1000 characters".to_owned(),
            ));
        }
        // The orchestrator's own write records its source as any row carrying the
        // class, or the orchestrator's seat when none does.
        ws.settle_policy(&cx.project_name, class, text, &TaskId::from("orchestrator")).ok_or_else(
            || {
                TasksError::Refused(
                    "the policy note could not be written; this run's store is unavailable"
                        .to_owned(),
                )
            },
        )
    }

    fn attest_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        approval: &str,
        version: u64,
    ) -> Result<Task, TasksError> {
        let ws = self.workspace.upgrade().ok_or(TasksError::UnknownCallerProject)?;
        let cx = caller_context(&ws, caller).ok_or(TasksError::UnknownCallerProject)?;
        // **A failed boot load is not a row to attest.** The set is missing
        // every on-disk row, so an attestation would answer "no such task"
        // for a row that is there.
        if ws.durable_tasks_unavailable() {
            return Err(TasksError::Unavailable);
        }
        match ws.attest_task_at_version(&cx.project_name, id, caller, approval, Some(version)) {
            Ok(Some(task)) => Ok(task),
            Ok(None) => Err(missing_task_error(&ws, &cx.project_name, id)),
            Err(refused) => Err(TasksError::Refused(refused.to_string())),
        }
    }

    fn raise_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        version: u64,
    ) -> Result<Task, TasksError> {
        if caller.label() != crate::ORCHESTRATOR_LABEL {
            return Err(TasksError::Refused(
                "only the project orchestrator re-raises a user wait: a thread hands the ask to \
                 its orchestrator"
                    .to_owned(),
            ));
        }
        let ws = self.workspace.upgrade().ok_or(TasksError::UnknownCallerProject)?;
        let cx = caller_context(&ws, caller).ok_or(TasksError::UnknownCallerProject)?;
        if ws.durable_tasks_unavailable() {
            return Err(TasksError::Unavailable);
        }
        match ws.raise_user_wait_at_version(
            &cx.project_name,
            id,
            caller,
            Some(version),
            SystemTime::now(),
        ) {
            Ok(Some(task)) => Ok(task),
            Ok(None) => Err(missing_task_error(&ws, &cx.project_name, id)),
            Err(refused) => Err(TasksError::Refused(refused.to_string())),
        }
    }
}

/// One recorded `create_task` call: caller, draft, the record returned.
#[cfg(test)]
type CreateCall = (SessionSlot, TaskDraft, Task);

/// A canned record for the mock's default result.
#[cfg(test)]
fn mock_task(caller: &SessionSlot) -> Task {
    let now = SystemTime::UNIX_EPOCH;
    Task {
        id: TaskId::from("mock-task-id"),
        project_name: caller.project().to_owned(),
        subject: "mock".to_owned(),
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
        evidence: None,
        version: 0,
        archived_at: None,
        created_at: now,
        updated_at: now,
    }
}

/// The filters one `tasks__list` call was made with.
#[cfg(test)]
type ListCall = (Option<String>, Option<String>, Option<TaskStatus>, Option<bool>);

/// One `tasks__claim` call: the caller and the row it asked for.
#[cfg(test)]
type ClaimCall = (SessionSlot, String);

/// One `tasks__answer` call: the caller, the row, the value parts, and the
/// note.
#[cfg(test)]
type AnswerCall =
    (SessionSlot, TaskId, Option<String>, Option<String>, Option<String>, Option<String>);

/// One `tasks__wait` call: the caller, the row, the wait kind, the detail,
/// the row waited on, the ask draft when the wait is on the person, and a
/// orchestrator wait's question.
#[cfg(test)]
type WaitCall = (
    SessionSlot,
    TaskId,
    WaitingKind,
    Option<String>,
    Vec<TaskId>,
    Option<AskDraft>,
    Option<String>,
);

/// Records calls + returns preloaded results so the tool tests can assert
/// the tool correctly parses args, resolves the caller, and surfaces
/// facade results/errors - without a real workspace.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct MockTasksFacade {
    pub created: parking_lot::Mutex<Vec<CreateCall>>,
    pub rows: parking_lot::Mutex<Vec<crate::board::BoardRow>>,
    pub listed: parking_lot::Mutex<Vec<ListCall>>,
    pub list_result: parking_lot::Mutex<Option<Result<Vec<crate::board::BoardRow>, TasksError>>>,
    pub updated: parking_lot::Mutex<Vec<(SessionSlot, TaskId, TaskPatch)>>,
    pub update_result: parking_lot::Mutex<Option<Result<Task, TasksError>>>,
    pub deleted: parking_lot::Mutex<Vec<(SessionSlot, TaskId)>>,
    pub delete_result: parking_lot::Mutex<Option<Result<RemovedTaskTree, TasksError>>>,
    pub claimed: parking_lot::Mutex<Vec<ClaimCall>>,
    pub claim_result: parking_lot::Mutex<Option<Result<Task, TasksError>>>,
    pub waited: parking_lot::Mutex<Vec<WaitCall>>,
    pub wait_result: parking_lot::Mutex<Option<Result<Task, TasksError>>>,
    pub answered: parking_lot::Mutex<Vec<AnswerCall>>,
    pub answer_result: parking_lot::Mutex<Option<Result<Task, TasksError>>>,
    pub got: parking_lot::Mutex<Vec<(SessionSlot, TaskId)>>,
    pub attested: parking_lot::Mutex<Vec<(SessionSlot, TaskId, String)>>,
    pub raised: parking_lot::Mutex<Vec<(SessionSlot, TaskId, u64)>>,
    pub raise_result: parking_lot::Mutex<Option<Result<Task, TasksError>>>,
}

#[cfg(test)]
impl MockTasksFacade {
    pub(crate) fn new() -> Self {
        Self::default()
    }
    pub(crate) fn into_arc(self) -> Arc<dyn TasksFacade> {
        Arc::new(self)
    }
}

#[cfg(test)]
impl TasksFacade for MockTasksFacade {
    fn create_task(&self, caller: &SessionSlot, draft: TaskDraft) -> Result<Task, TasksError> {
        let now = SystemTime::UNIX_EPOCH;
        let task = Task {
            id: TaskId::from("mock-task-id"),
            project_name: caller.project().to_owned(),
            subject: draft.subject.clone(),
            active_form: draft.active_form.clone(),
            detail: draft.detail.clone(),
            status: draft.status.unwrap_or(TaskStatus::Pending),
            kind: draft.kind.unwrap_or_default(),
            owner: draft
                .owner
                .clone()
                .map(|label| SessionSlot::new(caller.org(), caller.project(), label)),
            // The mock keeps the parent as stated; resolving it to the row
            // it names is the prod facade's step, so a tool-level test must
            // read a prefix here as unresolved.
            parent: draft.parent.as_deref().map(TaskId::from),
            waiting_on: None,
            request: None,
            estimate: draft.estimate.as_deref().and_then(Estimate::parse),
            cadence: draft.cadence.as_deref().and_then(Estimate::parse),
            rank: draft.rank,
            verify: draft.verify,
            attested: None,
            reserved: draft.reserved,
            links: draft.links.iter().map(|draft| draft.to_link(now)).collect(),
            evidence: draft.evidence.as_ref().map(EvidenceDraft::to_evidence),
            version: 0,
            archived_at: None,
            created_at: now,
            updated_at: now,
        };
        self.created.lock().push((caller.clone(), draft, task.clone()));
        Ok(task)
    }

    fn claim_task(
        &self,
        caller: &SessionSlot,
        id: &str,
        _version: u64,
    ) -> Result<Task, TasksError> {
        self.claimed.lock().push((caller.clone(), id.to_owned()));
        self.claim_result.lock().clone().unwrap_or_else(|| Ok(mock_task(caller)))
    }

    fn wait_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        kind: WaitingKind,
        detail: Option<String>,
        question: Option<String>,
        on: &[TaskId],
        ask: Option<AskDraft>,
        _version: u64,
    ) -> Result<Task, TasksError> {
        self.waited.lock().push((
            caller.clone(),
            id.clone(),
            kind,
            detail,
            on.to_vec(),
            ask,
            question,
        ));
        self.wait_result.lock().clone().unwrap_or_else(|| Ok(mock_task(caller)))
    }

    fn answer_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        choice: Option<&str>,
        text: Option<&str>,
        disposition: Option<&str>,
        note: Option<&str>,
        lesson: Option<&str>,
        _version: u64,
    ) -> Result<Task, TasksError> {
        self.answered.lock().push((
            caller.clone(),
            id.clone(),
            choice.map(str::to_owned),
            text.map(str::to_owned),
            disposition.map(str::to_owned),
            lesson.or(note).map(str::to_owned),
        ));
        self.answer_result.lock().clone().unwrap_or_else(|| Ok(mock_task(caller)))
    }

    fn policy_notes(&self, _caller: &SessionSlot) -> Result<Vec<PolicyNote>, TasksError> {
        Ok(Vec::new())
    }

    fn add_policy_note(
        &self,
        caller: &SessionSlot,
        class: &str,
        text: &str,
    ) -> Result<PolicyNote, TasksError> {
        Ok(PolicyNote {
            id: "mock-policy".to_owned(),
            project_name: caller.project().to_owned(),
            class: class.to_owned(),
            text: text.to_owned(),
            source_task: "mock".to_owned(),
            at: SystemTime::UNIX_EPOCH,
        })
    }

    fn attest_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        approval: &str,
        _version: u64,
    ) -> Result<Task, TasksError> {
        self.attested.lock().push((caller.clone(), id.clone(), approval.to_owned()));
        let mut task = mock_task(caller);
        task.attested = Some(forge_primitives::tasks::Attestation {
            evidence: approval.to_owned(),
            at: SystemTime::UNIX_EPOCH,
        });
        Ok(task)
    }

    fn raise_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        version: u64,
    ) -> Result<Task, TasksError> {
        self.raised.lock().push((caller.clone(), id.clone(), version));
        if let Some(result) = self.raise_result.lock().clone() {
            return result;
        }
        let mut task = mock_task(caller);
        task.status = TaskStatus::Waiting;
        task.waiting_on = Some(forge_primitives::tasks::Waiting {
            kind: Some(WaitingKind::User),
            detail: Some("sign this off".to_owned()),
            question: None,
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            since: Some(SystemTime::UNIX_EPOCH),
            raised_at: Some(SystemTime::UNIX_EPOCH),
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
        });
        Ok(task)
    }

    fn list_tasks(
        &self,
        _caller: &SessionSlot,
        owner: Option<&str>,
        parent: Option<&TaskId>,
        status: Option<TaskStatus>,
        kind: Option<forge_primitives::tasks::TaskKind>,
        ready: Option<bool>,
    ) -> Result<Vec<crate::board::BoardRow>, TasksError> {
        self.listed.lock().push((
            owner.map(str::to_owned),
            parent.map(|id| id.as_str().to_owned()),
            status,
            ready,
        ));
        if let Some(result) = self.list_result.lock().take() {
            return result;
        }
        Ok(narrow_rows(self.rows.lock().clone(), owner, parent, status, kind, ready))
    }

    fn get_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
    ) -> Result<crate::board::BoardRow, TasksError> {
        self.got.lock().push((caller.clone(), id.clone()));
        self.rows
            .lock()
            .iter()
            .find(|row| row.task.id == *id)
            .cloned()
            .ok_or_else(|| TasksError::NoSuchTask { id: id.as_str().to_owned() })
    }

    fn update_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        patch: TaskPatch,
    ) -> Result<Task, TasksError> {
        self.updated.lock().push((caller.clone(), id.clone(), patch));
        self.update_result
            .lock()
            .clone()
            .unwrap_or_else(|| Err(TasksError::NoSuchTask { id: id.as_str().to_owned() }))
    }

    fn delete_task(
        &self,
        caller: &SessionSlot,
        id: &TaskId,
        _version: u64,
    ) -> Result<RemovedTaskTree, TasksError> {
        self.deleted.lock().push((caller.clone(), id.clone()));
        self.delete_result
            .lock()
            .clone()
            .unwrap_or_else(|| Err(TasksError::NoSuchTask { id: id.as_str().to_owned() }))
    }
}

/// Owner scoping and list filtering over a real `Workspace` (the mock
/// above can't exercise `caller_context`).
#[cfg(test)]
mod prod_facade_tests {
    use super::*;
    use crate::ThreadEntry;
    use forge_primitives::ThreadLiveness;
    use forge_primitives::tasks::Waiting;

    fn thread_entry(project: &str, label: &str) -> ThreadEntry {
        ThreadEntry {
            label: label.to_owned(),
            charter: "review".to_owned(),
            slot: SessionSlot::thread("TestOrg", project, label),
            session_id: None,
            spawn_nonce: crate::threads::test_spawn_nonce(),
            status: ThreadLiveness::Running,
            spawned_at: SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator("TestOrg", project),
            needs_tag: false,
            is_git_repo_at_spawn: false,
            cwd: None,
            diagnostic: None,
            kick: None,
        }
    }

    fn seeded_task(id: &str, subject: &str) -> Task {
        Task {
            id: TaskId::from(id),
            project_name: "myproj".to_owned(),
            subject: subject.to_owned(),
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
            created_at: SystemTime::UNIX_EPOCH,
            updated_at: SystemTime::UNIX_EPOCH,
        }
    }

    fn draft(subject: &str, owner: Option<&str>, parent: Option<&str>) -> TaskDraft {
        TaskDraft {
            subject: subject.to_owned(),
            active_form: None,
            detail: None,
            status: None,
            owner: owner.map(str::to_owned),
            parent: parent.map(str::to_owned),
            estimate: None,
            kind: None,
            cadence: None,
            rank: None,
            verify: None,
            reserved: None,
            links: Vec::new(),
            // A claim the stub verifier accepts: the gate's own refusals
            // have their own tests, and every other row here is about a
            // different rule.
            evidence: Some(evidence_draft(Some("test-commit"), None)),
        }
    }

    /// An `EvidenceDraft` with the stated commit and orchestrator quote and
    /// every other field empty.
    fn evidence_draft(commit: Option<&str>, orchestrator_verified: Option<&str>) -> EvidenceDraft {
        EvidenceDraft {
            commit: commit.map(str::to_owned),
            repo: None,
            path: None,
            orchestrator_verified: orchestrator_verified.map(str::to_owned),
            excerpt: None,
        }
    }

    /// A wait on the person as a seeded row carries it.
    fn user_wait(detail: &str) -> Waiting {
        Waiting {
            kind: Some(WaitingKind::User),
            detail: Some(detail.to_owned()),
            question: None,
            on: Vec::new(),
            verification: false,
            parked: false,
            replan: false,
            since: Some(SystemTime::UNIX_EPOCH),
            raised_at: None,
            due: None,
            acknowledged_at: None,
            snoozed: None,
            expired_at: None,
        }
    }

    fn fixture() -> (Arc<Workspace>, Arc<dyn TasksFacade>, SessionSlot, SessionSlot) {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("myproj", "/tmp/b2-myproj");
        ws.seed_test_project("otherproj", "/tmp/b2-otherproj");
        let key =
            ws.list_projects().into_iter().find(|v| v.name == "myproj").expect("seeded view").key;
        ws.record_connected_session("/tmp/b2-myproj", "orchestrator-uuid", None);
        ws.insert_live_thread(&key, thread_entry("myproj", "reviewer"));
        let facade = ProdTasksFacade::from_arc(&ws);
        (
            ws,
            facade,
            SessionSlot::orchestrator("TestOrg", "myproj"),
            SessionSlot::thread("TestOrg", "myproj", "reviewer"),
        )
    }

    /// The completion's repository crosses the write seam: a stated
    /// absolute path lands on the row, and a blank one reads as no scope
    /// at all, which is the project-root default.
    ///
    /// Mutant: map `repo` to `None` in `EvidenceDraft::to_evidence` - the
    /// stated path never reaches the row and the gate silently falls back
    /// to the project root, which this test catches.
    #[test]
    fn a_stated_evidence_repo_lands_on_the_row() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let row = facade
            .create_task(&orchestrator, draft("port row", None, None))
            .expect("orchestrator creates");
        let repo = "/Users/you/Projects/example-repo";
        facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch {
                    evidence: Some(EvidenceDraft {
                        repo: Some(repo.to_owned()),
                        ..evidence_draft(Some("df654b7a"), None)
                    }),
                    ..TaskPatch::default()
                },
            )
            .expect("the stated scope lands");
        let stored = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        let evidence = stored.evidence.expect("the claim rides the row");
        assert_eq!(evidence.repo.as_deref(), Some(repo), "the stated repository lands");
        assert_eq!(evidence.verified_repo, None, "a stated claim arrives unchecked");

        facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch {
                    evidence: Some(EvidenceDraft {
                        repo: Some("   ".to_owned()),
                        ..evidence_draft(Some("df654b7a"), None)
                    }),
                    ..TaskPatch::default()
                },
            )
            .expect("a blank scope lands as no scope");
        let stored = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        assert_eq!(
            stored.evidence.and_then(|evidence| evidence.repo),
            None,
            "blank words read as the project-root default",
        );
    }

    /// **A write that names no field is refused, not landed.** `id` and
    /// `version` alone move nothing; landing them bumps the version and
    /// answers with the unchanged row, so a caller whose payload lost its
    /// fields reads success and believes it wrote (measured 2026-12-01:
    /// 11 no-field writes landed in one thread's transcript; the other
    /// emitted 16, of which 15 landed and one was refused stale, in runs
    /// up to 12). The refusal is loud, and the row stays exactly where the
    /// caller read it.
    #[test]
    fn an_update_that_names_no_field_is_refused_and_moves_nothing() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let row = facade
            .create_task(&orchestrator, draft("untouched", None, None))
            .expect("orchestrator creates");
        let refused = facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch { version: Some(row.version), ..TaskPatch::default() },
            )
            .expect_err("a write that moves nothing is refused");
        let TasksError::Refused(said) = &refused else {
            panic!("the refusal is the caller-facing one: {refused:?}");
        };
        assert!(said.contains("names the field it moves"), "the rule is stated: {said}");
        for field in [
            "`subject`",
            "`active_form`",
            "`detail`",
            "`status`",
            "`owner`",
            "`parent`",
            "`rank`",
            "`verify`",
            "`parked`",
            "`links_add` (with a target)",
            "`links_remove` (by exact target)",
            "`evidence`",
            "`estimate`",
            "`due` with `default`",
        ] {
            assert!(
                said.contains(field),
                "the refusal names {field}, so deleting the list fails here: {said}",
            );
        }
        let stored = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        assert_eq!(stored, row, "a refused no-op leaves the whole row as it was read");
    }

    /// **The deadline pair arrives whole.** `due` alone and `default`
    /// alone are each refused by name, and neither touches the row.
    /// Deleting either `moves_nothing` clause does not let the half-write
    /// land: `moves_nothing` is an AND of `.is_none()` checks, so with
    /// one clause gone the remaining checks stay true and the generic
    /// no-field refusal fires first. This test still catches that,
    /// because it asserts the deadline-pair sentence rather than just an
    /// error; deleting the pair's own refusal would let the half-write
    /// land and fails here too.
    #[test]
    fn a_deadline_states_its_due_and_its_default_together() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let row = facade
            .create_task(&orchestrator, draft("timed", None, None))
            .expect("orchestrator creates");

        let due_only = facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch {
                    due: Some("1h".to_owned()),
                    version: Some(row.version),
                    ..TaskPatch::default()
                },
            )
            .expect_err("a due without its default is refused");
        assert_eq!(
            due_only,
            TasksError::Refused(
                "a deadline names its default-if-ignored: escalate, expire or reask".to_owned()
            ),
            "the refusal names the half the caller is missing",
        );

        let default_only = facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch {
                    default: Some(DefaultIfIgnored::Reask),
                    version: Some(row.version),
                    ..TaskPatch::default()
                },
            )
            .expect_err("a default without its due is refused");
        assert_eq!(
            default_only,
            TasksError::Refused("a default-if-ignored needs the `due` it runs at".to_owned()),
            "the refusal names the half the caller is missing",
        );

        let stored = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        assert_eq!(stored, row, "neither half-write moves the row");
    }

    /// **Every movable field passes the guard and lands on the row.**
    /// `moves_nothing` is a chain of fifteen negated clauses, and a typo
    /// in one either refuses a field the caller stated or lets an empty
    /// write through. The table has 14 cases for 15 fields because `due`
    /// and `default` arrive as one deadline and each half alone is
    /// refused by its own rule, so they share the case that must land;
    /// their two refusals have their own test. Each case runs through the
    /// production seam: the write must not be refused, it must bump the
    /// version once, and the stored row must show the change the field
    /// names.
    #[test]
    fn every_movable_field_is_accepted_and_applied() {
        type Prepare = Box<dyn Fn(&Arc<dyn TasksFacade>, &SessionSlot, &Task) -> TaskPatch>;
        type Check = Box<dyn Fn(&Task)>;
        let cases: Vec<(&'static str, Prepare, Check)> = vec![
            (
                "subject",
                Box::new(|_facade, _orchestrator, row| TaskPatch {
                    subject: Some("after".to_owned()),
                    version: Some(row.version),
                    ..TaskPatch::default()
                }),
                Box::new(|task| assert_eq!(task.subject, "after")),
            ),
            (
                "active_form",
                Box::new(|_facade, _orchestrator, row| TaskPatch {
                    active_form: Some("moving the row".to_owned()),
                    version: Some(row.version),
                    ..TaskPatch::default()
                }),
                Box::new(|task| assert_eq!(task.active_form.as_deref(), Some("moving the row"))),
            ),
            (
                "detail",
                Box::new(|_facade, _orchestrator, row| TaskPatch {
                    detail: Some("why it moves".to_owned()),
                    version: Some(row.version),
                    ..TaskPatch::default()
                }),
                Box::new(|task| assert_eq!(task.detail.as_deref(), Some("why it moves"))),
            ),
            (
                "status",
                Box::new(|_facade, _orchestrator, row| TaskPatch {
                    status: Some(TaskStatus::InProgress),
                    version: Some(row.version),
                    ..TaskPatch::default()
                }),
                Box::new(|task| assert_eq!(task.status, TaskStatus::InProgress)),
            ),
            (
                "owner",
                Box::new(|_facade, _orchestrator, row| TaskPatch {
                    owner: Some("orchestrator".to_owned()),
                    version: Some(row.version),
                    ..TaskPatch::default()
                }),
                Box::new(|task| {
                    assert_eq!(task.owner.as_ref().map(SessionSlot::label), Some("orchestrator"));
                }),
            ),
            (
                "parent",
                Box::new(|_facade, _orchestrator, row| TaskPatch {
                    // A parent that names no row is kept as the stated
                    // words: a child may point at a row that is gone.
                    parent: Some("gone-parent".to_owned()),
                    version: Some(row.version),
                    ..TaskPatch::default()
                }),
                Box::new(|task| {
                    assert_eq!(task.parent.as_ref().map(TaskId::as_str), Some("gone-parent"));
                }),
            ),
            (
                "estimate",
                Box::new(|_facade, _orchestrator, row| TaskPatch {
                    estimate: Some("2h".to_owned()),
                    version: Some(row.version),
                    ..TaskPatch::default()
                }),
                Box::new(|task| {
                    assert_eq!(task.estimate.as_ref().map(|e| e.words.as_str()), Some("2h"));
                }),
            ),
            (
                "rank",
                Box::new(|_facade, _orchestrator, row| TaskPatch {
                    rank: Some(3),
                    version: Some(row.version),
                    ..TaskPatch::default()
                }),
                Box::new(|task| assert_eq!(task.rank, Some(3))),
            ),
            (
                "verify",
                Box::new(|_facade, _orchestrator, row| TaskPatch {
                    verify: Some(Verify::User),
                    version: Some(row.version),
                    ..TaskPatch::default()
                }),
                Box::new(|task| assert_eq!(task.verify, Some(Verify::User))),
            ),
            (
                "parked",
                Box::new(|facade, orchestrator, row| {
                    let owned = facade
                        .update_task(
                            orchestrator,
                            &row.id,
                            TaskPatch {
                                owner: Some("orchestrator".to_owned()),
                                version: Some(row.version),
                                ..TaskPatch::default()
                            },
                        )
                        .expect("the orchestrator owns the row before parking its wait");
                    let waited = facade
                        .wait_task(
                            orchestrator,
                            &row.id,
                            WaitingKind::Resource,
                            Some("a runner".to_owned()),
                            None,
                            &[],
                            None,
                            owned.version,
                        )
                        .expect("the row waits before it is parked");
                    TaskPatch {
                        parked: Some(true),
                        version: Some(waited.version),
                        ..TaskPatch::default()
                    }
                }),
                Box::new(|task| {
                    assert_eq!(
                        task.waiting_on.as_ref().map(|wait| wait.parked),
                        Some(true),
                        "the park lands on the wait it defers",
                    );
                }),
            ),
            (
                "links_add",
                Box::new(|_facade, _orchestrator, row| TaskPatch {
                    links_add: vec![TaskLinkDraft {
                        kind: None,
                        label: None,
                        target: "docs/x.md".to_owned(),
                    }],
                    version: Some(row.version),
                    ..TaskPatch::default()
                }),
                Box::new(|task| {
                    assert!(
                        task.links.iter().any(|link| link.target == "docs/x.md"),
                        "the stated link lands",
                    );
                }),
            ),
            (
                "links_remove",
                Box::new(|facade, orchestrator, row| {
                    let linked = facade
                        .update_task(
                            orchestrator,
                            &row.id,
                            TaskPatch {
                                links_add: vec![TaskLinkDraft {
                                    kind: None,
                                    label: None,
                                    target: "docs/x.md".to_owned(),
                                }],
                                version: Some(row.version),
                                ..TaskPatch::default()
                            },
                        )
                        .expect("seed the link the remove names");
                    TaskPatch {
                        links_remove: vec!["docs/x.md".to_owned()],
                        version: Some(linked.version),
                        ..TaskPatch::default()
                    }
                }),
                Box::new(|task| assert!(task.links.is_empty(), "the stated target is removed")),
            ),
            (
                "evidence",
                Box::new(|_facade, _orchestrator, row| TaskPatch {
                    evidence: Some(EvidenceDraft {
                        excerpt: Some("the gate's sample".to_owned()),
                        ..evidence_draft(Some("df654b7a"), None)
                    }),
                    version: Some(row.version),
                    ..TaskPatch::default()
                }),
                Box::new(|task| {
                    let evidence = task.evidence.as_ref().expect("the claim rides the row");
                    assert_eq!(evidence.commit.as_deref(), Some("df654b7a"));
                    assert_eq!(evidence.excerpt.as_deref(), Some("the gate's sample"));
                }),
            ),
            (
                "due/default",
                Box::new(|facade, orchestrator, row| {
                    let owned = facade
                        .update_task(
                            orchestrator,
                            &row.id,
                            TaskPatch {
                                owner: Some("orchestrator".to_owned()),
                                version: Some(row.version),
                                ..TaskPatch::default()
                            },
                        )
                        .expect("the orchestrator owns the row before it waits");
                    // A deadline rides only a wait on the person, and a
                    // bare user wait is refused: the ask is what makes it.
                    let waited = facade
                        .wait_task(
                            orchestrator,
                            &row.id,
                            WaitingKind::User,
                            None,
                            None,
                            &[],
                            Some(decision_ask("Which way?", &["this", "that"])),
                            owned.version,
                        )
                        .expect("the row waits on the person before it takes a deadline");
                    TaskPatch {
                        due: Some("1h".to_owned()),
                        default: Some(DefaultIfIgnored::Reask),
                        version: Some(waited.version),
                        ..TaskPatch::default()
                    }
                }),
                Box::new(|task| {
                    let due = task.waiting_on.as_ref().and_then(|wait| wait.due.as_ref());
                    assert_eq!(
                        due.map(|deadline| deadline.default),
                        Some(DefaultIfIgnored::Reask),
                        "the deadline and its named default land on the wait",
                    );
                    let at = due.map(|deadline| deadline.at).expect("the deadline is stamped");
                    let now = SystemTime::now();
                    let low = now + std::time::Duration::from_secs(3300);
                    let high = now + std::time::Duration::from_secs(3900);
                    assert!(
                        at >= low && at <= high,
                        "the stated hour is the deadline's own time: {at:?}",
                    );
                }),
            ),
        ];

        for (field, prepare, check) in cases {
            let (ws, facade, orchestrator, _thread) = fixture();
            let row = facade
                .create_task(&orchestrator, draft("before", None, None))
                .expect("orchestrator creates");
            let patch = prepare(&facade, &orchestrator, &row);
            let expected_version = patch.version.expect("every case names the version it read");
            let updated = facade.update_task(&orchestrator, &row.id, patch).unwrap_or_else(|err| {
                panic!("{field}: the guard must accept a stated `{field}`: {err:?}")
            });
            assert_eq!(updated.version, expected_version + 1, "{field}: the write landed");
            let stored = ws
                .tasks_for_project("myproj")
                .into_iter()
                .find(|task| task.id == row.id)
                .expect("the row is stored");
            assert_eq!(stored, updated, "{field}: the store holds what the write returned");
            check(&stored);
        }
    }

    /// The descriptions say the user gate and the decision wait are the
    /// orchestrator's; both doors enforce it rather than only saying so.
    #[test]
    fn a_thread_cannot_mint_a_gate_or_raise_a_decision() {
        let (_ws, facade, orchestrator, thread) = fixture();
        let refused = facade
            .create_task(
                &thread,
                TaskDraft { verify: Some(Verify::User), ..draft("gated", None, None) },
            )
            .expect_err("a thread does not mint a user gate");
        assert!(
            matches!(&refused, TasksError::Refused(said) if said.contains("only the project orchestrator")),
            "the refusal says whose door it is: {refused:?}",
        );

        let row = facade
            .create_task(&orchestrator, draft("plain", Some("reviewer"), None))
            .expect("the orchestrator creates the row");
        let refused = facade
            .update_task(
                &thread,
                &row.id,
                TaskPatch { verify: Some(Verify::User), ..TaskPatch::default() },
            )
            .expect_err("an update is not the thread's way in either");
        assert!(
            matches!(&refused, TasksError::Refused(said) if said.contains("only the project orchestrator")),
            "the update door says whose it is: {refused:?}",
        );

        let refused = facade
            .wait_task(
                &thread,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &["this", "that"])),
                row.version,
            )
            .expect_err("a thread does not raise a decision on the user");
        assert!(
            matches!(&refused, TasksError::Refused(said) if said.contains("only the project orchestrator")),
            "the wait door says whose it is: {refused:?}",
        );
    }

    /// **The orchestrator may mint a user ask on a thread's row.** The row
    /// stays the thread's, and the thread is the seat that asks the person
    /// directly once the waiting period passes.
    #[test]
    fn the_orchestrator_mints_a_user_ask_on_a_threads_row() {
        let (ws, facade, orchestrator, thread) = fixture();
        let row = facade
            .create_task(&orchestrator, draft("the thread's ask", Some("reviewer"), None))
            .expect("the orchestrator creates the thread's row");
        let asked = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &["this", "that"])),
                row.version,
            )
            .expect("the orchestrator may put a user ask on a thread's row");
        assert_eq!(
            asked.owner.as_ref(),
            Some(&thread),
            "the row stays the thread's: {:?}",
            asked.owner,
        );
        assert_eq!(asked.status, TaskStatus::Waiting, "the row waits on the person");
        let wait = asked.waiting_on.as_ref().expect("the wait");
        assert_eq!(wait.kind, Some(WaitingKind::User), "it is a wait on the person");
        assert!(
            wait.due.as_ref().is_some_and(|due| due.default == DefaultIfIgnored::Escalate),
            "the ask is minted with its waiting period: {:?}",
            wait.due,
        );
        assert_eq!(
            asked.request.as_ref().map(|request| request.kind),
            Some(AskKind::Decision),
            "the decision ask rides the row",
        );
        let stored = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        assert_eq!(stored.owner.as_ref(), Some(&thread), "the stored row keeps the thread");
        assert_eq!(stored.status, TaskStatus::Waiting, "the stored row is waiting");
    }

    /// **An unowned row is refused a user ask until the orchestrator takes
    /// it.** The user-wait exception covers an owned row in its project, not
    /// a row nobody holds.
    #[test]
    fn the_orchestrator_does_not_wait_an_unowned_row_on_the_user() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let row = facade.create_task(&orchestrator, draft("unowned", None, None)).expect("create");
        let before = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        let refused = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &["this", "that"])),
                row.version,
            )
            .expect_err("an unowned row is refused a user ask");
        assert_eq!(
            refused,
            TasksError::Refused(MoveError::NotOwner.to_string()),
            "the refusal is the engine's ownership sentence",
        );
        let after = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        assert_eq!(after, before, "the refusal moved nothing");
    }

    /// **An orchestrator wait is a thread's block on its orchestrator.** The
    /// orchestrator cannot park a row on itself, and the kind names no row and carries no timer.
    #[test]
    fn an_orchestrator_wait_is_the_threads_and_carries_no_row_or_timer() {
        let (_ws, facade, orchestrator, thread) = fixture();

        let own = facade
            .create_task(&orchestrator, draft("the orchestrator's own", None, None))
            .expect("create");
        let refused = facade
            .wait_task(
                &orchestrator,
                &own.id,
                WaitingKind::Orchestrator,
                None,
                Some("should I?".to_owned()),
                &[],
                None,
                own.version,
            )
            .expect_err("a orchestrator does not wait on itself");
        assert!(
            matches!(&refused, TasksError::Refused(said) if said.contains("an orchestrator cannot wait on itself")),
            "the refusal says whose block an orchestrator wait is: {refused:?}",
        );

        let row = facade
            .create_task(&orchestrator, draft("the thread's", Some("reviewer"), None))
            .expect("create");
        let version = row.version;
        let refused = facade
            .wait_task(
                &thread,
                &row.id,
                WaitingKind::Orchestrator,
                None,
                Some("should I?".to_owned()),
                std::slice::from_ref(&own.id),
                None,
                version,
            )
            .expect_err("an orchestrator wait names no blockers");
        assert_eq!(
            refused,
            TasksError::Refused(crate::tasks::blockers_need_a_dependency(
                WaitingKind::Orchestrator
            )),
            "the refusal is the one sentence naming the kind: {refused:?}",
        );

        let refused = facade
            .wait_task(
                &thread,
                &row.id,
                WaitingKind::Orchestrator,
                None,
                Some("should I?".to_owned()),
                &[],
                Some(decision_ask("should I?", &["yes"])),
                version,
            )
            .expect_err("an orchestrator wait carries no timer");
        assert!(
            matches!(&refused, TasksError::Refused(said) if said.contains("not a timer's")),
            "the refusal separates the orchestrator from a deadline: {refused:?}",
        );

        let waited = facade
            .wait_task(
                &thread,
                &row.id,
                WaitingKind::Orchestrator,
                None,
                Some("ship it?".to_owned()),
                &[],
                None,
                version,
            )
            .expect("a thread parks its block on the orchestrator");
        let wait = waited.waiting_on.as_ref().expect("the wait");
        assert_eq!(wait.kind, Some(WaitingKind::Orchestrator), "the kind is the orchestrator's");
        assert_eq!(wait.question.as_deref(), Some("ship it?"), "and the ask rides as data");
    }

    /// **A wait on the person takes the timer pair whole.** The deadline
    /// lands on the stored wait, and the pair rule is unchanged: either
    /// half alone is refused and moves nothing.
    #[test]
    fn a_user_wait_takes_the_timer_pair_and_refuses_half_of_it() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let row = facade
            .create_task(&orchestrator, draft("the orchestrator's ask", Some("orchestrator"), None))
            .expect("create");
        let stored = |id: &TaskId| {
            ws.tasks_for_project("myproj")
                .into_iter()
                .find(|task| task.id == *id)
                .expect("the row is stored")
        };
        let ask = |due: Option<&str>, default: Option<DefaultIfIgnored>| AskDraft {
            due: due.map(str::to_owned),
            default,
            ..decision_ask("Which way?", &["this", "that"])
        };

        let before = stored(&row.id);
        let refused = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(ask(Some("2h"), None)),
                before.version,
            )
            .expect_err("a deadline names its default");
        assert_eq!(
            refused,
            TasksError::Refused(
                "a deadline names its default-if-ignored: escalate, expire or reask".to_owned()
            ),
            "the pair rule is unchanged",
        );
        assert_eq!(stored(&row.id), before, "and the malformed pair moved nothing");

        let refused = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(ask(None, Some(DefaultIfIgnored::Reask))),
                before.version,
            )
            .expect_err("a default names the deadline it runs at");
        assert_eq!(
            refused,
            TasksError::Refused("a default-if-ignored needs the `due` it runs at".to_owned()),
            "and the other half of the pair too",
        );
        assert_eq!(stored(&row.id), before, "and the other half moved nothing");

        let started = SystemTime::now();
        let waited = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(ask(Some("2h"), Some(DefaultIfIgnored::Reask))),
                before.version,
            )
            .expect("a wait on the person takes the pair");
        let elapsed_at = SystemTime::now();
        let wait = waited.waiting_on.as_ref().expect("the wait");
        assert_eq!(wait.kind, Some(WaitingKind::User), "it is still a wait on the person");
        let due = wait.due.as_ref().expect("the deadline lands");
        assert_eq!(due.default, DefaultIfIgnored::Reask, "with the stated default");
        assert!(due.ran_at.is_none(), "and no default has run yet");
        let two_hours = std::time::Duration::from_secs(7_200);
        assert!(
            due.at >= started + two_hours && due.at <= elapsed_at + two_hours,
            "the stated two hours is the deadline's own time: {:?}",
            due.at,
        );
    }

    /// **An ask that arrives without its question names the drop.** The
    /// refusal a orchestrator read five times on 2026-11-29 said only that an ask
    /// needs a question, though the call carried one: the field never
    /// reached the server. The sentence now states what arrived and the
    /// catalogue case, so a caller can tell a missing argument from a lost
    /// one and act on the right one.
    #[test]
    fn an_ask_that_arrives_without_its_question_names_the_drop() {
        let (_ws, facade, orchestrator, _thread) = fixture();
        let row = facade
            .create_task(&orchestrator, draft("the ask", Some("orchestrator"), None))
            .expect("create");
        let refused = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("   ", &["this", "that"])),
                row.version,
            )
            .expect_err("an ask with no question is refused");
        let TasksError::Refused(said) = &refused else {
            panic!("the refusal is the caller-facing one: {refused:?}");
        };
        for clause in [
            "this call arrived with a missing or blank `question`",
            "state the ask in one sentence",
            "If this session's catalogue does not offer `question` at all",
            "resends the tool list its transcript recorded",
            "have the user restart the session",
        ] {
            assert!(said.contains(clause), "the refusal owes {clause:?}: {said}");
        }

        // A blank question is the other shape the same refusal covers, and
        // the sentence says so rather than reading as "you sent nothing".
        let blank = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("", &["this", "that"])),
                row.version,
            )
            .expect_err("a blank question is refused the same way");
        assert!(matches!(&blank, TasksError::Refused(said) if said.contains("missing or blank")));
    }

    /// **A deadline rides only an unparked wait on the person.** The drive
    /// runs a wait's named default on a wait on the person whose row stays
    /// waiting, and a parked user ask keeps the due it holds rather than
    /// taking a new one, so a timer an update planted on any other kind, on
    /// a parked wait, on a row holding no wait, or on a legacy wait naming
    /// no kind would read as a live deadline that never fires. The write
    /// door refuses each by name and moves nothing; an unpark-plus-timer
    /// write lands, a look takes one, and the pair rule is unchanged.
    ///
    /// Mutant: drop the kind gate in `update_task` - the orchestrator, dependency,
    /// resource, legacy-kind and parked waits each take a deadline the
    /// drive never runs, and the refusals below never fire.
    #[test]
    fn a_timer_lands_only_on_a_wait_on_the_person() {
        let (ws, facade, orchestrator, thread) = fixture();
        let stored = |id: &TaskId| {
            ws.tasks_for_project("myproj")
                .into_iter()
                .find(|task| task.id == *id)
                .expect("the row is stored")
        };
        let blocker =
            facade.create_task(&orchestrator, draft("the blocker", None, None)).expect("create");
        let row = facade
            .create_task(&orchestrator, draft("the thread's", Some("reviewer"), None))
            .expect("create");
        let timer = || TaskPatch {
            due: Some("2h".to_owned()),
            default: Some(DefaultIfIgnored::Escalate),
            ..TaskPatch::default()
        };

        let before = stored(&blocker.id);
        let refused = facade
            .update_task(
                &orchestrator,
                &blocker.id,
                TaskPatch { version: Some(blocker.version), ..timer() },
            )
            .expect_err("a row that is not waiting has no wait to time");
        assert_eq!(
            refused,
            TasksError::Refused(
                "a `due` and `default` ride a wait on the person, and this row holds no \
                 wait: no deadline would run"
                    .to_owned()
            ),
            "the refusal says what a deadline rides",
        );
        assert_eq!(stored(&blocker.id), before, "and the refusal moved nothing");

        let orchestrator_wait = facade
            .wait_task(
                &thread,
                &row.id,
                WaitingKind::Orchestrator,
                None,
                Some("ship it?".to_owned()),
                &[],
                None,
                row.version,
            )
            .expect("the thread blocks on its orchestrator");
        let before = stored(&row.id);
        let refused = facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch { version: Some(orchestrator_wait.version), ..timer() },
            )
            .expect_err("an orchestrator wait carries no timer");
        assert_eq!(
            refused,
            TasksError::Refused(ORCHESTRATOR_WAIT_TIMER_REFUSAL.to_owned()),
            "the update door states the wait door's sentence",
        );
        assert_eq!(stored(&row.id), before, "and the refusal moved nothing");

        let dependency = facade
            .wait_task(
                &thread,
                &row.id,
                WaitingKind::Dependency,
                None,
                None,
                std::slice::from_ref(&blocker.id),
                None,
                orchestrator_wait.version,
            )
            .expect("the thread waits on the blocker");
        let before = stored(&row.id);
        let refused = facade
            .update_task(
                &thread,
                &row.id,
                TaskPatch { version: Some(dependency.version), ..timer() },
            )
            .expect_err("a dependency wait carries no timer");
        assert_eq!(
            refused,
            TasksError::Refused(
                "a dependency wait carries no `due` or `default`: the tasks it names end it, \
                 not a timer"
                    .to_owned()
            ),
            "a dependency wait is ended by the task or tasks it names, not a timer",
        );
        assert_eq!(stored(&row.id), before, "and the refusal moved nothing");

        let resource = facade
            .wait_task(
                &thread,
                &row.id,
                WaitingKind::Resource,
                Some("a runner".to_owned()),
                None,
                &[],
                None,
                dependency.version,
            )
            .expect("the thread waits on the runner");
        let before = stored(&row.id);
        let refused = facade
            .update_task(&thread, &row.id, TaskPatch { version: Some(resource.version), ..timer() })
            .expect_err("a resource wait carries no timer");
        assert_eq!(
            refused,
            TasksError::Refused(
                "a resource wait carries no `due` or `default`: what it waits on ends it, \
                 not a timer"
                    .to_owned()
            ),
            "a resource wait is ended by what it waits on, not a timer",
        );
        assert_eq!(stored(&row.id), before, "and the refusal moved nothing");

        // The pair rule is the pair's own and runs before the kind gate.
        let refused = facade
            .update_task(
                &thread,
                &row.id,
                TaskPatch {
                    due: Some("2h".to_owned()),
                    version: Some(resource.version),
                    ..TaskPatch::default()
                },
            )
            .expect_err("a deadline names its default");
        assert_eq!(
            refused,
            TasksError::Refused(
                "a deadline names its default-if-ignored: escalate, expire or reask".to_owned()
            ),
            "the pair rule is unchanged",
        );
        assert_eq!(stored(&row.id), before, "and the malformed pair moved nothing");
        let refused = facade
            .update_task(
                &thread,
                &row.id,
                TaskPatch {
                    default: Some(DefaultIfIgnored::Reask),
                    version: Some(resource.version),
                    ..TaskPatch::default()
                },
            )
            .expect_err("a default names the deadline it runs at");
        assert_eq!(
            refused,
            TasksError::Refused("a default-if-ignored needs the `due` it runs at".to_owned()),
            "and the other half of the pair too",
        );
        assert_eq!(stored(&row.id), before, "and the other half moved nothing");

        let slack = std::time::Duration::from_secs(5);

        // A wait stored before kinds existed names none, and the drive
        // times no wait it cannot see is on the person.
        let legacy = facade
            .create_task(&orchestrator, draft("stored before kinds", None, None))
            .expect("create");
        ws.update_task("myproj", &legacy.id, By::System, |task| {
            task.status = TaskStatus::Waiting;
            task.waiting_on = Some(Waiting {
                kind: None,
                detail: Some("stored before kinds".to_owned()),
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
        })
        .expect("seed the legacy wait")
        .expect("the row is there");
        let before = stored(&legacy.id);
        let refused = facade
            .update_task(
                &orchestrator,
                &legacy.id,
                TaskPatch { version: Some(before.version), ..timer() },
            )
            .expect_err("a wait naming no kind is not one the drive times");
        assert_eq!(
            refused,
            TasksError::Refused(
                "a `due` and `default` ride a wait on the person, and this row's wait names \
                 no kind: no deadline would run"
                    .to_owned()
            ),
            "the refusal names the missing kind",
        );
        assert_eq!(stored(&legacy.id), before, "and the refusal moved nothing");

        // A wait on the person takes both, and the deadline lands. The
        // user wait is pre-minted with an escalate deadline, so the write
        // is proved by the default it states and the instant it stamps.
        let own = facade
            .create_task(
                &orchestrator,
                draft("the orchestrator's own ask", Some("orchestrator"), None),
            )
            .expect("create");
        let asked = facade
            .wait_task(
                &orchestrator,
                &own.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &["this", "that"])),
                own.version,
            )
            .expect("the orchestrator asks the person");
        let before = SystemTime::now();
        let accepted = facade
            .update_task(
                &orchestrator,
                &own.id,
                TaskPatch {
                    due: Some("2h".to_owned()),
                    default: Some(DefaultIfIgnored::Reask),
                    version: Some(asked.version),
                    ..TaskPatch::default()
                },
            )
            .expect("a wait on the person takes a deadline");
        let after = SystemTime::now();
        let wait = accepted.waiting_on.as_ref().expect("the wait");
        assert_eq!(wait.kind, Some(WaitingKind::User), "it is still a wait on the person");
        let due = wait.due.as_ref().expect("the deadline lands");
        assert_eq!(due.default, DefaultIfIgnored::Reask, "with the default the write stated");
        assert!(due.ran_at.is_none(), "and no default has run yet");
        assert!(
            due.at >= before + std::time::Duration::from_secs(7200) - slack
                && due.at <= after + std::time::Duration::from_secs(7200) + slack,
            "the stated two hours is the deadline's own time: {:?}",
            due.at,
        );

        // **A parked user ask keeps its minted due: the drive leaves it alone
        // within the waiting period and initiates past it; a parked look stays
        // exempt past its due and never runs a default; an unparked look's due
        // default still runs but never becomes a due-initiated direct ask and
        // keeps its own approve/send-back path; a snoozed look is not named in
        // the drive's nudge and no thread is nudged for it while its snooze
        // holds.** The write
        // that parks the wait may not also time it.
        let before = stored(&own.id);
        let refused = facade
            .update_task(
                &orchestrator,
                &own.id,
                TaskPatch {
                    parked: Some(true),
                    due: Some("3h".to_owned()),
                    default: Some(DefaultIfIgnored::Expire),
                    version: Some(accepted.version),
                    ..TaskPatch::default()
                },
            )
            .expect_err("a write that parks the wait cannot also time it");
        assert_eq!(
            refused,
            TasksError::Refused(
                "a write that leaves the wait parked, or parks it in the same write, takes no \
                 new `due` or `default`: a parked wait keeps the `due` it holds. Only the \
                 project orchestrator can state a fresh period: it sends `parked: false` with \
                 the new `due` and `default` in the same write, then parks again"
                    .to_owned()
            ),
            "the refusal names the park",
        );
        assert_eq!(stored(&own.id), before, "and the refusal moved nothing");

        // An already-parked wait refuses one the same way.
        let parked = facade
            .update_task(
                &orchestrator,
                &own.id,
                TaskPatch {
                    parked: Some(true),
                    version: Some(accepted.version),
                    ..TaskPatch::default()
                },
            )
            .expect("the orchestrator parks the wait");
        let before = stored(&own.id);
        let refused = facade
            .update_task(
                &orchestrator,
                &own.id,
                TaskPatch {
                    due: Some("3h".to_owned()),
                    default: Some(DefaultIfIgnored::Expire),
                    version: Some(parked.version),
                    ..TaskPatch::default()
                },
            )
            .expect_err("a parked wait takes no timer");
        assert_eq!(
            refused,
            TasksError::Refused(
                "a write that leaves the wait parked, or parks it in the same write, takes no \
                 new `due` or `default`: a parked wait keeps the `due` it holds. Only the \
                 project orchestrator can state a fresh period: it sends `parked: false` with \
                 the new `due` and `default` in the same write, then parks again"
                    .to_owned()
            ),
            "and an already-parked wait refuses it the same way",
        );
        assert_eq!(stored(&own.id), before, "and the refusal moved nothing");

        // **An unpark may state the deadline the freed wait will run.** The
        // parked row still holds its minted due; this write replaces it and
        // the drive will run the new one because the wait is no longer
        // parked.
        let before = SystemTime::now();
        let unparked = facade
            .update_task(
                &orchestrator,
                &own.id,
                TaskPatch {
                    parked: Some(false),
                    due: Some("1h".to_owned()),
                    default: Some(DefaultIfIgnored::Reask),
                    version: Some(parked.version),
                    ..TaskPatch::default()
                },
            )
            .expect("an unpark may state the deadline the freed wait will run");
        let after = SystemTime::now();
        let wait = unparked.waiting_on.as_ref().expect("the wait");
        assert!(!wait.parked, "the wait is unparked");
        // The write's echo is what confirms the unpark to its caller, so
        // the serialized record carries the flag, not only the Task.
        let echoed = crate::mcp::tasks::task_to_json(&unparked);
        assert_eq!(
            echoed["waiting"]["parked"], false,
            "the serialized echo says the wait is no longer parked: {echoed}",
        );
        let due = wait.due.as_ref().expect("the deadline lands");
        assert_eq!(due.default, DefaultIfIgnored::Reask, "with the default the write stated");
        assert!(due.ran_at.is_none(), "and no default has run yet");
        assert!(
            due.at >= before + std::time::Duration::from_secs(3600) - slack
                && due.at <= after + std::time::Duration::from_secs(3600) + slack,
            "the stated hour is the deadline's own time: {:?}",
            due.at,
        );

        // A look is a wait on the person with no ask: it takes a timer too.
        let look = facade
            .create_task(
                &orchestrator,
                TaskDraft {
                    status: Some(TaskStatus::Completed),
                    verify: Some(Verify::User),
                    ..draft("the look", None, None)
                },
            )
            .expect("the orchestrator's completion parks on the look");
        assert!(
            look.waiting_on.as_ref().is_some_and(|wait| wait.verification),
            "the row waits on the user's look",
        );
        let before = SystemTime::now();
        let look_timed = facade
            .update_task(
                &orchestrator,
                &look.id,
                TaskPatch {
                    due: Some("3h".to_owned()),
                    default: Some(DefaultIfIgnored::Reask),
                    version: Some(look.version),
                    ..TaskPatch::default()
                },
            )
            .expect("a look takes a deadline");
        let after = SystemTime::now();
        let due = look_timed
            .waiting_on
            .as_ref()
            .and_then(|wait| wait.due.as_ref())
            .expect("the deadline lands on the look");
        assert_eq!(due.default, DefaultIfIgnored::Reask, "with the default the write stated");
        assert!(due.ran_at.is_none(), "and no default has run yet");
        assert!(
            due.at >= before + std::time::Duration::from_secs(10800) - slack
                && due.at <= after + std::time::Duration::from_secs(10800) + slack,
            "the stated three hours is the look's own deadline time: {:?}",
            due.at,
        );
    }

    /// A non-dependency wait carrying `on` is refused before the ask path
    /// reaches the engine: a user wait with `ask` and `on` hears the one
    /// sentence naming its kind.
    #[test]
    fn a_non_dependency_wait_refuses_on() {
        let (_ws, facade, orchestrator, thread) = fixture();
        let row = facade
            .create_task(&orchestrator, draft("still the ux", None, None))
            .expect("orchestrator creates");
        let ask = AskDraft {
            kind: AskKind::Clarification,
            question: "Which way?".to_owned(),
            options: Vec::new(),
            class: None,
            due: None,
            default: None,
        };
        let refused = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                std::slice::from_ref(&row.id),
                Some(ask),
                row.version,
            )
            .expect_err("a user wait names no blockers");
        assert_eq!(
            refused,
            TasksError::Refused(crate::tasks::blockers_need_a_dependency(WaitingKind::User)),
            "the refusal is the engine's own sentence for the kind",
        );
        match &refused {
            TasksError::Refused(said) => assert_eq!(
                said,
                "a user wait names no blockers in `on`: only a dependency wait names rows it \
                 waits on",
                "the refusal carries the sentence the tool and engine use",
            ),
            other => panic!("the refusal is the caller-facing one: {other:?}"),
        }

        let thread_row = facade
            .create_task(&orchestrator, draft("the thread's ask", Some("reviewer"), None))
            .expect("orchestrator creates the thread's row");
        let ask = AskDraft {
            kind: AskKind::Clarification,
            question: "Which way?".to_owned(),
            options: Vec::new(),
            class: None,
            due: None,
            default: None,
        };
        let refused = facade
            .wait_task(
                &thread,
                &thread_row.id,
                WaitingKind::User,
                None,
                None,
                std::slice::from_ref(&thread_row.id),
                Some(ask),
                thread_row.version,
            )
            .expect_err("a thread's user ask carrying on is refused on `on` first");
        assert_eq!(
            refused,
            TasksError::Refused(crate::tasks::blockers_need_a_dependency(WaitingKind::User)),
            "the `on` refusal is checked before the ask-authority rule: {refused:?}",
        );
    }

    /// **A timer stated beside a move that ends the wait is refused, not
    /// dropped.** A `tasks__update` carrying `due`/`default` and a status
    /// that takes the row off `waiting` passed the kind gate, wrote the
    /// deadline and then lost the whole wait to the move, so the call
    /// succeeded with the deadline silently gone (995e6f05). The contract:
    /// a deadline rides a wait the row keeps, so a move that ends the wait
    /// refuses the pair by name. A `status: waiting` keeps the wait, and
    /// the timer lands.
    #[test]
    fn a_timer_beside_a_move_off_waiting_is_refused() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let stored = |id: &TaskId| {
            ws.tasks_for_project("myproj")
                .into_iter()
                .find(|task| task.id == *id)
                .expect("the row is stored")
        };
        let row = facade
            .create_task(&orchestrator, draft("the ask", Some("orchestrator"), None))
            .expect("create");
        let asked = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &["this", "that"])),
                row.version,
            )
            .expect("the orchestrator asks the person");
        let before = stored(&row.id);
        let refused = facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch {
                    status: Some(TaskStatus::InProgress),
                    due: Some("1h".to_owned()),
                    default: Some(DefaultIfIgnored::Expire),
                    version: Some(asked.version),
                    ..TaskPatch::default()
                },
            )
            .expect_err("a move that ends the wait cannot also time it");
        let TasksError::Refused(said) = &refused else {
            panic!("the refusal is the caller-facing one: {refused:?}");
        };
        for clause in [
            "ride a wait the write keeps",
            "state `status: \"waiting\"`",
            "replaces the wait",
            "State the timer in a write that keeps the wait",
            "drop the timer and move the row",
        ] {
            assert!(said.contains(clause), "the refusal owes {clause:?}: {said}");
        }
        assert_eq!(stored(&row.id), before, "the refusal moved nothing");

        // A move that leaves the row waiting keeps the wait, so the timer
        // lands; the contract refuses the ending move, not the timer.
        let timed = facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch {
                    status: Some(TaskStatus::Waiting),
                    due: Some("1h".to_owned()),
                    default: Some(DefaultIfIgnored::Reask),
                    version: Some(before.version),
                    ..TaskPatch::default()
                },
            )
            .expect("a move that keeps the wait takes the timer");
        let due = timed
            .waiting_on
            .as_ref()
            .and_then(|wait| wait.due.as_ref())
            .expect("the deadline lands on the kept wait");
        assert_eq!(due.default, DefaultIfIgnored::Reask, "with the default the write stated");
    }

    /// **A spent wait takes no timer.** `expire_ask` ends the row canceled
    /// and keeps its wait as the ask's record, and the drive runs a
    /// deadline only for a waiting row. A timer written onto that row used
    /// to pass every check - no status move, a user wait, unparked - and
    /// read as a live deadline that never runs. The rule keys on the
    /// status the patch states, not on the prior one, and a move back to
    /// waiting re-arms the wait with a fresh start instead of inheriting
    /// the spend.
    #[test]
    fn a_timer_on_a_spent_wait_is_refused() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let stored = |id: &TaskId| {
            ws.tasks_for_project("myproj")
                .into_iter()
                .find(|task| task.id == *id)
                .expect("the row is stored")
        };
        let row = facade
            .create_task(&orchestrator, draft("the ask", Some("orchestrator"), None))
            .expect("create");
        facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &["this", "that"])),
                row.version,
            )
            .expect("the orchestrator asks the person");
        // The person saw the ask and deferred it before it expired: both
        // markers must not ride the revive, or a revived ask stays quiet
        // and invisible on the board.
        ws.acknowledge_task("myproj", &row.id).expect("the person saw it");
        ws.snooze_task(
            "myproj",
            &row.id,
            forge_primitives::tasks::SnoozeUntil::At(
                SystemTime::now() + std::time::Duration::from_secs(3_600),
            ),
        )
        .expect("the person snoozed it");
        // The state `expire_ask` leaves: canceled, the wait kept with its
        // record and `expired_at` stamped.
        ws.expire_ask("myproj", &row.id, SystemTime::now(), "the ask expired")
            .expect("the ask expires");
        let spent = stored(&row.id);
        assert!(
            spent.status == TaskStatus::Canceled && spent.waiting_on.is_some(),
            "the seed is the spent ask: canceled with its wait kept",
        );
        let refused = facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch {
                    due: Some("1d".to_owned()),
                    default: Some(DefaultIfIgnored::Escalate),
                    version: Some(spent.version),
                    ..TaskPatch::default()
                },
            )
            .expect_err("a canceled row runs no deadline, so it takes none");
        let TasksError::Refused(said) = &refused else {
            panic!("the refusal is the caller-facing one: {refused:?}");
        };
        for clause in ["ride a wait the write keeps", "drop the timer and move the row"] {
            assert!(said.contains(clause), "the refusal owes {clause:?}: {said}");
        }
        assert_eq!(stored(&row.id), spent, "the refusal moved nothing");

        // Bringing the row back to waiting is the way to time the wait
        // again: the rule keys on the status the patch states, and the
        // move into `waiting` re-arms the wait it revives.
        let before = SystemTime::now();
        let revived = facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch {
                    status: Some(TaskStatus::Waiting),
                    due: Some("1d".to_owned()),
                    default: Some(DefaultIfIgnored::Escalate),
                    version: Some(spent.version),
                    ..TaskPatch::default()
                },
            )
            .expect("a row put back to waiting takes the timer");
        let wait = revived.waiting_on.as_ref().expect("the revived wait");
        let due = wait.due.as_ref().expect("the deadline lands on the revived wait");
        assert_eq!(due.default, DefaultIfIgnored::Escalate, "with the stated default");
        assert!(
            wait.expired_at.is_none(),
            "the revived wait is live: the spend does not ride it beside a fresh deadline",
        );
        assert!(
            wait.acknowledged_at.is_none(),
            "the person's acknowledgment does not ride the revived wait",
        );
        assert!(wait.snoozed.is_none(), "nor their snooze: a revived ask is not quiet");
        assert!(
            wait.since.is_some_and(|since| since >= before),
            "and its start is the revive, not the original ask: {:?} < {before:?}",
            wait.since,
        );

        // **A status-only revive states no timer, so a spent deadline does
        // not ride it.** The drive fires any waiting, unparked user wait
        // whose deadline passed, so a past `due` left on the revived wait
        // would re-decide the ask within one pass and undo the revive.
        let second = facade
            .create_task(&orchestrator, draft("the second ask", Some("orchestrator"), None))
            .expect("create");
        facade
            .wait_task(
                &orchestrator,
                &second.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &["this", "that"])),
                second.version,
            )
            .expect("the second ask lands");
        ws.expire_ask("myproj", &second.id, SystemTime::now(), "the ask expired")
            .expect("the second ask expires");
        let spent = stored(&second.id);
        assert!(
            spent.waiting_on.as_ref().and_then(|wait| wait.due.as_ref()).is_some(),
            "the seed keeps the fired deadline on the spent wait",
        );
        let revived = facade
            .update_task(
                &orchestrator,
                &second.id,
                TaskPatch {
                    status: Some(TaskStatus::Waiting),
                    version: Some(spent.version),
                    ..TaskPatch::default()
                },
            )
            .expect("a status-only revive lands");
        let wait = revived.waiting_on.as_ref().expect("the revived wait");
        assert!(
            wait.due.is_none(),
            "the fired deadline does not ride a revive that states no timer: {:?}",
            wait.due,
        );
        assert!(wait.expired_at.is_none(), "and the spend is cleared with it");
    }

    /// **A spent ask is not the same ask.** Re-raising the identical ask
    /// on a row whose wait expired used to keep the old start, so the
    /// drive's reask period counted the old ask's age. The wait the door
    /// mints here is fresh: its start is now and the spend does not ride
    /// it.
    #[test]
    fn a_re_raised_ask_after_expiry_starts_a_fresh_wait() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let row = facade
            .create_task(&orchestrator, draft("the ask", Some("orchestrator"), None))
            .expect("create");
        let ask = decision_ask("Which way?", &["this", "that"]);
        facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(ask.clone()),
                row.version,
            )
            .expect("the ask lands");
        ws.expire_ask("myproj", &row.id, SystemTime::now(), "the ask expired")
            .expect("the ask expires");
        let spent = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        let before = SystemTime::now();
        let raised = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(ask),
                spent.version,
            )
            .expect("the identical ask re-raises");
        let wait = raised.waiting_on.as_ref().expect("the re-raised wait");
        assert!(wait.expired_at.is_none(), "the re-raised wait is live");
        assert!(
            wait.since.is_some_and(|since| since >= before),
            "its start is the re-raise, not the expired ask: {:?} < {before:?}",
            wait.since,
        );
    }

    /// The orchestrator's verification is the orchestrator's to write, not only to move a
    /// completion with: a thread planting a quote would leave a later orchestrator
    /// move stamping the thread's words as its own, so both write doors
    /// refuse it.
    #[test]
    fn a_thread_cannot_write_a_orchestrator_verification() {
        let (ws, facade, orchestrator, thread) = fixture();
        let row = facade
            .create_task(&orchestrator, draft("plain", Some("reviewer"), None))
            .expect("orchestrator creates");

        let refused = facade
            .update_task(
                &thread,
                &row.id,
                TaskPatch {
                    evidence: Some(evidence_draft(None, Some("the port rows pass, trust me"))),
                    ..TaskPatch::default()
                },
            )
            .expect_err("an update is a write of the field");
        assert!(
            matches!(&refused, TasksError::Refused(said) if said.contains("only the project orchestrator")),
            "the update door refuses the quote: {refused:?}",
        );
        let stored = ws.tasks_for_project("myproj");
        assert!(
            stored
                .iter()
                .find(|task| task.id == row.id)
                .and_then(|task| task.evidence.as_ref())
                .and_then(|evidence| evidence.orchestrator_verified.as_ref())
                .is_none(),
            "the thread's words never landed",
        );

        let before = ws.tasks_for_project("myproj").len();
        let refused = facade
            .create_task(
                &thread,
                TaskDraft {
                    status: Some(TaskStatus::Completed),
                    evidence: Some(evidence_draft(None, Some("the port rows pass"))),
                    ..draft("done", None, None)
                },
            )
            .expect_err("creation is the other write door");
        assert!(
            matches!(&refused, TasksError::Refused(said)
                if said.contains("when it creates a row")),
            "the create door refuses the quote by its own clause: {refused:?}",
        );
        assert_eq!(ws.tasks_for_project("myproj").len(), before, "the refusal left no row behind");

        // The orchestrator's own create is admitted, lands under the look gate,
        // and its words are trimmed and bounded like the excerpt they
        // stand in for.
        let long = format!("  {}  ", "ported and read; ".repeat(400));
        let row = facade
            .create_task(
                &orchestrator,
                TaskDraft {
                    status: Some(TaskStatus::Completed),
                    verify: Some(Verify::User),
                    evidence: Some(evidence_draft(None, Some(long.as_str()))),
                    ..draft("done by the orchestrator's word", None, None)
                },
            )
            .expect("the orchestrator's word is admitted");
        assert_eq!(row.status, TaskStatus::Waiting, "the look gate parks it");
        assert!(
            row.waiting_on.as_ref().is_some_and(|wait| wait.verification),
            "it waits on the user's look",
        );
        let quote = row
            .evidence
            .as_ref()
            .and_then(|evidence| evidence.orchestrator_verified.as_deref())
            .expect("the quote lands on the block");
        assert!(!quote.starts_with(' ') && !quote.ends_with(' '), "the words are trimmed");
        assert_eq!(
            quote.chars().count(),
            forge_primitives::tasks::EVIDENCE_EXCERPT_MAX,
            "bounded like the excerpt it stands in for",
        );
    }

    /// The orchestrator's own admitted door: the quote lands in the update that
    /// completes the row, and the same door does not over-refuse a plain
    /// commit-only restatement.
    #[test]
    fn the_orchestrator_states_the_quote_on_the_update_that_completes() {
        let (_ws, facade, orchestrator, thread) = fixture();
        let row = facade
            .create_task(
                &orchestrator,
                TaskDraft { evidence: None, ..draft("the port rows", None, None) },
            )
            .expect("orchestrator creates");
        let quote = "read the sibling repo; the five port rows pass";
        let done = facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch {
                    status: Some(TaskStatus::Completed),
                    version: Some(row.version),
                    evidence: Some(evidence_draft(None, Some(quote))),
                    ..TaskPatch::default()
                },
            )
            .expect("the orchestrator's own move is admitted");
        assert_eq!(done.status, TaskStatus::Completed);
        assert_eq!(
            done.evidence.as_ref().and_then(|evidence| evidence.orchestrator_verified.as_deref()),
            Some(quote),
            "the quote lands where the orchestrator stated it",
        );

        // A plain row is not vouched, so a thread's commit-only evidence
        // update is admitted: the door refuses the quote, not the
        // artifact, and the vouched-row rule has nothing to keep.
        let plain = facade
            .create_task(
                &orchestrator,
                TaskDraft { evidence: None, ..draft("a plain row", None, None) },
            )
            .expect("orchestrator creates");
        let updated = facade
            .update_task(
                &thread,
                &plain.id,
                TaskPatch {
                    version: Some(plain.version),
                    evidence: Some(evidence_draft(Some("test-commit"), None)),
                    ..TaskPatch::default()
                },
            )
            .expect("a thread's commit-only restatement is admitted");
        assert_eq!(
            updated.evidence.as_ref().and_then(|evidence| evidence.commit.as_deref()),
            Some("test-commit"),
            "the door refuses only the quote, not the artifact",
        );
    }

    /// A row whose claim is the orchestrator's verification keeps it: a thread
    /// replacing the evidence block is refused, and the orchestrator restates
    /// freely.
    #[test]
    fn a_thread_cannot_clear_a_orchestrator_verification() {
        let (ws, facade, orchestrator, thread) = fixture();
        let quote = "read the sibling repo; it holds";
        let row = facade
            .create_task(
                &orchestrator,
                TaskDraft {
                    evidence: Some(evidence_draft(None, Some(quote))),
                    ..draft("a vouched row", None, None)
                },
            )
            .expect("the orchestrator states the quote");

        let refused = facade
            .update_task(
                &thread,
                &row.id,
                TaskPatch {
                    evidence: Some(evidence_draft(Some("test-commit"), None)),
                    ..TaskPatch::default()
                },
            )
            .expect_err("a thread cannot draw the orchestrator's word away");
        assert!(
            matches!(&refused, TasksError::Refused(said)
                if said.contains("may restate it")),
            "the row keeps its claim: {refused:?}",
        );
        let stored = ws.tasks_for_project("myproj");
        assert_eq!(
            stored
                .iter()
                .find(|task| task.id == row.id)
                .and_then(|task| task.evidence.as_ref())
                .and_then(|evidence| evidence.orchestrator_verified.as_deref()),
            Some(quote),
            "the thread's replacement never landed",
        );

        // A stated prefix resolves to the same row, so it cannot slip the
        // replacement past the scan either.
        let short = row.id.as_str().chars().take(8).collect::<String>();
        let refused = facade
            .update_task(
                &thread,
                &TaskId::from(short.as_str()),
                TaskPatch {
                    evidence: Some(evidence_draft(Some("test-commit"), None)),
                    ..TaskPatch::default()
                },
            )
            .expect_err("a prefix names the same vouched row");
        assert!(
            matches!(&refused, TasksError::Refused(said)
                if said.contains("may restate it")),
            "a prefix cannot clear the claim: {refused:?}",
        );

        facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch {
                    evidence: Some(evidence_draft(Some("test-commit"), None)),
                    ..TaskPatch::default()
                },
            )
            .expect("the orchestrator restates freely");
    }

    /// Blank words are no claim at all at either write door: nothing is
    /// stored, and nothing is refused.
    #[test]
    fn a_blank_quote_is_no_claim_at_either_door() {
        // Both calls run as the thread: the orchestrator's door is exempt from
        // every guard, so a orchestrator-only test would say nothing about the
        // normalization. The plain row carries no quote, so the
        // vouched-row restatement rule does not fire either.
        let (ws, facade, orchestrator, thread) = fixture();
        let row = facade
            .create_task(
                &thread,
                TaskDraft {
                    evidence: Some(evidence_draft(Some("test-commit"), Some("   "))),
                    ..draft("blank at creation", None, None)
                },
            )
            .expect("a blank quote is no claim, even from a thread");
        assert!(
            row.evidence
                .as_ref()
                .and_then(|evidence| evidence.orchestrator_verified.as_ref())
                .is_none(),
            "nothing was stored at creation",
        );

        let row = facade
            .create_task(&orchestrator, draft("plain", None, None))
            .expect("orchestrator creates");
        facade
            .update_task(
                &thread,
                &row.id,
                TaskPatch {
                    evidence: Some(evidence_draft(Some("test-commit"), Some("  \t "))),
                    ..TaskPatch::default()
                },
            )
            .expect("a blank update is admitted");
        let stored = ws.tasks_for_project("myproj");
        assert!(
            stored
                .iter()
                .find(|task| task.id == row.id)
                .and_then(|task| task.evidence.as_ref())
                .and_then(|evidence| evidence.orchestrator_verified.as_ref())
                .is_none(),
            "nothing was stored by the update",
        );
    }

    /// A decision draft with its options, as the wait door states one.
    fn decision_ask(question: &str, options: &[&str]) -> AskDraft {
        AskDraft {
            kind: AskKind::Decision,
            question: question.to_owned(),
            options: options.iter().map(|option| (*option).to_owned()).collect(),
            class: None,
            due: None,
            default: None,
        }
    }

    /// The request record rides every bulk row it is on, so it is bounded
    /// where it enters: a question one sentence, its options short phrases.
    #[test]
    fn a_decision_record_is_bounded_where_it_enters() {
        let (_ws, facade, orchestrator, _thread) = fixture();
        let row = facade.create_task(&orchestrator, draft("ask", None, None)).expect("create");
        let version = row.version;
        let long_question = "x".repeat(281);
        let refused = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask(&long_question, &["this"])),
                version,
            )
            .expect_err("an over-long question is refused");
        assert!(
            matches!(&refused, TasksError::Refused(said) if said.contains("280")),
            "the refusal names the bound: {refused:?}",
        );
        let long_option = "o".repeat(121);
        let refused = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &[long_option.as_str()])),
                version,
            )
            .expect_err("an over-long option is refused");
        assert!(
            matches!(&refused, TasksError::Refused(said) if said.contains("120")),
            "the refusal names the option bound: {refused:?}",
        );
        let refused = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("  ", &["this"])),
                version,
            )
            .expect_err("a decision with no question is refused");
        assert!(matches!(&refused, TasksError::Refused(_)));
        // A decision enumerates options: a free-text question is a
        // clarification, and the door says so.
        let refused = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &[])),
                version,
            )
            .expect_err("a decision with no options is refused");
        assert!(
            matches!(&refused, TasksError::Refused(said) if said.contains("clarification")),
            "the refusal points at the right kind: {refused:?}",
        );
    }

    /// A row minted straight into `completed` with a user gate parks on
    /// the look like any other completion: creation is not a way around
    /// the park either.
    #[test]
    fn a_created_completed_row_with_a_user_gate_parks_on_the_look() {
        let (_ws, facade, orchestrator, _thread) = fixture();
        let task = facade
            .create_task(
                &orchestrator,
                TaskDraft {
                    status: Some(TaskStatus::Completed),
                    verify: Some(Verify::User),
                    ..draft("finished, and owed a look", None, None)
                },
            )
            .expect("the stub evidence checks out");
        assert_eq!(task.status, TaskStatus::Waiting, "the look park is where the completion lands");
        assert!(
            task.waiting_on.as_ref().is_some_and(|wait| wait.verification),
            "and it waits on the look: {:?}",
            task.waiting_on,
        );
        assert!(
            task.evidence.as_ref().is_some_and(|e| e.verified_at.is_some()),
            "with checked evidence"
        );
    }

    /// The look's door, end to end (#3260): a status-only move into
    /// `waiting` on a verify=user row holding no wait mints the look
    /// park, and the look the lead then attests is the park that move
    /// stated. Before the fix the move landed a waiting row holding no
    /// wait at all, which the approve answered with "not waiting on your
    /// look".
    #[test]
    fn a_move_to_waiting_on_a_verify_user_row_mints_the_look_the_approve_records() {
        let (_ws, facade, lead, _worker) = fixture();
        let row = facade
            .create_task(
                &lead,
                TaskDraft { verify: Some(Verify::User), ..draft("the report", None, None) },
            )
            .expect("lead creates");
        let before = SystemTime::now();
        let parked = facade
            .update_task(
                &lead,
                &row.id,
                TaskPatch {
                    status: Some(TaskStatus::Waiting),
                    version: Some(row.version),
                    ..TaskPatch::default()
                },
            )
            .expect("a verify=user row moves into waiting");
        let after = SystemTime::now();
        assert_eq!(parked.status, TaskStatus::Waiting, "the row waits");
        let wait = parked.waiting_on.as_ref().expect("the move states the wait the row holds");
        assert!(wait.verification, "and the wait it holds is the look: {parked:?}");
        let since = wait.since.expect("the park carries its start");
        assert!(
            since >= before && since <= after,
            "its start is the move's own clock: {since:?} not in {before:?}..={after:?}",
        );
        assert_eq!(
            wait.due.as_ref().map(|due| due.default),
            Some(DefaultIfIgnored::Escalate),
            "the look's standard deadline, never an approval by timer: {parked:?}",
        );

        let approved = facade
            .attest_task(&lead, &row.id, "yes, that is right", parked.version)
            .expect("the look the move minted is the one the approve records");
        assert_eq!(approved.status, TaskStatus::Completed, "the approval completes the row");
        assert_eq!(approved.waiting_on, None, "and clears the wait");
        assert_eq!(approved.verify, Some(Verify::None), "the gate is satisfied, not re-armed");
        let mark = approved.attested.as_ref().expect("the row carries the quoted approval");
        assert_eq!(mark.evidence, "yes, that is right", "the quote is the record");
        assert!(
            approved.detail.as_deref().unwrap_or_default().contains("yes, that is right"),
            "and the quote lands on the row: {:?}",
            approved.detail,
        );
    }

    /// **A gated row that still holds its wait is revived with it, not
    /// returned to the look** (#3260 review). A verify=user row asks the
    /// person, the ask expires keeping its record, and a move back into
    /// `waiting` revives the ask: its kind, its question and its record
    /// stay, the spend is cleared, it is not a look - so the approve
    /// refuses it.
    #[test]
    fn a_gated_row_that_still_holds_its_wait_revives_with_it() {
        let (ws, facade, lead, _worker) = fixture();
        let row = facade
            .create_task(
                &lead,
                TaskDraft {
                    verify: Some(Verify::User),
                    ..draft("the gated ask", Some("orchestrator"), None)
                },
            )
            .expect("lead creates");
        facade
            .wait_task(
                &lead,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &["this", "that"])),
                row.version,
            )
            .expect("the lead asks the person");
        ws.expire_ask("myproj", &row.id, SystemTime::now(), "the ask expired")
            .expect("the ask expires");
        let spent = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        assert_eq!(spent.status, TaskStatus::Canceled, "premise: the expiry canceled it");
        assert!(
            spent.waiting_on.as_ref().is_some_and(|wait| wait.expired_at.is_some()),
            "premise: the spent wait is kept with its stamp",
        );

        let revived = facade
            .update_task(
                &lead,
                &row.id,
                TaskPatch {
                    status: Some(TaskStatus::Waiting),
                    version: Some(spent.version),
                    ..TaskPatch::default()
                },
            )
            .expect("the move back into waiting revives the wait");
        let wait = revived.waiting_on.as_ref().expect("the wait it held is revived");
        assert_eq!(wait.kind, Some(WaitingKind::User), "the ask's kind: {revived:?}");
        assert!(!wait.verification, "the revived wait is the ask, not the look: {revived:?}");
        assert_eq!(wait.expired_at, None, "the spend does not ride the revive");
        assert_eq!(
            revived.request.as_ref().map(|request| request.question.as_str()),
            Some("Which way?"),
            "the ask's record and question stay: {revived:?}",
        );

        let refused = facade
            .attest_task(&lead, &row.id, "looks right", revived.version)
            .expect_err("a revived ask is not a look");
        assert!(
            matches!(&refused, TasksError::Refused(said)
                if said.contains("not waiting on your look")),
            "the approve refuses the revived ask: {refused:?}",
        );
    }

    /// No shape leaves a waiting row without a wait (#3260): on a row
    /// without the gate a status-only move into `waiting` states no wait
    /// the approve or the answer accepts, so the move is refused by name
    /// and the row stays where it was; an edit or owner write lands, and
    /// the owner states the wait with `tasks__wait`.
    #[test]
    fn a_status_only_move_to_waiting_on_a_plain_row_is_refused_naming_the_wait_door() {
        let (ws, facade, lead, _worker) = fixture();
        let row = facade.create_task(&lead, draft("plain", None, None)).expect("create");
        let before = ws.tasks_for_project("myproj")[0].clone();
        let refused = facade
            .update_task(
                &lead,
                &row.id,
                TaskPatch {
                    status: Some(TaskStatus::Waiting),
                    version: Some(row.version),
                    ..TaskPatch::default()
                },
            )
            .expect_err("a waiting row holds a wait");
        match refused {
            TasksError::Refused(said) => {
                assert!(
                    said.contains("holds a wait") && said.contains("tasks__wait"),
                    "the refusal names what waiting means and its door: {said}",
                );
                // The sentence must be true for the case it fires in: an
                // edit and an owner write DO land (the transition-keyed
                // rule), and the wait door accepts an owned row, so the
                // refusal says which doors refuse and how the row is
                // repaired rather than claiming no door accepts it.
                assert!(
                    said.contains("no approve or answer accepts it until a wait is stated")
                        && said.contains(
                            "an edit or owner write lands, and its owner states the wait \
                             with `tasks__wait`"
                        ),
                    "the refusal says which doors refuse and how the row is repaired: {said}",
                );
                // The recipe must be true per kind: an answer wait's ask is the
                // question; a hand-over wait takes no question and carries its
                // words in detail.
                assert!(
                    said.contains("a resource carries its kind and `detail`")
                        && said.contains(
                            "an answer wait carries its `question`; a hand-over wait carries \
                             its `detail` and no question"
                        ),
                    "the refusal's per-kind recipe matches the wait door: {said}",
                );
                // The recipe's remaining clauses and the mint's corrected
                // wording are as load-bearing as the ones above: the
                // dependency's `on`, the ask's two fields, and the look
                // the gate owes only on a row holding no wait.
                for clause in [
                    "a dependency names its rows in `on`",
                    "an ask on the user carries `ask` and `question`",
                    "A row minted `verify: \"user\"` and holding no wait needs no wait \
                     stated: a move into `waiting` parks it on the user's look, and \
                     `tasks__approve` records it",
                ] {
                    assert!(said.contains(clause), "the refusal owes {clause:?}: {said}");
                }
            }
            other => panic!("the move is refused by name, got {other:?}"),
        }
        let stored = ws.tasks_for_project("myproj");
        assert_eq!(
            stored[0], before,
            "the refused move left the whole row alone - no field, no version bump",
        );
    }

    /// A store written before the invariant can hold a `waiting` row with
    /// no wait - the old drag dropped it for every move and the old
    /// create accepted a waiting start. Edits and owner writes on such a
    /// row land, so its owner stays able to reach `tasks__wait` and state
    /// the wait the row has been missing (#3260 review).
    #[test]
    fn an_edit_and_owner_write_land_on_a_legacy_doorless_row() {
        let (ws, facade, lead, _worker) = fixture();
        let mut broken = seeded_task("broken", "a pre-fix waiting row");
        broken.status = TaskStatus::Waiting;
        broken.waiting_on = None;
        ws.seed_test_task(broken);
        ws.seed_test_task(seeded_task("blocker", "the blocker"));

        let edited = facade
            .update_task(
                &lead,
                &TaskId::from("broken"),
                TaskPatch { detail: Some("the edit lands".to_owned()), ..TaskPatch::default() },
            )
            .expect("an edit on a pre-fix row lands");
        assert_eq!(edited.detail.as_deref(), Some("the edit lands"));
        assert_eq!(edited.status, TaskStatus::Waiting, "the legacy status stands");
        assert_eq!(edited.waiting_on, None, "and the edit invents no wait");

        let owned = facade
            .update_task(
                &lead,
                &TaskId::from("broken"),
                TaskPatch {
                    owner: Some("orchestrator".to_owned()),
                    version: Some(edited.version),
                    ..TaskPatch::default()
                },
            )
            .expect("the owner write lands");
        let waited = facade
            .wait_task(
                &lead,
                &TaskId::from("broken"),
                WaitingKind::Dependency,
                Some("the blocker lands first".to_owned()),
                None,
                &[TaskId::from("blocker")],
                None,
                owned.version,
            )
            .expect("with the owner set, the row states its wait");
        let wait = waited.waiting_on.as_ref().expect("the row holds the wait it stated");
        assert_eq!(wait.kind, Some(WaitingKind::Dependency), "the stated kind: {waited:?}");
        assert_eq!(wait.on, vec![TaskId::from("blocker")], "on the blocker it named");
    }

    /// The verify=user mint is every write's (#3260 review): a pre-fix
    /// store can hold a gated row `waiting` with no wait, and an ordinary
    /// edit repairs it in place - the look park lands and the approve
    /// accepts it.
    #[test]
    fn an_edit_repairs_a_pre_fix_gated_row_with_the_look_park() {
        let (ws, facade, lead, _worker) = fixture();
        let mut broken = seeded_task("gated", "a pre-fix gated waiting row");
        broken.status = TaskStatus::Waiting;
        broken.waiting_on = None;
        broken.verify = Some(Verify::User);
        ws.seed_test_task(broken);

        let edited = facade
            .update_task(
                &lead,
                &TaskId::from("gated"),
                TaskPatch {
                    detail: Some("the edit repairs it".to_owned()),
                    ..TaskPatch::default()
                },
            )
            .expect("an edit on a pre-fix gated row lands");
        assert_eq!(edited.detail.as_deref(), Some("the edit repairs it"));
        let wait = edited.waiting_on.as_ref().expect("the mint repaired the row");
        assert!(wait.verification, "with the look the gate owes: {edited:?}");

        let approved = facade
            .attest_task(&lead, &TaskId::from("gated"), "looked and right", edited.version)
            .expect("the look the edit minted is the one the approve records");
        assert_eq!(approved.status, TaskStatus::Completed, "the approval completes it");
    }

    /// A row started in `waiting` obeys the same rule: with the gate it
    /// parks on the look, and without it the create is refused rather
    /// than minting a doorless row.
    #[test]
    fn a_waiting_start_needs_the_user_gate() {
        let (ws, facade, lead, _worker) = fixture();
        let parked = facade
            .create_task(
                &lead,
                TaskDraft {
                    status: Some(TaskStatus::Waiting),
                    verify: Some(Verify::User),
                    ..draft("parked at birth", None, None)
                },
            )
            .expect("a verify=user row starts parked");
        assert_eq!(parked.status, TaskStatus::Waiting, "the row waits");
        assert!(
            parked.waiting_on.as_ref().is_some_and(|wait| wait.verification),
            "on the look the gate owes: {parked:?}",
        );

        let before = ws.tasks_for_project("myproj").len();
        let refused = facade
            .create_task(
                &lead,
                TaskDraft { status: Some(TaskStatus::Waiting), ..draft("doorless", None, None) },
            )
            .expect_err("a waiting row holds a wait");
        // The create door's refusal is its own: no row exists yet, so the
        // move's sentence (which points at tasks__wait on the row) cannot
        // be the whole answer. Its remedy must also be reachable: an
        // unclaimed row refuses tasks__wait, so the claim is named, and
        // minting the gate is the orchestrator's.
        assert!(
            matches!(&refused, TasksError::Refused(said)
                if said.contains(
                    "a row cannot start in `waiting` unless it is minted `verify: \"user\"`"
                ) && said.contains("create it in `pending` with `owner` naming its holder")
                && said.contains("an unclaimed row refuses `tasks__wait`")
                && said.contains("then state the wait with `tasks__wait`")
                && said.contains("as the project orchestrator, mint the gate")),
            "the create refusal names its own reachable remedy: {refused:?}",
        );
        let after = ws.tasks_for_project("myproj").len();
        assert_eq!(after, before, "the refusal left no row behind");
    }

    #[test]
    fn a_draft_is_stamped_with_the_callers_project_and_id() {
        let (_ws, facade, orchestrator, _thread) = fixture();
        let task = facade
            .create_task(&orchestrator, draft("Merge peers and threads", None, None))
            .expect("create");
        assert_eq!(task.project_name, "myproj", "stamped with the caller's project");
        assert!(!task.id.as_str().is_empty(), "the facade mints the id");
        assert_eq!(task.status, TaskStatus::Pending, "an unstated status is pending");
        assert_eq!(task.owner, None, "an unstated owner is unclaimed");
        assert_eq!(task.created_at, task.updated_at, "a fresh task's stamps agree");
    }

    #[test]
    fn list_narrows_by_owner_and_parent_within_the_project() {
        let (_ws, facade, orchestrator, thread) = fixture();
        let epic = facade.create_task(&orchestrator, draft("epic", None, None)).expect("epic");
        facade
            .create_task(&orchestrator, draft("mine", Some("reviewer"), Some(epic.id.as_str())))
            .expect("child");
        facade.create_task(&orchestrator, draft("unclaimed", None, None)).expect("sibling");

        assert_eq!(
            facade
                .list_tasks(&orchestrator, None, None, None, None, None)
                .expect("the board is readable")
                .len(),
            3,
            "unfiltered is the whole project"
        );
        let by_owner = facade
            .list_tasks(&orchestrator, Some("reviewer"), None, None, None, None)
            .expect("the board");
        assert_eq!(by_owner.len(), 1, "owner narrows to that label");
        assert_eq!(by_owner[0].task.subject, "mine");
        let by_parent = facade
            .list_tasks(&orchestrator, None, Some(&epic.id), None, None, None)
            .expect("the board");
        assert_eq!(by_parent.len(), 1, "parent narrows to that task's children");
        assert_eq!(by_parent[0].task.subject, "mine");
        assert_eq!(
            facade
                .list_tasks(&thread, Some("reviewer"), None, None, None, None)
                .expect("the board")
                .len(),
            1,
            "a thread's list is the same project's set",
        );
    }

    /// **A failed boot load is not an empty board, a fresh board or "no such
    /// task".** The in-memory set is empty while rows may be on disk, so
    /// every read and write door refuses by name rather than answering
    /// "nothing in flight" or "no task with that id", duplicating a row into
    /// a set missing every on-disk row, or landing a write on a row that is
    /// not there.
    #[test]
    fn update_on_an_unreadable_board_refuses() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let row =
            facade.create_task(&orchestrator, draft("live row", None, None)).expect("the row");
        let mut waiting = seeded_task("t-1", "a waiting row");
        waiting.status = TaskStatus::Waiting;
        waiting.waiting_on = Some(user_wait("sign this off"));
        ws.seed_test_task(waiting);
        ws.tasks_load_failed.store(true, std::sync::atomic::Ordering::Relaxed);

        let cases: [(&str, Result<(), TasksError>, &str); 10] = [
            (
                "list",
                facade.list_tasks(&orchestrator, None, None, None, None, None).map(|_| ()),
                "an unreadable board is not 'nothing in flight'",
            ),
            (
                "get_task",
                facade.get_task(&orchestrator, &row.id).map(|_| ()),
                "an unreadable board is not 'no task with that id'",
            ),
            (
                "create_task",
                facade
                    .create_task(&orchestrator, draft("a duplicate epic", None, None))
                    .map(|_| ()),
                "an unreadable board is not a fresh one",
            ),
            (
                "update_task",
                facade
                    .update_task(
                        &orchestrator,
                        &row.id,
                        TaskPatch { status: Some(TaskStatus::Completed), ..TaskPatch::default() },
                    )
                    .map(|_| ()),
                "an unreadable board is not a row to update",
            ),
            (
                "delete_task",
                facade.delete_task(&orchestrator, &row.id, row.version).map(|_| ()),
                "an unreadable board is not a row to remove",
            ),
            (
                "claim_task",
                facade.claim_task(&orchestrator, row.id.as_str(), row.version).map(|_| ()),
                "an unreadable board is not a row to claim",
            ),
            (
                "wait_task",
                facade
                    .wait_task(
                        &orchestrator,
                        &row.id,
                        WaitingKind::Resource,
                        None,
                        None,
                        &[],
                        None,
                        row.version,
                    )
                    .map(|_| ()),
                "an unreadable board is not a row to wait on",
            ),
            (
                "answer_task",
                facade
                    .answer_task(
                        &orchestrator,
                        &row.id,
                        Some("yes"),
                        None,
                        None,
                        None,
                        None,
                        row.version,
                    )
                    .map(|_| ()),
                "an unreadable board is not a row to answer",
            ),
            (
                "attest_task",
                facade.attest_task(&orchestrator, &row.id, "approved", row.version).map(|_| ()),
                "an unreadable board is not a row to attest",
            ),
            (
                "raise_task",
                facade.raise_task(&orchestrator, &TaskId::from("t-1"), 0).map(|_| ()),
                "an unreadable board is not a row to re-raise",
            ),
        ];
        for (door, result, message) in cases {
            assert_eq!(result, Err(TasksError::Unavailable), "{door}: {message}");
        }
    }

    #[test]
    fn raise_user_wait_refuses_a_non_orchestrator_caller() {
        let (ws, facade, _orchestrator, thread) = fixture();
        let mut row = seeded_task("t-1", "the release");
        row.status = TaskStatus::Waiting;
        row.owner = Some(thread.clone());
        row.waiting_on = Some(user_wait("run just release"));
        ws.seed_test_task(row);

        let refused = facade
            .raise_task(&thread, &TaskId::from("t-1"), 0)
            .expect_err("a thread does not re-raise a user wait");
        assert!(
            matches!(&refused, TasksError::Refused(said)
                if said.contains("only the project orchestrator re-raises a user wait")),
            "the refusal names the orchestrator's door: {refused:?}",
        );
        let row = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row");
        assert_eq!(
            row.waiting_on.as_ref().and_then(|wait| wait.raised_at),
            None,
            "the refusal stamped nothing",
        );
    }

    /// **A re-raise stamps `raised_at` on the wait, on the person's wait, on
    /// the look park and on a thread-owned row.** The raise verb's own wait
    /// keeps its words, status and owner, and the store holds the stamp.
    #[test]
    fn raise_user_wait_stamps_raised_at_on_a_user_wait() {
        let (ws, facade, orchestrator, thread) = fixture();
        let mut row = seeded_task("t-1", "the release");
        row.status = TaskStatus::Waiting;
        row.waiting_on = Some(user_wait("run just release, then restart"));
        ws.seed_test_task(row);

        let raised = facade
            .raise_task(&orchestrator, &TaskId::from("t-1"), 0)
            .expect("the orchestrator re-raises the wait");
        let wait = raised.waiting_on.as_ref().expect("the wait stays");
        assert!(wait.raised_at.is_some(), "the raise stamps the row: {raised:?}");
        assert_eq!(
            wait.detail.as_deref(),
            Some("run just release, then restart"),
            "the words stay",
        );
        assert_eq!(raised.status, TaskStatus::Waiting, "the row stays waiting");
        assert_eq!(raised.version, 1, "the raise bumps the version");
        let stored = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == TaskId::from("t-1"))
            .expect("the row is stored");
        assert_eq!(
            stored.waiting_on.as_ref().and_then(|wait| wait.raised_at),
            wait.raised_at,
            "and the store holds the stamp",
        );

        // A verify=user row's look park is re-raised the same way.
        let mut look = seeded_task("t-look", "the report");
        look.status = TaskStatus::Waiting;
        look.verify = Some(Verify::User);
        look.waiting_on = Some(crate::tasks::look_park(SystemTime::UNIX_EPOCH));
        ws.seed_test_task(look);
        let raised = facade
            .raise_task(&orchestrator, &TaskId::from("t-look"), 0)
            .expect("the orchestrator re-raises the look");
        let wait = raised.waiting_on.as_ref().expect("the look park stays");
        assert!(wait.verification, "the wait is still the look: {raised:?}");
        assert!(wait.raised_at.is_some(), "the look carries the re-raise stamp: {raised:?}");

        // A thread-owned wait is re-raised by the orchestrator and keeps its owner.
        let mut thread_row = seeded_task("t-thread", "the thread's ask");
        thread_row.status = TaskStatus::Waiting;
        thread_row.owner = Some(thread.clone());
        thread_row.waiting_on = Some(user_wait("which account?"));
        ws.seed_test_task(thread_row);
        let raised = facade
            .raise_task(&orchestrator, &TaskId::from("t-thread"), 0)
            .expect("the orchestrator re-raises a thread-owned wait");
        assert!(
            raised.waiting_on.as_ref().and_then(|wait| wait.raised_at).is_some(),
            "the thread-owned wait carries the stamp: {raised:?}",
        );
        assert_eq!(raised.owner, Some(thread), "and keeps its owner");
    }

    #[test]
    fn raise_names_a_missing_id_like_its_siblings() {
        let (_ws, facade, orchestrator, _thread) = fixture();
        let raised = facade.raise_task(&orchestrator, &TaskId::from("ghost"), 0);
        assert_eq!(
            raised,
            Err(TasksError::NoSuchTask { id: "ghost".to_owned() }),
            "a missing id names the absent row the way the sibling doors do",
        );
        assert_eq!(
            raised,
            facade.answer_task(
                &orchestrator,
                &TaskId::from("ghost"),
                Some("x"),
                None,
                None,
                None,
                None,
                0,
            ),
            "the answer door names the missing id the same way",
        );
        assert_eq!(
            raised,
            facade.attest_task(&orchestrator, &TaskId::from("ghost"), "ok", 0),
            "and the approve door too",
        );
    }

    /// **The thread holding a row records the answer to its ask.** The
    /// answer is stored as the person's act (`By::User`) on the row the
    /// thread holds, and the row resumes in progress.
    #[test]
    fn a_thread_records_the_answer_to_a_row_it_holds() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (ws, facade, orchestrator, thread) = fixture();
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("the store");
        ws.attach_store_for_test(db);
        let row = facade
            .create_task(&orchestrator, draft("the thread's ask", Some("reviewer"), None))
            .expect("create");
        let asked = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &["this", "that"])),
                row.version,
            )
            .expect("the orchestrator mints the ask on the thread's row");
        let answered = facade
            .answer_task(
                &thread,
                &asked.id,
                Some("this"),
                None,
                None,
                Some("go with this"),
                None,
                asked.version,
            )
            .expect("the thread holding the row records the answer");
        assert_eq!(answered.status, TaskStatus::InProgress, "the row resumes in progress");
        assert!(answered.waiting_on.is_none(), "the wait clears with the answer");
        let answer = answered
            .request
            .as_ref()
            .and_then(|request| request.answer.as_ref())
            .expect("the answer is the row's record");
        assert_eq!(answer.value, AnswerValue::Choice("this".to_owned()));
        assert_eq!(answer.note.as_deref(), Some("go with this"), "the note rides the record");
        let history = {
            let guard = ws.db.lock();
            crate::store::task_history::list_for_project(
                guard.as_ref().expect("db installed"),
                "myproj",
            )
            .expect("history")
        };
        assert_eq!(
            history.last().map(|transition| &transition.by),
            Some(&By::User),
            "the answer is stored as the person's own act: {history:?}",
        );
    }

    /// **A prefix id answers the row it resolves to.** The holder records
    /// the answer through a strict prefix of the row's id and the move lands
    /// on that row. What this pins is prefix acceptance; the
    /// resolve-before-the-lock ordering is not pinned here.
    #[test]
    fn an_answer_by_prefix_id_lands_on_the_resolved_row() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (ws, facade, orchestrator, thread) = fixture();
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("the store");
        ws.attach_store_for_test(db);
        let row = facade
            .create_task(&orchestrator, draft("the thread's ask", Some("reviewer"), None))
            .expect("create");
        let asked = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &["this", "that"])),
                row.version,
            )
            .expect("the orchestrator mints the ask on the thread's row");
        let prefix = TaskId::from(&asked.id.as_str()[..6]);
        assert_ne!(prefix, asked.id, "the stated id is a strict prefix of the row's id");
        let answered = facade
            .answer_task(
                &thread,
                &prefix,
                Some("this"),
                None,
                None,
                Some("note"),
                None,
                asked.version,
            )
            .expect("the holder records the answer by prefix");
        assert_eq!(answered.id, asked.id, "the answer lands on the row the prefix resolved to");
        assert_eq!(answered.status, TaskStatus::InProgress, "the row resumes in progress");
    }

    /// **A thread does not record the answer to another row's ask.** It
    /// records only an ask on a row it holds: the refusal names that rule,
    /// and nothing is stored on the row.
    #[test]
    fn a_thread_does_not_record_an_answer_to_another_rows_ask() {
        let (ws, facade, orchestrator, thread) = fixture();
        let row = facade
            .create_task(&orchestrator, draft("someone else's ask", Some("other-thread"), None))
            .expect("create");
        let asked = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &["this", "that"])),
                row.version,
            )
            .expect("the orchestrator mints the ask on the other thread's row");
        let refused = facade
            .answer_task(&thread, &asked.id, Some("this"), None, None, None, None, asked.version)
            .expect_err("a thread records only the answer to an ask on a row it holds");
        assert_eq!(
            refused,
            TasksError::Refused(
                "a thread records the answer only to an ask on a row it holds; report the \
                 answer to the row's holder or your orchestrator"
                    .to_owned()
            ),
            "the refusal names the holder rule",
        );
        let stored = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        assert_eq!(stored.status, TaskStatus::Waiting, "the refused answer moved nothing");
        assert!(
            stored.request.as_ref().is_some_and(|request| request.answer.is_none()),
            "nothing was stored as the answer: {:?}",
            stored.request,
        );
        assert_eq!(stored.version, asked.version, "and the row's version is untouched");
    }

    /// **A thread cannot reassign another thread's user ask row.** The holder
    /// answers and records the ask, so a non-orchestrator owner write on a row
    /// waiting on a user ask is refused and stores nothing; the orchestrator's
    /// takeover still works.
    #[test]
    fn a_thread_cannot_reassign_anothers_user_ask_row() {
        let (ws, facade, orchestrator, thread) = fixture();
        let row = facade
            .create_task(&orchestrator, draft("someone else's ask", Some("other-thread"), None))
            .expect("create");
        let asked = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &["this", "that"])),
                row.version,
            )
            .expect("the orchestrator mints the ask on the other thread's row");
        let patch = TaskPatch {
            owner: Some(thread.label().to_owned()),
            version: Some(asked.version),
            ..TaskPatch::default()
        };
        let refused = facade
            .update_task(&thread, &asked.id, patch)
            .expect_err("a thread cannot take another thread's ask row");
        assert_eq!(
            refused,
            TasksError::Refused(
                "only the project orchestrator may change the owner of a row waiting on a user \
                 ask - it may take the row over with `owner: \"orchestrator\"` or reassign it; \
                 the row's holder asks the user directly and records the answer"
                    .to_owned()
            ),
            "the refusal names the owner rule",
        );
        let stored = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        assert_eq!(
            stored.owner.as_ref().map(SessionSlot::label),
            Some("other-thread"),
            "the refused write left the owner alone",
        );
        assert_eq!(stored.version, asked.version, "the refused write stored nothing");

        let takeover = facade
            .update_task(
                &orchestrator,
                &asked.id,
                TaskPatch {
                    owner: Some("orchestrator".to_owned()),
                    version: Some(asked.version),
                    ..TaskPatch::default()
                },
            )
            .expect("the orchestrator takes the ask row over");
        assert_eq!(
            takeover.owner.as_ref().map(SessionSlot::label),
            Some("orchestrator"),
            "the orchestrator owns the row now",
        );
    }

    /// **The orchestrator reassigns a waiting user ask row to another
    /// thread.** The write succeeds with the new owner, the former holder is
    /// refused the answer door, and the new holder records the answer.
    #[test]
    fn the_orchestrator_reassigns_a_user_ask_row_to_another_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (ws, facade, orchestrator, thread) = fixture();
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("the store");
        ws.attach_store_for_test(db);
        let row = facade
            .create_task(&orchestrator, draft("someone else's ask", Some("other-thread"), None))
            .expect("create");
        let asked = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &["this", "that"])),
                row.version,
            )
            .expect("the orchestrator mints the ask on the other thread's row");
        let reassigned = facade
            .update_task(
                &orchestrator,
                &asked.id,
                TaskPatch {
                    owner: Some(thread.label().to_owned()),
                    version: Some(asked.version),
                    ..TaskPatch::default()
                },
            )
            .expect("the orchestrator reassigns the ask row to another thread");
        assert_eq!(
            reassigned.owner.as_ref().map(SessionSlot::label),
            Some(thread.label()),
            "the write succeeds with the new owner",
        );
        let former = SessionSlot::thread("TestOrg", "myproj", "other-thread");
        let refused = facade
            .answer_task(
                &former,
                &asked.id,
                Some("this"),
                None,
                None,
                None,
                None,
                reassigned.version,
            )
            .expect_err("the former holder no longer holds the row");
        assert_eq!(
            refused,
            TasksError::Refused(
                "a thread records the answer only to an ask on a row it holds; report the \
                 answer to the row's holder or your orchestrator"
                    .to_owned()
            ),
            "the refusal names the holder rule",
        );
        let answered = facade
            .answer_task(
                &thread,
                &asked.id,
                Some("this"),
                None,
                None,
                Some("go with this"),
                None,
                reassigned.version,
            )
            .expect("the new holder records the answer");
        assert_eq!(answered.status, TaskStatus::InProgress, "the row resumes in progress");
        assert!(
            answered
                .request
                .as_ref()
                .and_then(|request| request.answer.as_ref())
                .is_some_and(|answer| answer.value == AnswerValue::Choice("this".to_owned())),
            "the new holder's answer is the row's record: {:?}",
            answered.request,
        );
    }

    /// **The orchestrator takes a thread's ask row and records the answer.**
    /// After the takeover the former thread is refused the answer door, and
    /// the orchestrator answers the row it now holds.
    #[test]
    fn the_orchestrator_takes_a_threads_ask_row_and_records_the_answer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (ws, facade, orchestrator, thread) = fixture();
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("the store");
        ws.attach_store_for_test(db);
        let row = facade
            .create_task(&orchestrator, draft("the thread's ask", Some("reviewer"), None))
            .expect("create");
        let asked = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &["this", "that"])),
                row.version,
            )
            .expect("the orchestrator mints the ask on the thread's row");
        let takeover = facade
            .update_task(
                &orchestrator,
                &asked.id,
                TaskPatch {
                    owner: Some("orchestrator".to_owned()),
                    version: Some(asked.version),
                    ..TaskPatch::default()
                },
            )
            .expect("the orchestrator takes the row over");
        let refused = facade
            .answer_task(&thread, &asked.id, Some("this"), None, None, None, None, takeover.version)
            .expect_err("the former thread no longer holds the row");
        assert_eq!(
            refused,
            TasksError::Refused(
                "a thread records the answer only to an ask on a row it holds; report the \
                 answer to the row's holder or your orchestrator"
                    .to_owned()
            ),
            "the refusal names the holder rule",
        );
        let answered = facade
            .answer_task(
                &orchestrator,
                &asked.id,
                Some("this"),
                None,
                None,
                Some("go with this"),
                None,
                takeover.version,
            )
            .expect("the orchestrator records the answer on the row it took");
        assert_eq!(answered.status, TaskStatus::InProgress, "the row resumes in progress");
        assert!(
            answered
                .request
                .as_ref()
                .and_then(|request| request.answer.as_ref())
                .is_some_and(|answer| answer.value == AnswerValue::Choice("this".to_owned())),
            "the orchestrator's answer is the row's record: {:?}",
            answered.request,
        );
    }

    /// **The orchestrator records a live thread's ask without taking it.**
    /// The capability covers any ask in its project; the workflow puts the
    /// live thread's ask in the thread's hands, but the orchestrator's door
    /// still accepts an answer it relays.
    #[test]
    fn the_orchestrator_records_a_live_threads_ask_without_taking_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (ws, facade, orchestrator, thread) = fixture();
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("the store");
        ws.attach_store_for_test(db);
        let row = facade
            .create_task(&orchestrator, draft("the thread's ask", Some("reviewer"), None))
            .expect("create");
        let asked = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(decision_ask("Which way?", &["this", "that"])),
                row.version,
            )
            .expect("the orchestrator mints the ask on the thread's row");
        let answered = facade
            .answer_task(
                &orchestrator,
                &asked.id,
                Some("this"),
                None,
                None,
                None,
                None,
                asked.version,
            )
            .expect("the orchestrator records the ask in its project");
        assert_eq!(answered.status, TaskStatus::InProgress, "the row resumes in progress");
        assert_eq!(answered.owner, Some(thread), "the row stays the thread's");
    }

    /// **The orchestrator waits a thread's row on the user only.** The
    /// user-wait exception covers `kind: user`; a dependency or resource
    /// wait on a thread's row stays the holder's own, refused by name.
    #[test]
    fn the_orchestrator_waits_a_threads_row_on_the_user_only() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let blocker =
            facade.create_task(&orchestrator, draft("the blocker", None, None)).expect("create");
        let row = facade
            .create_task(&orchestrator, draft("the thread's row", Some("other-thread"), None))
            .expect("create");
        let before = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        let dependency = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::Dependency,
                None,
                None,
                std::slice::from_ref(&blocker.id),
                None,
                row.version,
            )
            .expect_err("the orchestrator may not put a dependency wait on a thread's row");
        assert_eq!(
            dependency,
            TasksError::Refused(MoveError::NotOwner.to_string()),
            "the dependency wait is refused by owner",
        );
        let resource = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::Resource,
                Some("the CI box".to_owned()),
                None,
                &[],
                None,
                row.version,
            )
            .expect_err("the orchestrator may not put a resource wait on a thread's row");
        assert_eq!(
            resource,
            TasksError::Refused(MoveError::NotOwner.to_string()),
            "the resource wait is refused by owner",
        );
        let after = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        assert_eq!(after, before, "both refusals moved nothing");
    }

    /// **A thread's teaching answer writes the project policy note.** The
    /// holding thread's teaching answer settles its class the same way the
    /// orchestrator's record does: the row resumes and the note is stored.
    #[test]
    fn a_threads_teaching_answer_writes_the_policy_note() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (ws, facade, orchestrator, thread) = fixture();
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("the store");
        ws.attach_store_for_test(db);
        let row = facade
            .create_task(&orchestrator, draft("the thread's lesson", Some("reviewer"), None))
            .expect("create");
        let teaching = AskDraft {
            kind: AskKind::Teaching,
            question: "Which rule settles flaky CI retries?".to_owned(),
            options: Vec::new(),
            class: Some("ci-flake".to_owned()),
            due: None,
            default: None,
        };
        let asked = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(teaching),
                row.version,
            )
            .expect("the orchestrator mints the teaching ask");
        let lesson = "never retry a flake twice";
        let answered = facade
            .answer_task(
                &thread,
                &asked.id,
                None,
                Some("report the flake"),
                None,
                None,
                Some(lesson),
                asked.version,
            )
            .expect("the holding thread records the teaching answer");
        assert_eq!(answered.status, TaskStatus::InProgress, "the row resumes in progress");
        let notes = ws.policy_notes_for_project("myproj").expect("the policy store reads");
        assert_eq!(notes.len(), 1, "the lesson is a project policy note: {notes:?}");
        assert_eq!(notes[0].class, "ci-flake");
        assert_eq!(notes[0].text, lesson);
    }

    /// **A policy write is not the tasks store's.** The policy table is its
    /// own store, so a tasks-store boot failure must not refuse a policy
    /// write that would succeed. The write's own failure is what refuses it.
    #[test]
    fn a_policy_write_survives_an_unreadable_tasks_store() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (ws, facade, orchestrator, _thread) = fixture();
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("the store");
        ws.attach_store_for_test(db);
        ws.tasks_load_failed.store(true, std::sync::atomic::Ordering::Relaxed);

        assert!(
            facade.add_policy_note(&orchestrator, "test-class", "a lesson").is_ok(),
            "a tasks-store failure is not a policy-store failure",
        );
    }

    /// **A policy read refuses on an unreadable store.** The read used to
    /// answer `Vec::new()`, drawing a healthy empty set over a store that
    /// never answered.
    #[test]
    fn policy_notes_refuses_when_the_store_is_unavailable() {
        let (_ws, facade, orchestrator, _thread) = fixture();
        // The stub's db is None: the policy store cannot answer.
        assert!(
            matches!(facade.policy_notes(&orchestrator), Err(TasksError::Refused(_))),
            "an unreadable policy store is not an empty set",
        );
    }

    /// **A vanished workspace and an unresolvable caller are errors, not
    /// empty policy sets.** Every sibling read answers `UnknownCallerProject`;
    /// the read used to answer `Vec::new()`, which reads as "this project
    /// has no policy".
    #[test]
    fn policy_notes_refuses_a_vanished_workspace_and_an_unresolvable_caller() {
        let (ws, facade, orchestrator, _thread) = fixture();
        assert_eq!(
            facade.policy_notes(&SessionSlot::orchestrator("OtherOrg", "otherproj")),
            Err(TasksError::UnknownCallerProject),
            "an unresolvable caller is not an empty policy set",
        );
        drop(ws);
        assert_eq!(
            facade.policy_notes(&orchestrator),
            Err(TasksError::UnknownCallerProject),
            "a vanished workspace is not an empty policy set",
        );
    }

    /// **A vanished workspace and an unresolvable caller are errors, not
    /// empty boards.** Every sibling verb answers `UnknownCallerProject`;
    /// the list used to answer an empty list, which reads as a healthy board
    /// with no rows.
    #[test]
    fn list_refuses_a_vanished_workspace_and_an_unresolvable_caller() {
        let (ws, facade, orchestrator, _thread) = fixture();
        assert_eq!(
            facade.list_tasks(
                &SessionSlot::orchestrator("OtherOrg", "otherproj"),
                None,
                None,
                None,
                None,
                None,
            ),
            Err(TasksError::UnknownCallerProject),
            "an unresolvable caller is not an empty board",
        );
        drop(ws);
        assert_eq!(
            facade.list_tasks(&orchestrator, None, None, None, None, None),
            Err(TasksError::UnknownCallerProject),
            "a vanished workspace is not an empty board",
        );
    }

    /// A task whose parent is gone leaves an orphan pointing at an id that
    /// is not in the store. Deleting that id must report nothing removed,
    /// not succeed on the orphan's back - and must not collect the orphan
    /// on the way, which would destroy work under a name nothing owns.
    #[test]
    fn delete_reports_nothing_removed_for_an_id_that_was_never_there() {
        let (_ws, facade, orchestrator, _thread) = fixture();
        facade
            .create_task(&orchestrator, draft("orphan", None, Some("ghost")))
            .expect("a child pointing at a parent that never existed");
        assert_eq!(
            facade.delete_task(&orchestrator, &TaskId::from("ghost"), 0),
            Err(TasksError::NoSuchTask { id: "ghost".to_owned() }),
            "an id that was never there is not a successful delete, even with orphans pointing \
             at it",
        );
        assert_eq!(
            facade
                .list_tasks(&orchestrator, None, None, None, None, None)
                .expect("the board is readable")
                .len(),
            1,
            "the orphan is not collected under a name nothing owns",
        );
    }

    /// An id another project owns is a different answer from an id no
    /// project has at every door: an id another project owns names that
    /// project, an id no project has is absent - including a prefix of a
    /// foreign id and a foreign or missing blocker a wait states. A caller
    /// told only "no such task" cannot tell a typo from a row sitting on
    /// another project's board.
    #[test]
    fn claim_and_wait_refusals_name_the_case() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let mut elsewhere = seeded_task("other-1", "another project's row");
        elsewhere.project_name = "otherproj".to_owned();
        ws.seed_test_task(elsewhere);
        let own = facade
            .create_task(&orchestrator, draft("the waiting row", Some("orchestrator"), None))
            .expect("create");

        let foreign = || TasksError::TaskInAnotherProject {
            id: "other-1".to_owned(),
            project: "otherproj".to_owned(),
        };
        let foreign_cases: Vec<(&str, Result<(), TasksError>, &str)> = vec![
            (
                "update",
                facade
                    .update_task(
                        &orchestrator,
                        &TaskId::from("other-1"),
                        TaskPatch { status: Some(TaskStatus::Completed), ..TaskPatch::default() },
                    )
                    .map(|_| ()),
                "the update names the project that owns the row",
            ),
            (
                "delete",
                facade.delete_task(&orchestrator, &TaskId::from("other-1"), 0).map(|_| ()),
                "the delete names the project that owns the row",
            ),
            (
                "claim",
                facade.claim_task(&orchestrator, "other-1", 0).map(|_| ()),
                "a claim naming another project's row says which project holds it",
            ),
            (
                "wait row",
                facade
                    .wait_task(
                        &orchestrator,
                        &TaskId::from("other-1"),
                        WaitingKind::Resource,
                        None,
                        None,
                        &[],
                        None,
                        0,
                    )
                    .map(|_| ()),
                "the row a wait names is another project's",
            ),
            (
                "wait blocker",
                facade
                    .wait_task(
                        &orchestrator,
                        &own.id,
                        WaitingKind::Dependency,
                        None,
                        None,
                        &[TaskId::from("other-1")],
                        None,
                        0,
                    )
                    .map(|_| ()),
                "the blocker a wait names is another project's",
            ),
        ];
        for (door, result, message) in foreign_cases {
            assert_eq!(result, Err(foreign()), "{door}: {message}");
        }
        let rows = ws.tasks_for_project("otherproj");
        assert_eq!(rows.len(), 1, "the other project's row is still there: {rows:?}");
        assert_eq!(
            rows[0].status,
            TaskStatus::Pending,
            "and neither refusal touched the other project's row",
        );

        let absent = |id: &str| TasksError::NoSuchTask { id: id.to_owned() };
        let absent_cases: Vec<(&str, Result<(), TasksError>, &str, &str)> = vec![
            (
                "update(other)",
                facade
                    .update_task(
                        &orchestrator,
                        &TaskId::from("other"),
                        TaskPatch { status: Some(TaskStatus::Pending), ..TaskPatch::default() },
                    )
                    .map(|_| ()),
                "other",
                "other names no row in this project",
            ),
            (
                "delete(other)",
                facade.delete_task(&orchestrator, &TaskId::from("other"), 0).map(|_| ()),
                "other",
                "other names no row in this project",
            ),
            (
                "update(nope)",
                facade
                    .update_task(
                        &orchestrator,
                        &TaskId::from("nope"),
                        TaskPatch { status: Some(TaskStatus::Pending), ..TaskPatch::default() },
                    )
                    .map(|_| ()),
                "nope",
                "nope names no row in this project",
            ),
            (
                "delete(nope)",
                facade.delete_task(&orchestrator, &TaskId::from("nope"), 0).map(|_| ()),
                "nope",
                "nope names no row in this project",
            ),
            (
                "claim(other)",
                facade.claim_task(&orchestrator, "other", 0).map(|_| ()),
                "other",
                "a prefix of another project's id names no row here",
            ),
            (
                "claim(nope)",
                facade.claim_task(&orchestrator, "nope", 0).map(|_| ()),
                "nope",
                "a claim names no row in this project",
            ),
            (
                "wait row(nope)",
                facade
                    .wait_task(
                        &orchestrator,
                        &TaskId::from("nope"),
                        WaitingKind::Resource,
                        None,
                        None,
                        &[],
                        None,
                        0,
                    )
                    .map(|_| ()),
                "nope",
                "a missing row is absent, not another project's",
            ),
            (
                "wait blocker(nope)",
                facade
                    .wait_task(
                        &orchestrator,
                        &own.id,
                        WaitingKind::Dependency,
                        None,
                        None,
                        &[TaskId::from("nope")],
                        None,
                        0,
                    )
                    .map(|_| ()),
                "nope",
                "a missing blocker is absent, not another project's",
            ),
            (
                "wait second blocker(nope)",
                facade
                    .wait_task(
                        &orchestrator,
                        &own.id,
                        WaitingKind::Dependency,
                        None,
                        None,
                        &[own.id.clone(), TaskId::from("nope")],
                        None,
                        0,
                    )
                    .map(|_| ()),
                "nope",
                "a missing second blocker is absent too",
            ),
        ];
        for (case, result, id, message) in absent_cases {
            assert_eq!(result, Err(absent(id)), "{case}: {message}");
        }
    }

    /// An oversized raw blocker list is refused at the facade before any id
    /// is resolved, and sixteen unique ids plus a duplicate stay within the
    /// cap and land as the deduplicated set.
    #[test]
    fn a_wait_refuses_an_oversized_raw_blocker_list() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let row = facade
            .create_task(&orchestrator, draft("a waiting row", Some("orchestrator"), None))
            .expect("create");
        let ghosts: Vec<TaskId> = (0..17).map(|n| TaskId::from(format!("ghost-{n:02}"))).collect();
        assert_eq!(
            facade.wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::Dependency,
                None,
                None,
                &ghosts,
                None,
                row.version,
            ),
            Err(
                TasksError::Refused(MoveError::TooManyBlockers { count: 17, max: 16 }.to_string(),)
            ),
            "17 raw ids exceed the cap before any id resolves",
        );
        assert_eq!(
            facade.wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::Dependency,
                None,
                None,
                &ghosts,
                None,
                row.version.saturating_add(1),
            ),
            Err(
                TasksError::Refused(MoveError::TooManyBlockers { count: 17, max: 16 }.to_string(),)
            ),
            "the raw cap refuses before the engine checks the target's version",
        );

        let blockers: Vec<TaskId> = (0..16).map(|n| TaskId::from(format!("b-{n:02}"))).collect();
        for blocker in &blockers {
            ws.seed_test_task(seeded_task(blocker.as_str(), "a blocker"));
        }
        let mut with_duplicate = blockers.clone();
        with_duplicate.push(TaskId::from("b-00"));
        let waited = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::Dependency,
                None,
                None,
                &with_duplicate,
                None,
                row.version,
            )
            .expect("sixteen unique ids plus a duplicate stays within the cap");
        assert_eq!(
            waited.waiting_on.as_ref().expect("the wait").on,
            blockers,
            "the accepted wait lands as the deduplicated set",
        );
    }

    /// The update hands back the record it wrote, so the tool can echo a
    /// task rather than an id: the moved field, the row's own words, and
    /// the stamp the write just set.
    ///
    /// **The seeded row carries an epoch `updated_at`**, so a record
    /// echoed without the write's own stamp reads as a pass on a fresh
    /// task and fails here.
    /// The update patch's `parked` door (#2423/C): it marks a waiting
    /// row's wait as the user's own deferral, and a row that is not waiting
    /// has no wait to mark, so the patch leaves it alone rather than
    /// inventing one.
    #[test]
    fn an_update_parks_a_wait_and_only_a_wait() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let mut waiting = seeded_task("waiting", "a deferral");
        waiting.status = TaskStatus::Waiting;
        waiting.waiting_on = Some(forge_primitives::tasks::Waiting {
            kind: Some(forge_primitives::tasks::WaitingKind::User),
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
        ws.seed_test_task(waiting);
        ws.seed_test_task(seeded_task("plain", "a row with no wait"));

        let parked = facade
            .update_task(
                &orchestrator,
                &TaskId::from("waiting"),
                TaskPatch { parked: Some(true), ..TaskPatch::default() },
            )
            .expect("the waiting row is there");
        assert!(
            parked.waiting_on.as_ref().is_some_and(|wait| wait.parked),
            "the wait is the user's by design: {parked:?}",
        );

        let untouched = facade
            .update_task(
                &orchestrator,
                &TaskId::from("plain"),
                TaskPatch { parked: Some(true), ..TaskPatch::default() },
            )
            .expect("the plain row is there");
        assert_eq!(untouched.waiting_on, None, "a row with no wait invents none");
    }

    /// **A park is the orchestrator's record, not a thread's switch.** A thread
    /// parking a wait - its own orchestrator wait included - would silence the
    /// drive, the chase and the overdue mark on a wait nobody deferred, so
    /// the update door refuses it the way it refuses the gate and the
    /// quote.
    #[test]
    fn a_thread_cannot_park_a_wait() {
        let (_ws, facade, orchestrator, thread) = fixture();
        let row = facade
            .create_task(&orchestrator, draft("the thread's", Some("reviewer"), None))
            .expect("the orchestrator creates the row");
        let version = row.version;
        let waiting = facade
            .wait_task(
                &thread,
                &row.id,
                WaitingKind::Orchestrator,
                None,
                Some("ship it?".to_owned()),
                &[],
                None,
                version,
            )
            .expect("the thread parks its block on the orchestrator");
        let refused = facade
            .update_task(&thread, &row.id, TaskPatch { parked: Some(true), ..TaskPatch::default() })
            .expect_err("a thread does not park a wait");
        assert!(
            matches!(&refused, TasksError::Refused(said) if said.contains("only the project orchestrator parks a wait")),
            "the refusal says whose door it is: {refused:?}",
        );
        assert!(
            !waiting.waiting_on.as_ref().is_some_and(|wait| wait.parked),
            "and the wait is still live: {waiting:?}",
        );
    }

    #[test]
    fn update_returns_the_record_it_wrote() {
        let (ws, facade, orchestrator, _thread) = fixture();
        // A child row: completing a ROOT would close and archive it, which
        // is a different behaviour with its own test.
        let mut seeded = seeded_task("t-1", "before");
        seeded.parent = Some(TaskId::from("epic"));
        ws.seed_test_task(seeded);

        let updated = facade
            .update_task(
                &orchestrator,
                &TaskId::from("t-1"),
                TaskPatch { status: Some(TaskStatus::Completed), ..TaskPatch::default() },
            )
            .expect("the task is there to move");

        assert_eq!(updated.id, TaskId::from("t-1"), "the echoed record is the task that moved");
        assert_eq!(updated.subject, "before", "carrying the row's own words");
        assert_eq!(updated.status, TaskStatus::Completed, "and the state it now holds");
        assert!(
            updated.updated_at > SystemTime::UNIX_EPOCH,
            "the write stamps `updated_at`; a record echoed without it keeps the epoch: {:?}",
            updated.updated_at,
        );
        assert_eq!(
            ws.tasks_for_project("myproj")[0].status,
            TaskStatus::Completed,
            "and it is the stored record, not a copy the write left behind",
        );
    }

    /// A stated id that is a unique PREFIX of the row's own uuid - the
    /// row's id without its last character - names the row, and a patch
    /// carrying `detail` and `links_add` together applies both in the one
    /// call. A prefix is the whole recovery the tools promise; an id
    /// corrupted inside is not one, and `the_incidents_corrupted_id_names_no_row`
    /// holds that side.
    #[test]
    fn a_stated_prefix_lands_the_combined_update() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let id = "2b5387e5-24d6-4ae6-a69f-0f1f86f158f7";
        ws.seed_test_task(seeded_task(id, "the row"));
        let stated = &id[..id.len() - 1];
        assert!(
            id.starts_with(stated) && stated != id,
            "the stated id is the row's own prefix, one character shorter",
        );

        let updated = facade
            .update_task(
                &orchestrator,
                &TaskId::from(stated),
                TaskPatch {
                    detail: Some("why".to_owned()),
                    links_add: vec![TaskLinkDraft {
                        kind: Some(LinkKind::Pr),
                        label: Some("PR #2097".to_owned()),
                        target: "https://example.invalid/pull/2097".to_owned(),
                    }],
                    ..TaskPatch::default()
                },
            )
            .expect("a unique prefix of the row's own id still names the row");

        assert_eq!(updated.id, TaskId::from(id), "the prefix resolves to the stored id");
        assert_eq!(updated.detail.as_deref(), Some("why"), "the detail lands with the link");
        assert_eq!(updated.links.len(), 1, "the link lands with the detail");
        assert_eq!(updated.links[0].target, "https://example.invalid/pull/2097");
    }

    /// The id `tasks__update` was actually refused for: the row's uuid
    /// with a character dropped from inside it, which is not a prefix of
    /// the stored id. No prefix resolution can name that row - the id is
    /// corrupted, not short - so the lookup finds nothing and the row
    /// keeps its state.
    #[test]
    fn the_incidents_corrupted_id_names_no_row() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let id = "2b5387e5-24d6-4ae6-a69f-0f1f86f158f7";
        let stated = "2b5387e5-24d6-4ae6-a69f-0f1f86f1587";
        ws.seed_test_task(seeded_task(id, "the row"));
        assert!(!id.starts_with(stated), "the drop is interior, so the stated id is no prefix");

        let updated = facade
            .update_task(
                &orchestrator,
                &TaskId::from(stated),
                TaskPatch {
                    detail: Some("why".to_owned()),
                    links_add: vec![TaskLinkDraft {
                        kind: Some(LinkKind::Pr),
                        label: Some("PR #2097".to_owned()),
                        target: "https://example.invalid/pull/2097".to_owned(),
                    }],
                    ..TaskPatch::default()
                },
            )
            .expect_err("a corrupted id names no row");
        assert_eq!(
            updated,
            TasksError::NoSuchTask { id: stated.to_owned() },
            "an id with a character dropped from inside names no row",
        );

        let stored = ws.tasks_for_project("myproj");
        assert_eq!(stored[0].detail, None, "the row's detail is untouched");
        assert!(stored[0].links.is_empty(), "and no link attaches under a corrupted id");
    }

    /// The delete hands back the tree it removed: the named task as it
    /// stood and how many descendants went with it, so the tool can echo
    /// both rather than a bare id.
    ///
    /// **The store is insertion-ordered and the named task is created
    /// last of its tree on purpose.** `c` (the delete target) is created
    /// after `b`, and `b` is then re-parented under `c`, so the records
    /// removed are `[b, c, d]` - an implementation that answers with "the
    /// first thing removed" instead of the id the call named reads `b`
    /// here, which is reachable through the tool surface alone.
    #[test]
    fn delete_returns_the_tree_it_removed() {
        let (_ws, facade, orchestrator, _thread) = fixture();
        facade.create_task(&orchestrator, draft("sibling", None, None)).expect("sibling");
        let b = facade.create_task(&orchestrator, draft("b", None, None)).expect("b");
        let c = facade.create_task(&orchestrator, draft("c", None, None)).expect("c");
        facade
            .create_task(&orchestrator, draft("d", None, Some(b.id.as_str())))
            .expect("d, b's child");
        facade
            .update_task(
                &orchestrator,
                &b.id,
                TaskPatch { parent: Some(c.id.as_str().to_owned()), ..TaskPatch::default() },
            )
            .expect("b is there to move");

        let removed = facade
            .delete_task(&orchestrator, &c.id, 0)
            .expect("the task the call named is there to remove");

        assert_eq!(
            removed.task.id, c.id,
            "the record is the task named by the call, not the first record the cascade removed",
        );
        assert_eq!(removed.task.subject, "c", "as it stood just before removal");
        assert_eq!(removed.descendants_removed, 2, "b and d went with it, and the count says so");
        assert_eq!(
            facade
                .list_tasks(&orchestrator, None, None, None, None, None)
                .expect("the board is readable")
                .len(),
            1,
            "only the sibling survives"
        );
    }

    /// Delete resolves the stated id the way the other verbs do: a unique
    /// prefix lands on its row, and a prefix two rows share refuses with
    /// both named rather than removing nothing under a "no such row".
    #[test]
    fn delete_resolves_a_stated_id_by_exact_or_unique_prefix() {
        let (ws, facade, orchestrator, _thread) = fixture();
        ws.seed_test_task(seeded_task("7ed0aaaa-0000-4000-8000-000000000001", "fix the rail"));
        ws.seed_test_task(seeded_task("7ed0bbbb-0000-4000-8000-000000000002", "add tests"));

        let said = match facade.delete_task(&orchestrator, &TaskId::from("7ed0"), 0) {
            Err(TasksError::Refused(said)) => said,
            other => panic!("a refusal naming the rows it matched, got {other:?}"),
        };
        assert!(
            said.contains("7ed0aaaa-0000-4000-8000-000000000001")
                && said.contains("7ed0bbbb-0000-4000-8000-000000000002"),
            "the refusal names both rows it matched: {said}",
        );

        let removed = facade
            .delete_task(&orchestrator, &TaskId::from("7ed0bb"), 0)
            .expect("one row carries that prefix");
        assert_eq!(removed.task.id, TaskId::from("7ed0bbbb-0000-4000-8000-000000000002"));
        assert_eq!(removed.task.subject, "add tests", "the prefix removed its own row");
        assert_eq!(
            facade
                .list_tasks(&orchestrator, None, None, None, None, None)
                .expect("the board is readable")
                .len(),
            1,
            "and left the other row alone",
        );
    }

    /// The look gate reaches the delete door (#2251): a tree holding a row
    /// parked on the user's look is refused by name, the row survives, and
    /// the refusal is the error the caller reads - never an "ok, nothing
    /// removed" that would read as the cascade having worked.
    #[test]
    fn delete_refuses_a_row_waiting_on_the_look() {
        let (_ws, facade, orchestrator, _thread) = fixture();
        let gated = facade.create_task(&orchestrator, draft("gated", None, None)).expect("gated");
        facade
            .update_task(
                &orchestrator,
                &gated.id,
                TaskPatch {
                    verify: Some(forge_primitives::tasks::Verify::User),
                    ..TaskPatch::default()
                },
            )
            .expect("arm the gate");
        facade
            .update_task(
                &orchestrator,
                &gated.id,
                TaskPatch { status: Some(TaskStatus::Completed), ..TaskPatch::default() },
            )
            .expect("the completion lands on the look");

        let version =
            facade.get_task(&orchestrator, &gated.id).expect("the gated row").task.version;
        let said = match facade.delete_task(&orchestrator, &gated.id, version) {
            Err(TasksError::Refused(said)) => said,
            other => panic!("a refusal naming the row, got {other:?}"),
        };
        assert!(said.contains("gated"), "the refusal names the row: {said}");
        assert_eq!(
            facade
                .list_tasks(&orchestrator, None, None, None, None, None)
                .expect("the board is readable")
                .len(),
            1,
            "and the row is still there to be looked at",
        );
    }

    /// Minting a row straight into `completed` is a completion claim too,
    /// so it goes through the same gate rather than around it.
    #[test]
    fn a_row_created_completed_is_gated_like_a_move() {
        let (_ws, facade, orchestrator, _thread) = fixture();
        let refused = facade
            .create_task(
                &orchestrator,
                TaskDraft {
                    status: Some(TaskStatus::Completed),
                    evidence: None,
                    ..draft("a finished row", Some("orchestrator"), None)
                },
            )
            .expect_err("a completion with no evidence is refused");
        assert!(
            matches!(&refused, TasksError::Refused(said) if said.contains("evidence")),
            "the refusal names the claim: {refused:?}",
        );
    }

    /// A parent is an id too, and the store holds the row it names: a
    /// child created - or re-parented - under a short form is the epic's
    /// child for every literal comparison the board makes.
    #[test]
    fn a_stated_parent_is_stored_as_the_row_it_names() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let epic = "7ed0aaaa-0000-4000-8000-000000000001";
        ws.seed_test_task(seeded_task(epic, "the epic"));

        let child = facade
            .create_task(&orchestrator, draft("the child", None, Some("7ed0aaaa")))
            .expect("create");
        assert_eq!(
            child.parent,
            Some(TaskId::from(epic)),
            "the store holds the row the stated prefix named",
        );

        let moved = facade
            .update_task(
                &orchestrator,
                &child.id,
                TaskPatch { parent: Some("7ed0aaaa".to_owned()), ..TaskPatch::default() },
            )
            .expect("the child is there");
        assert_eq!(moved.parent, Some(TaskId::from(epic)), "the patch resolves it the same way");
    }

    /// The other half of the rule: a parent naming nothing stays as
    /// stated - a child may point at a row that is gone - and one naming
    /// several rows refuses with the rows named.
    #[test]
    fn a_parent_naming_nothing_stays_and_naming_several_refuses() {
        let (ws, facade, orchestrator, _thread) = fixture();
        ws.seed_test_task(seeded_task("7ed0aaaa-0000-4000-8000-000000000001", "fix the rail"));
        ws.seed_test_task(seeded_task("7ed0bbbb-0000-4000-8000-000000000002", "add tests"));

        let orphan = facade
            .create_task(&orchestrator, draft("orphan", None, Some("ghost")))
            .expect("a parent naming nothing is stored as stated");
        assert_eq!(orphan.parent, Some(TaskId::from("ghost")));

        let said = match facade.create_task(&orchestrator, draft("ambiguous", None, Some("7ed0"))) {
            Err(TasksError::Refused(said)) => said,
            other => panic!("a parent naming several rows refuses, got {other:?}"),
        };
        assert!(
            said.contains("7ed0aaaa-0000-4000-8000-000000000001")
                && said.contains("7ed0bbbb-0000-4000-8000-000000000002"),
            "the refusal names both rows it matched: {said}",
        );
    }

    /// The list's parent filter names a row the same way a write does, so
    /// narrowing by the short form a caller holds finds the children.
    #[test]
    fn list_narrows_by_a_stated_parent_prefix() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let epic = "7ed0aaaa-0000-4000-8000-000000000001";
        ws.seed_test_task(seeded_task(epic, "the epic"));
        facade.create_task(&orchestrator, draft("child", None, Some(epic))).expect("child");
        facade.create_task(&orchestrator, draft("sibling", None, None)).expect("sibling");

        let kids = facade
            .list_tasks(&orchestrator, None, Some(&TaskId::from("7ed0aaaa")), None, None, None)
            .expect("the board");
        assert_eq!(kids.len(), 1, "the prefix names the parent row: {kids:?}");
        assert_eq!(kids[0].task.subject, "child");
    }

    /// The live shape, at the seam the tools call through: a thread hands
    /// its verify=user row to the look - the gate lands it waiting - and
    /// the orchestrator's completion of it is refused by name, moving the owner
    /// along with the status and all. The live echo of `"status":
    /// "waiting"` under a success was this refusal wearing a success, with
    /// the row's holder a live seat throughout.
    #[test]
    fn a_orchestrator_completing_a_threads_row_that_waits_on_the_look_is_refused_by_name() {
        let (_ws, facade, orchestrator, thread) = fixture();
        let task = facade
            .create_task(
                &orchestrator,
                TaskDraft {
                    verify: Some(forge_primitives::tasks::Verify::User),
                    evidence: Some(evidence_draft(Some("test-commit"), None)),
                    ..draft("the parked row", Some("reviewer"), Some("epic"))
                },
            )
            .expect("create");
        let handed = facade
            .update_task(
                &thread,
                &task.id,
                TaskPatch { status: Some(TaskStatus::Completed), ..TaskPatch::default() },
            )
            .expect("the row is there");
        assert_eq!(
            handed.status,
            TaskStatus::Waiting,
            "precondition: the gate hands the thread's row to the look",
        );

        match facade.update_task(
            &orchestrator,
            &task.id,
            TaskPatch {
                owner: Some("orchestrator".to_owned()),
                status: Some(TaskStatus::Completed),
                ..TaskPatch::default()
            },
        ) {
            Err(TasksError::Refused(said)) => {
                assert!(
                    said.contains("waiting on the user's look"),
                    "the refusal names the look, not another move error's words: {said}",
                );
            }
            other => panic!(
                "the orchestrator's completion of a row waiting on the look is refused, got {other:?}"
            ),
        }
    }

    /// The withdraw door at the tool's own seam (#2340): a bare cancel of
    /// a row parked on the user is refused by name, and the reason a
    /// cancel states lands on the row.
    #[test]
    fn a_cancel_through_the_facade_records_the_reason_and_a_bare_one_is_refused() {
        let (_ws, facade, orchestrator, thread) = fixture();
        let task = facade
            .create_task(
                &orchestrator,
                TaskDraft {
                    verify: Some(forge_primitives::tasks::Verify::User),
                    evidence: Some(evidence_draft(Some("test-commit"), None)),
                    ..draft("the parked row", Some("reviewer"), Some("epic"))
                },
            )
            .expect("create");
        facade
            .update_task(
                &thread,
                &task.id,
                TaskPatch { status: Some(TaskStatus::Completed), ..TaskPatch::default() },
            )
            .expect("the row is there");

        match facade.update_task(
            &orchestrator,
            &task.id,
            TaskPatch { status: Some(TaskStatus::Canceled), ..TaskPatch::default() },
        ) {
            Err(TasksError::Refused(said)) => assert!(
                said.contains("withdrawing it needs `detail`"),
                "the refusal names the door's requirement: {said}",
            ),
            other => panic!("a bare cancel of a parked row is refused, got {other:?}"),
        }

        let withdrawn = facade
            .update_task(
                &orchestrator,
                &task.id,
                TaskPatch {
                    status: Some(TaskStatus::Canceled),
                    detail: Some("moot: landed via #2296".to_owned()),
                    ..TaskPatch::default()
                },
            )
            .expect("the row is there");
        assert_eq!(withdrawn.status, TaskStatus::Canceled, "the withdraw lands");
        assert_eq!(withdrawn.waiting_on, None, "the ask leaves the waiting set");
        assert_eq!(
            withdrawn.detail.as_deref(),
            Some("moot: landed via #2296"),
            "and the reason lands on the row",
        );
    }

    /// The live call that walked around the gate: clearing a user-bound
    /// row's verify while asking to complete it is refused by name, and
    /// the row keeps its gate - so the two-call path has no first step.
    #[test]
    fn a_clear_of_a_user_verify_is_refused_by_name() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let task = facade
            .create_task(
                &orchestrator,
                TaskDraft {
                    verify: Some(forge_primitives::tasks::Verify::User),
                    ..draft("the gated row", Some("reviewer"), Some("epic"))
                },
            )
            .expect("create");

        let refused = facade.update_task(
            &orchestrator,
            &task.id,
            TaskPatch {
                status: Some(TaskStatus::Completed),
                verify: Some(forge_primitives::tasks::Verify::None),
                ..TaskPatch::default()
            },
        );
        match refused {
            Err(TasksError::Refused(said)) => assert!(
                said.contains("an update cannot take that away"),
                "the refusal says the gate is not the update's to clear: {said}",
            ),
            other => panic!("the clear-and-complete call is refused, got {other:?}"),
        }
        let stored = ws.tasks_for_project("myproj");
        assert_eq!(
            stored[0].verify,
            Some(forge_primitives::tasks::Verify::User),
            "and the row keeps the gate",
        );
    }

    /// An estimate that is not a duration is refused with its own words,
    /// and nothing else in the patch moves: the caller hears the mistake
    /// instead of the value being dropped on the floor.
    #[test]
    fn an_unparseable_estimate_is_refused_and_moves_nothing() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let task = facade.create_task(&orchestrator, draft("before", None, None)).expect("create");
        let refused = facade.update_task(
            &orchestrator,
            &task.id,
            TaskPatch {
                subject: Some("after".to_owned()),
                estimate: Some("soonish".to_owned()),
                ..TaskPatch::default()
            },
        );
        assert_eq!(
            refused,
            Err(TasksError::BadEstimate("soonish".to_owned())),
            "the refusal names the words it could not read",
        );
        assert_eq!(
            ws.tasks_for_project("myproj")[0].subject,
            "before",
            "and no field moved on the refused write",
        );
        assert_eq!(
            facade.create_task(
                &orchestrator,
                TaskDraft { estimate: Some("tomorrow".to_owned()), ..draft("x", None, None) },
            ),
            Err(TasksError::BadEstimate("tomorrow".to_owned())),
        );
    }

    /// `ready` narrows to rows something can start - the one filter that
    /// leans on the board's derived mark rather than a stored field.
    #[test]
    fn ready_narrows_out_rows_something_holds() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let mut held = seeded_task("t-1", "held");
        held.owner = Some(SessionSlot::orchestrator("TestOrg", "myproj"));
        held.status = TaskStatus::InProgress;
        ws.seed_test_task(held);
        ws.seed_test_task(seeded_task("t-2", "free"));

        let ready = facade
            .list_tasks(&orchestrator, None, None, None, None, Some(true))
            .expect("the board");
        assert_eq!(ready.len(), 1, "only the free row is ready: {ready:?}");
        assert_eq!(ready[0].task.id, TaskId::from("t-2"));
        assert!(ready[0].marks.ready, "and it carries the mark it was filtered by");
    }

    /// Every field `tasks__update` can state moves, not just the two the
    /// other tests happen to use.
    #[test]
    fn a_patch_moves_every_field_it_can_state() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let task = facade.create_task(&orchestrator, draft("before", None, None)).expect("create");
        facade
            .update_task(
                &orchestrator,
                &task.id,
                TaskPatch {
                    subject: Some("after".to_owned()),
                    active_form: Some("doing".to_owned()),
                    detail: Some("why".to_owned()),
                    status: Some(TaskStatus::Waiting),
                    owner: Some("orchestrator".to_owned()),
                    parent: Some("epic".to_owned()),
                    links_add: vec![TaskLinkDraft {
                        kind: None,
                        label: None,
                        target: "PR #9".to_owned(),
                    }],
                    estimate: Some("2d".to_owned()),
                    rank: Some(3),
                    verify: Some(forge_primitives::tasks::Verify::User),
                    ..TaskPatch::default()
                },
            )
            .expect("the task is there to move");
        let stored = &ws.tasks_for_project("myproj")[0];
        assert_eq!(stored.subject, "after");
        assert_eq!(stored.active_form.as_deref(), Some("doing"));
        assert_eq!(stored.detail.as_deref(), Some("why"));
        assert_eq!(stored.status, TaskStatus::Waiting);
        assert_eq!(stored.owner.as_ref().map(SessionSlot::label), Some("orchestrator"));
        assert_eq!(stored.parent.as_ref().map(TaskId::as_str), Some("epic"));
        assert_eq!(
            stored.links.first().map(|l| l.target.as_str()),
            Some("PR #9"),
            "the stated artifact lands as a link",
        );
        assert_eq!(
            stored.estimate.as_ref().map(|e| e.words.as_str()),
            Some("2d"),
            "and the estimate keeps its words with its seconds parsed",
        );
        assert_eq!(stored.estimate.as_ref().map(|e| e.secs), Some(172_800));
        assert_eq!(stored.rank, Some(3), "rank moves");
        assert_eq!(stored.verify, Some(forge_primitives::tasks::Verify::User), "verify moves");
        assert!(
            stored.waiting_on.as_ref().is_some_and(|wait| wait.verification),
            "the same patch's waiting + verify=user minted the look park: {stored:?}",
        );

        // The same target twice stays one link, and remove takes it off.
        facade
            .update_task(
                &orchestrator,
                &task.id,
                TaskPatch {
                    links_add: vec![TaskLinkDraft {
                        kind: None,
                        label: None,
                        target: "PR #9".to_owned(),
                    }],
                    ..TaskPatch::default()
                },
            )
            .expect("the task is there");
        assert_eq!(
            ws.tasks_for_project("myproj")[0].links.len(),
            1,
            "a re-added target stays one link",
        );
        facade
            .update_task(
                &orchestrator,
                &task.id,
                TaskPatch { links_remove: vec!["PR #9".to_owned()], ..TaskPatch::default() },
            )
            .expect("the task is there");
        assert!(
            ws.tasks_for_project("myproj")[0].links.is_empty(),
            "remove takes it off by exact target",
        );
    }

    #[test]
    fn update_moves_a_task_owned_by_another_session() {
        let (ws, facade, orchestrator, thread) = fixture();
        // A child row: a completing root closes and archives (own test).
        let task =
            facade.create_task(&thread, draft("review this", None, Some("epic"))).expect("create");
        facade
            .update_task(
                &orchestrator,
                &task.id,
                TaskPatch {
                    status: Some(TaskStatus::Completed),
                    owner: Some("orchestrator".to_owned()),
                    ..TaskPatch::default()
                },
            )
            .expect("the orchestrator completes a thread's task");
        let stored = ws.tasks_for_project("myproj");
        assert_eq!(stored[0].status, TaskStatus::Completed, "the status moved");
        assert_eq!(
            stored[0].owner.as_ref().map(SessionSlot::label),
            Some("orchestrator"),
            "the owner moved to the orchestrator's label",
        );
    }

    /// A standing row's tick names the status it already holds. The commit
    /// path must still land it, bumping the version and the last-touch
    /// time, or an equal-values no-op guard would silence every standing
    /// row while its seat runs.
    #[test]
    fn a_same_status_tick_moves_the_row_and_its_last_touch() {
        let (ws, facade, orchestrator, _thread) = fixture();
        let mut standing = draft("standing sweep", None, None);
        standing.kind = Some(forge_primitives::tasks::TaskKind::Standing);
        standing.cadence = Some("1d".to_owned());
        let row = facade.create_task(&orchestrator, standing).expect("create");
        facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch { status: Some(TaskStatus::InProgress), ..TaskPatch::default() },
            )
            .expect("enter in progress");
        let before = ws.tasks_for_project("myproj")[0].clone();

        let ticked = facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch { status: Some(TaskStatus::InProgress), ..TaskPatch::default() },
            )
            .expect("a same-status tick lands");
        assert_eq!(ticked.status, TaskStatus::InProgress, "the status is unchanged");
        assert!(
            ticked.version > before.version,
            "the tick advances the version: {} -> {}",
            before.version,
            ticked.version,
        );
        assert!(
            ticked.updated_at > before.updated_at,
            "the tick advances the last touch: {:?} -> {:?}",
            before.updated_at,
            ticked.updated_at,
        );
    }

    /// **A hand-over wait lands through the production seam with its detail.**
    /// A questionless `kind: orchestrator` wait is the hand-over shape: the
    /// stored row carries the cut's words on `detail` and no question, so the
    /// sweep can tell custody from a block that needs an answer.
    #[test]
    fn a_hand_over_wait_lands_through_the_prod_facade() {
        let (ws, facade, orchestrator, thread) = fixture();
        let row = facade
            .create_task(&orchestrator, draft("the thread's cut", Some("reviewer"), None))
            .expect("create");
        let detail = "hand-over: head abc, branch b";
        facade
            .wait_task(
                &thread,
                &row.id,
                WaitingKind::Orchestrator,
                Some(detail.to_owned()),
                None,
                &[],
                None,
                row.version,
            )
            .expect("a questionless orchestrator wait is the hand-over shape");
        let stored = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        let wait = stored.waiting_on.as_ref().expect("the stored row holds the wait");
        assert_eq!(
            wait.kind,
            Some(WaitingKind::Orchestrator),
            "the hand-over wait keeps its orchestrator kind"
        );
        assert_eq!(wait.question, None, "the hand-over wait carries no question");
        assert_eq!(wait.detail.as_deref(), Some(detail), "the cut's own words ride the wait");
    }
}
