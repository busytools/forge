//! Task host-native tools - the project's live task list (`tasks__*`).
//!
//! forge owns the task list its sessions work from: a task is a declared
//! piece of work in flight, stored in the machine-local redb store (see
//! [`crate::store::tasks`]) and rendered by the Inspector's TASKS
//! section. The CLI's own task tools are gated per model and do not
//! survive a session, so forge does not use them.
//!
//! The tools (`tasks__create` / `tasks__update` / `tasks__list` /
//! `tasks__delete` / `tasks__claim` / `tasks__wait` / `tasks__answer`) are
//! ANY-CALLER, scoped to the caller's own project - a thread creating its
//! own subtasks is the normal case, and any session may move any task in
//! its project. `tasks__answer` is offered to both: the orchestrator
//! records any ask in its project, and a thread records an ask on a row it
//! holds. `tasks__approve`, `tasks__raise` and `tasks__policy` are
//! orchestrator-only and are not offered to a thread. Task-list mutations
//! are direct `Workspace` methods (state writes), not Command-bus
//! dispatches.
//!
//! - [`facade`] - the `TasksFacade` seam (prod over `Weak<Workspace>` +
//!   a mock for tool tests).

use std::sync::Arc;
use std::time::SystemTime;

use forge_primitives::tasks::{
    LinkKind, SnoozeUntil, Task, TaskId, TaskStatus, Waiting, WaitingKind,
};
use forge_tools::native::host::{HostTool, HostToolBlock, HostToolOutput, removed_record};
use futures::future::BoxFuture;
use serde_json::Value;

use crate::SessionSlot;
use crate::mcp::HostToolSet;
use crate::mcp::tasks::facade::{AskDraft, TaskDraft, TaskPatch, TasksError, TasksFacade};
use crate::tasks::{
    DEPENDENCY_WAIT_TIMER_REFUSAL, ORCHESTRATOR_WAIT_TIMER_REFUSAL, RESOURCE_WAIT_TIMER_REFUSAL,
};

pub(crate) mod facade;

/// Attach the task tools to an existing [`HostToolSet`]. Called for
/// BOTH orchestrator and thread sessions (tasks are any-caller), so
/// `build_forge_catalogue` invokes this unconditionally.
pub(crate) fn add_tools(
    builder: HostToolSet,
    facade: Arc<dyn TasksFacade>,
    slot: SessionSlot,
    orchestrator: bool,
) -> HostToolSet {
    let create = Create { facade: facade.clone(), slot: slot.clone() };
    let update = Update { facade: facade.clone(), slot: slot.clone() };
    let list = List { facade: facade.clone(), slot: slot.clone() };
    let get = Get { facade: facade.clone(), slot: slot.clone() };
    let delete = Delete { facade: facade.clone(), slot: slot.clone() };
    let claim = Claim { facade: facade.clone(), slot: slot.clone() };
    let wait = Wait { facade: facade.clone(), slot: slot.clone() };
    let answer = Answer { facade: facade.clone(), slot: slot.clone() };
    let builder = builder
        .tool(create)
        .tool(update)
        .tool(list)
        .tool(get)
        .tool(delete)
        .tool(claim)
        .tool(wait)
        .tool(answer);
    // `tasks__approve`, `tasks__raise` and `tasks__policy` are orchestrator-only:
    // only the orchestrator attests the user's recorded look, re-raises a user
    // wait, or writes a policy note. `tasks__answer` is offered to both - the
    // orchestrator records any ask in its project, and a thread records an ask
    // on a row it holds - and the facade enforces the holder rule.
    if orchestrator {
        builder
            .tool(Approve { facade: facade.clone(), slot: slot.clone() })
            .tool(Raise { facade: facade.clone(), slot: slot.clone() })
            .tool(Policy { facade, slot })
    } else {
        builder
    }
}

fn tool_error(text: String) -> HostToolOutput {
    HostToolOutput::error(text)
}

/// Format a `SystemTime` as a UTC RFC3339 string for tool output.
fn fmt_rfc3339(t: SystemTime) -> String {
    time::OffsetDateTime::from(t)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "unknown".to_owned())
}

/// The status as the schema spells it.
fn status_str(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Pending => "pending",
        TaskStatus::InProgress => "in_progress",
        TaskStatus::Waiting => "waiting",
        TaskStatus::Completed => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Canceled => "canceled",
    }
}

/// The artifact a caller read before links existed: the first
/// pull-request or path link, by its label when it has one.
fn artifact(task: &Task) -> Option<&str> {
    task.links
        .iter()
        .find(|l| matches!(l.kind, LinkKind::Pr | LinkKind::Path))
        .map(|l| l.label.as_deref().unwrap_or(l.target.as_str()))
}

/// Readable JSON for one task (the tool-output shape the LLM sees).
/// Absent optional fields are omitted rather than sent as null.
fn task_to_json(task: &Task) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("id".to_owned(), serde_json::json!(task.id.as_str()));
    map.insert("project".to_owned(), serde_json::json!(task.project_name));
    map.insert("subject".to_owned(), serde_json::json!(task.subject));
    map.insert("status".to_owned(), serde_json::json!(status_str(task.status)));
    map.insert("kind".to_owned(), serde_json::json!(kind_str(task.kind)));
    // An unclaimed task omits `owner` rather than writing a sentinel: a
    // caller that reads the field back and filters on it would otherwise
    // find none, and a session actually labelled `unclaimed` would read the
    // same as nobody.
    for (key, value) in [
        ("active_form", task.active_form.as_deref()),
        ("detail", task.detail.as_deref()),
        ("artifact", artifact(task)),
        ("estimate", task.estimate.as_ref().map(|e| e.words.as_str())),
        ("cadence", task.cadence.as_ref().map(|c| c.words.as_str())),
        ("parent", task.parent.as_ref().map(TaskId::as_str)),
        ("owner", task.owner.as_ref().map(SessionSlot::label)),
    ] {
        if let Some(value) = value {
            map.insert(key.to_owned(), serde_json::json!(value));
        }
    }
    for (key, value) in
        [("verify", task.verify.map(verify_str)), ("reserved", task.reserved.map(|_| "user"))]
    {
        if let Some(value) = value {
            map.insert(key.to_owned(), serde_json::json!(value));
        }
    }
    if let Some(attested) = &task.attested {
        map.insert(
            "attested".to_owned(),
            serde_json::json!({
                "evidence": attested.evidence,
                "at": fmt_rfc3339(attested.at),
            }),
        );
    }
    if let Some(request) = &task.request {
        map.insert("request".to_owned(), request_json(request));
    }
    // **A write's echo carries the wait it left.** The record every write
    // verb returns is the row as the write left it, so a park, a wait and
    // the deadline a call just wrote are confirmed by the answer itself
    // rather than a second read.
    if let Some(wait) = &task.waiting_on {
        map.insert(
            "waiting".to_owned(),
            waiting_json(wait, false, task.updated_at, SystemTime::now()),
        );
    }
    if let Some(evidence) = &task.evidence {
        map.insert(
            "evidence".to_owned(),
            serde_json::json!({
                "commit": evidence.commit,
                "repo": evidence.repo,
                "path": evidence.path,
                // A block stored before the write seams dropped blank
                // words reads the way a call states it: no quote at all,
                // through the one seam that defines a blank quote.
                "orchestrator_verified": forge_primitives::tasks::orchestrator_verification(
                    evidence.orchestrator_verified.as_deref()
                ),
                "excerpt": evidence.excerpt,
                // The wire's `verified at`: absent until the gate's check
                // passed, so an unchecked claim reads as unknown.
                "verified_at": evidence.verified_at.map(fmt_rfc3339),
                // Which repository that check read: the stated one, or the
                // project root the claim defaulted to.
                "verified_repo": evidence.verified_repo,
                "problem": evidence.problem,
            }),
        );
    }
    // `tasks__get` promises the row's links and its archive state: an
    // archived row that omitted `archived_at` read as a live terminal row,
    // and the evidence a completion rests on could not be followed.
    if !task.links.is_empty() {
        map.insert(
            "links".to_owned(),
            serde_json::json!(task.links.iter().map(link_json).collect::<Vec<_>>()),
        );
    }
    if let Some(archived_at) = task.archived_at {
        map.insert("archived_at".to_owned(), serde_json::json!(fmt_rfc3339(archived_at)));
    }
    map.insert("version".to_owned(), serde_json::json!(task.version));
    map.insert("created_at".to_owned(), serde_json::json!(fmt_rfc3339(task.created_at)));
    map.insert("updated_at".to_owned(), serde_json::json!(fmt_rfc3339(task.updated_at)));
    serde_json::Value::Object(map)
}

/// The kind as the tool schema spells it.
fn kind_str(kind: forge_primitives::tasks::TaskKind) -> &'static str {
    match kind {
        forge_primitives::tasks::TaskKind::Finite => "finite",
        forge_primitives::tasks::TaskKind::Standing => "standing",
    }
}

/// The link kind as the tool schema spells it.
fn link_kind_str(kind: LinkKind) -> &'static str {
    match kind {
        LinkKind::Spec => "spec",
        LinkKind::Plan => "plan",
        LinkKind::Issue => "issue",
        LinkKind::Pr => "pr",
        LinkKind::Branch => "branch",
        LinkKind::Path => "path",
        LinkKind::Other => "other",
    }
}

/// One link as the tool output reads it: where it points, what the
/// connector last saw, and when it was attached.
fn link_json(link: &forge_primitives::tasks::TaskLink) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("kind".to_owned(), serde_json::json!(link_kind_str(link.kind)));
    map.insert("target".to_owned(), serde_json::json!(link.target));
    for (key, value) in [("label", link.label.as_deref()), ("state", link.state.as_deref())] {
        if let Some(value) = value {
            map.insert(key.to_owned(), serde_json::json!(value));
        }
    }
    if let Some(check) = &link.last_check {
        map.insert(
            "last_check".to_owned(),
            serde_json::json!({
                "at": fmt_rfc3339(check.at),
                "changed_at": check.changed_at.map(fmt_rfc3339),
                "state": check.state,
                "head": check.head,
                "ci": check.ci,
                "problem": check.problem,
            }),
        );
    }
    map.insert("added_at".to_owned(), serde_json::json!(fmt_rfc3339(link.added_at)));
    serde_json::Value::Object(map)
}

/// The ask record as the tool output reads it: its kind, the question, its
/// options or class, and the value the answer returned.
fn request_json(request: &forge_primitives::tasks::Request) -> serde_json::Value {
    let ask_kind_str = |kind: forge_primitives::tasks::AskKind| match kind {
        forge_primitives::tasks::AskKind::Decision => "decision",
        forge_primitives::tasks::AskKind::Clarification => "clarification",
        forge_primitives::tasks::AskKind::Exception => "exception",
        forge_primitives::tasks::AskKind::Teaching => "teaching",
    };
    let mut map = serde_json::Map::new();
    map.insert("kind".to_owned(), serde_json::json!(ask_kind_str(request.kind)));
    map.insert("question".to_owned(), serde_json::json!(request.question));
    map.insert("options".to_owned(), serde_json::json!(request.options));
    if let Some(class) = &request.class {
        map.insert("class".to_owned(), serde_json::json!(class));
    }
    if let Some(answer) = &request.answer {
        map.insert(
            "answer".to_owned(),
            serde_json::json!({
                "value": match &answer.value {
                    forge_primitives::tasks::AnswerValue::Choice(choice) => {
                        serde_json::json!({ "choice": choice })
                    }
                    forge_primitives::tasks::AnswerValue::Text(text) => {
                        serde_json::json!({ "text": text })
                    }
                    forge_primitives::tasks::AnswerValue::Disposition(disposition) => {
                        serde_json::json!({ "disposition": disposition.as_str() })
                    }
                },
                "note": answer.note,
                "at": fmt_rfc3339(answer.at),
            }),
        );
    }
    serde_json::Value::Object(map)
}

/// The gate as the tool schema spells it.
fn verify_str(verify: forge_primitives::tasks::Verify) -> &'static str {
    match verify {
        forge_primitives::tasks::Verify::User => "user",
        forge_primitives::tasks::Verify::None => "none",
    }
}

fn format_tasks_error(err: &TasksError) -> String {
    match err {
        TasksError::UnknownCallerProject => {
            "couldn't resolve your project; is this session attached to a forge.toml project?"
                .to_owned()
        }
        TasksError::BadEstimate(words) => {
            format!("\"{words}\" is not a duration; use 30m, 2h, 1d or 1w")
        }
        TasksError::Refused(why) => {
            format!("the move was refused: {why}")
        }
        TasksError::NoSuchTask { id } => {
            format!("no task with id {id} in your project")
        }
        TasksError::TaskInAnotherProject { id, project } => {
            format!("task {id} exists in project {project}, not in your project")
        }
        TasksError::Unavailable => "couldn't load durable tasks this run (the forge log names \
                                     why), so this is not an empty board; rows may exist that \
                                     this run cannot see. Ask the user to restart forge to retry \
                                     the load."
            .to_owned(),
    }
}

struct Create {
    facade: Arc<dyn TasksFacade>,
    slot: SessionSlot,
}

impl HostTool for Create {
    fn name(&self) -> &'static str {
        "tasks__create"
    }

    fn description(&self) -> &'static str {
        "Declare a piece of live work in YOUR project's task list. `subject` is the row's text \
         and the only required field; `active_form` is the in-progress wording (\"Adding tests\" \
         for \"Add tests\"), shown while the task is running. `owner` is the label of the session \
         holding it - a thread's label, or \"orchestrator\" - and omitting it leaves the task unclaimed. \
         A orchestrator creating a row for a thread assigns it at creation: the thread's label in \
         `owner`, and the kick says not to claim it. A row left in the orchestrator's own hands \
         refuses the thread's `tasks__claim` while the orchestrator is live, and a row left in \
         progress under a seat that goes is chased as having no live owner once the board \
         marks it stale. \
         `parent` names another task in the same project this one belongs under, `estimate` a \
         duration, `rank` the queue order, `verify` whether completion waits on the user, \
         `links` the references it carries (issues, PRs, specs, paths), `detail` free prose. \
         `kind` is `finite` (the default) for work with a finish line, or `standing` for work \
         that never finishes - the watcher, a growth loop, a weekly sweep - which carries a \
         `cadence` (a duration like the estimate) instead of an estimate and is checked when \
         that cadence comes due rather than chased for overrun. A standing row is ticked \
         inside every pass: a `tasks__update` naming the same status refreshes its alive \
         signal, and the cadence check counts from that last touch, so ticking postpones the \
         cadence ask while the seat is live. A row whose work runs continuously should be \
         ticked inside each pass (inside the 4h stale window); a scheduled row that runs \
         weekly will read stale between passes by design. \
         `status` defaults to pending. A row whose deliverable IS the user's own read or \
         decision - a report the user asked to read, a verdict the user asked to give - is \
         minted `verify: \"user\"` explicitly: it ends parked on the user, and the board's \
         approve is what completes it. Only the orchestrator mints this gate; a thread asks its \
         orchestrator for it instead. The gate is minted on the row that owes the look; an \
         epic's `verify: \"user\"` governs the epic's own completion, and a child never \
         inherits it - a child that owes no look completes on its own terms. `reserved: \
         \"user\"` reserves the pick for the user: the drive leaves it, it never reads \
         ready, and no seat's claim takes it. Returns the stored task \
         with its id (use it with tasks__update / tasks__delete). Any session in the project \
         may call this."
    }

    fn input_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "subject": {
                    "type": "string",
                    "description": "The task's row text: one line, the what, and nothing \
                                    more - the why goes in `detail`.",
                },
                "active_form": {
                    "type": "string",
                    "description": "The in-progress wording, shown while the task is running.",
                },
                "detail": {
                    "type": "string",
                    "description": "Free prose: the why. Keep the row a pointer: target about \
                                    2-4 KB and stay under about 5,200 characters for margin - a \
                                    detail past about 5,500 characters (the measured cut was near \
                                    5,650) can be silently tail-cut on the board, and the create \
                                    still succeeds while the returned row - the row as the write \
                                    left it - carries the same cut; check its length and last line; \
                                    move long material to a file the row names (a `links` path or \
                                    the path in `detail`), and `tasks__get` after a large write \
                                    before believing it.",
                },
                "status": {
                    "type": "string",
                    "enum": ["pending", "in_progress", "waiting", "completed", "failed", "canceled"],
                    "description": "Where the task starts. Defaults to pending, the board's \
                                    Backlog: work kept to look at later, not by itself an \
                                    assignment. The drive nudges the orchestrator about unowned ready \
                                    work, so take ownership to set one aside. A `waiting` start \
                                    needs `verify: \"user\"`: that row parks on its look, and \
                                    `tasks__approve` records it. Any other row started in \
                                    `waiting` is refused: create it in `pending` with its \
                                    `owner`, then state the wait with `tasks__wait`.",
                },
                "owner": {
                    "type": "string",
                    "description": "The label of the session holding the task, in your project \
                                    (\"orchestrator\" for the orchestrator). Omit for unclaimed.",
                },
                "parent": {
                    "type": "string",
                    "description": "The id of the task this one belongs under, in the same \
                                    project; a full id or any unique prefix of one.",
                },
                "estimate": {
                    "type": "string",
                    "description": "A duration estimate (e.g. \"1d\").",
                },
                "kind": {
                    "type": "string",
                    "enum": ["finite", "standing"],
                    "description": "Finite work with a finish line (the default), or standing \
                                    work that never finishes and is checked on a cadence.",
                },
                "cadence": {
                    "type": "string",
                    "description": "A standing row's check interval as a duration (e.g. \
                                    \"1d\"): when it comes due the row is asked whether it is \
                                    still doing its job.",
                },
                "rank": {
                    "type": "integer",
                    "description": "Queue order; lower reads first.",
                },
                "verify": {
                    "type": "string",
                    "enum": ["user", "none"],
                    "description": "Whether the row's own completion waits on the user's look. \
                                    The gate is minted on the row; a child never inherits \
                                    its epic's. A row whose deliverable IS the user's own \
                                    read or decision states `user`; anything else owes no \
                                    look, even under a `user` epic. The gate is the orchestrator's \
                                    to mint; a thread asks its orchestrator instead.",
                },
                "reserved": {
                    "type": "string",
                    "enum": ["user"],
                    "description": "Set `user` to reserve this pick for the user: the drive \
                                    leaves a reserved row for them, and no claim takes it.",
                },
                "links": {
                    "type": "array",
                    "description": "References this row carries: a spec, a plan, an issue, a PR, \
                                    a branch, a path. The kind is derived from the target when \
                                    omitted.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "kind": {
                                "type": "string",
                                "enum": ["spec", "plan", "issue", "pr", "branch", "path", "other"],
                            },
                            "label": { "type": "string" },
                            "target": { "type": "string" },
                        },
                        "required": ["target"],
                    },
                },
                "evidence": {
                    "type": "object",
                    "description": "What the completion will rest on. `commit` is a sha the \
                                    repository must hold; `path` a file that must exist at that \
                                    commit (or at HEAD when no commit is named); `repo` is the \
                                    absolute path of the git repository both are checked in - \
                                    the project's own root when omitted, and a path inside a \
                                    repository resolves to the repository git finds there - so \
                                    an artifact living in another repository names it there; \
                                    `orchestrator_verified` is \
                                    the project orchestrator's own verification, in words, for an \
                                    artifact the gate cannot check mechanically (a non-git \
                                    artifact) - only the orchestrator seat may state it. `excerpt` is a \
                                    bounded output sample for the reader - it is never the claim \
                                    itself. A row cannot complete without one of the claim \
                                    forms.",
                    "properties": {
                        "commit": { "type": "string" },
                        "repo": { "type": "string" },
                        "path": { "type": "string" },
                        "orchestrator_verified": { "type": "string" },
                        "excerpt": { "type": "string" },
                    },
                    "additionalProperties": false,
                },
            },
            "required": ["subject"],
            "additionalProperties": false,
        })
    }

    fn call(&self, input: Value) -> BoxFuture<'_, HostToolOutput> {
        Box::pin(async move {
            let draft: TaskDraft = match serde_json::from_value(input) {
                Ok(draft) => draft,
                Err(err) => return tool_error(format!("invalid arguments: {err}")),
            };
            match self.facade.create_task(&self.slot, draft) {
                Ok(task) => match serde_json::to_string_pretty(&task_to_json(&task)) {
                    Ok(json) => HostToolOutput::text(json),
                    Err(err) => tool_error(format!("response serialization failed: {err}")),
                },
                Err(err) => tool_error(format_tasks_error(&err)),
            }
        })
    }
}

struct Update {
    facade: Arc<dyn TasksFacade>,
    slot: SessionSlot,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateArgs {
    id: String,
    /// The pinned derive refuses leftovers beside a flatten
    /// (`serde_derive` 1.0.229's `collected_deny_unknown_fields`), though
    /// serde documents the combination as unsupported; the refusal test
    /// reds if a bump stops honouring it.
    #[serde(flatten)]
    patch: TaskPatch,
}

impl HostTool for Update {
    fn name(&self) -> &'static str {
        "tasks__update"
    }

    fn description(&self) -> &'static str {
        "Change a task in YOUR project by id, stating only the fields to move - everything else \
         is left alone. A write that names no movable field at all - only `id` and `version` - \
         is refused rather than landed as a no-op: the total loss reads as an error, never as \
         an unchanged row. A partial payload is a legal write. `detail` replaces the row's \
         whole detail rather than appending to it: send the full intended text - `tasks__get` \
         first if unsure - and check the returned record's detail against what you sent (its \
         length and last line). Keep a row a pointer: target about 2-4 KB and stay under about \
         5,200 characters for margin - a `detail` past about 5,500 characters (the measured \
         cut was near 5,650) can be silently tail-cut on the board, and the write still \
         succeeds and bumps the version while the returned record - the row as the write left \
         it - carries the same cut. Move long material to a file the row names (a `links` path \
         or the path in `detail`), and `tasks__get` after a large write before believing it. \
         Pass \
         `version` with the version \
         you read and a write that would land \
         on a row another writer has since changed is refused with the current version, so a \
         lost update is visible. `status` is the usual one (pending / in_progress / waiting / \
         completed / failed / canceled), and `owner` takes a session label (\"orchestrator\" for the \
         orchestrator) or the label of a thread. Pending is the board's Backlog: work kept to look at later, not by \
         itself an assignment and not a promise to start. A pending row that reads ready and \
         unowned is dispatchable; take ownership to set it aside. \
         The board is for running work: a landed row with no children and \
         no epic above it is DELETED in the same pass (tasks__delete), never left completed; \
         a landed row under an epic - open or already terminal - is completed and left \
         terminal, because the epic reads `to close` only once every child is terminal (a \
         verify=user child parks in waiting on the user and counts only once the user \
         approves); and completing the epic's ROOT row closes it and archives the whole \
         tree. The thread lives until the purpose it was spawned for is \
         finished (or the user ends it, or the cut closes; a refused or abandoned \
         cut releases its thread even while a PR from it is open) - for a cut, \
         its purpose includes every PR it produced, the project PR in its own \
         repository that carries the reviewed head and any PR in another \
         repository it opened or submitted (an upstream or third-party PR), \
         merged or closed. Completing its row or merging its project PR is not \
         the purpose finishing, and a live thread with an unfinished purpose is \
         not a despawn candidate whether or not it holds a row: the thread itself \
         holds a row it owns on a `tasks__wait` `kind: resource` wait naming that \
         open PR in `detail`, or stays live without a row. A thread whose output \
         is not a PR, and that is not a long-running thread, finishes at hand-over \
         when it has no cut with an open PR. For a long-running thread - a loop, \
         watcher, steward or long-lived reviewer - the purpose ends only when the \
         user ends it or says it is no longer wanted. For a cut not yet pushed in \
         a project with no override, the push itself waits on the user's word, \
         and a refusal closes the cut; for a PR already in hand under no override, \
         the user's word gates the merge; a refusal closes the cut. A child of an epic \
         completes when its \
         deliverable is out - for a change, the thread's hand-over is the local head; a \
         verify=user child is completed by the user's approve, before the merge, and a \
         child whose cut carries no look gate completes at the cut's merge, or is \
         canceled with the close's verdict when the cut closes without merging, with \
         the evidence; for a report or a sweep, concluded means it is handed over. A child \
         the cut abandons or supersedes is canceled by the orchestrator with the close's verdict, \
         named on the row. \
         **A move to \
         `completed` needs `evidence`**: a `commit` the repository `repo` names holds - the \
         commit alone is a claim forge checks - or a `path` at that commit (at HEAD when no \
         commit is named), with an `excerpt` for the reader; `repo` is an absolute path to the \
         git repository both are checked in, the row's project root when it names none; or \
         `orchestrator_verified`, the project orchestrator's own \
         verification in words for an artifact the gate cannot check mechanically (a non-git \
         artifact), which only the orchestrator seat may state. forge checks the \
         claim on the move: a completion with no claim at all is refused, and a commit or \
         path the repository cannot back is refused rather than landed - a orchestrator's \
         `orchestrator_verified` stands for an artifact the check cannot reach, so that check does \
         not run for it. Being committed is not the claim; what this move states is. \
         Any session in the \
         project may move any of its tasks, so a orchestrator can \
         complete a thread's task and a thread can put a row it holds into waiting - except \
         that a row whose claim is the project orchestrator's verification (`orchestrator_verified`) completes \
         only from the orchestrator's seat, or by the user's own approve, and only the orchestrator may \
         restate that evidence block; only the project orchestrator may change the owner of a \
         row waiting on a user ask - it may take the row over with `owner: \"orchestrator\"` or \
         reassign it to another owner; an update from any other seat naming another owner on \
         such a row is refused; a \
         thread asks its \
         orchestrator to complete the row, or to restate the claim with the artifact. A row \
         waiting on the user's own look cannot be completed here: the board's approve completes \
         it, and a cancel of a row waiting on the user is the withdraw door once the ask has \
         gone moot: it needs `detail`, the reason the ask is withdrawn, which lands on the row, \
         and a cancel stating none - or only what the row already says - is refused. A `due` \
         and `default` ride a wait the row keeps: a move that takes the row off `waiting` \
         refuses the pair rather than write a deadline the same move drops. A \
         `verify: \"user\"` row reaches the look two ways: completing it, which parks the \
         completion on the look, or a move into `waiting` on a row holding no wait, which \
         mints the same park; a row that still holds its wait is revived with that wait, \
         not returned to the look; `tasks__approve` records the user's look, quoted, and \
         completes the row. A status-only move into `waiting` on a row holding no wait and \
         without the gate is refused: a waiting row holds a wait, and the wait is stated by \
         `tasks__wait`, never by the status alone. Any \
         other move off `waiting` drops the wait the row held - except a completion on a row \
         whose completion waits on the user: while it is waiting on something else the gate \
         would trade that wait for a look park, so the completion is refused by name; move it \
         off waiting first, then complete it. A move back into `waiting` revives the wait the row \
         still holds: its spend and the person's quieting do not survive, its start is \
         restamped, its words and question stay, and a `due` stated with the move replaces the \
         old deadline (a spent one is cleared when the move states none). When the row you end \
         is named by another row's dependency wait, the core removes it from that wait's \
         blocker set in the same pass: a row whose last blocker went has its wait cleared and \
         returns to pending, and one with blockers left keeps waiting on the rest. \
         `verify: \"user\"` \
         may be set here by the orchestrator, but not taken away: a row carrying `user` keeps that \
         gate until the user's approve, so clearing it is refused rather than taken as a way \
         around the look. Only the orchestrator mints this gate; a thread asks its orchestrator for \
         it instead. \
         The gate is minted on the row, never inherited from its epic, so reparenting changes \
         no gate. A task is \
         named by its full id or any unique prefix of one; an exact id wins over any longer id \
         that starts with it, and a prefix matching more than one row is refused with the \
         matching rows named. An unknown id is an error, not a no-op. Returns the task as the \
         write left it."
    }

    fn input_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "The task id to change, or any unique prefix of one.",
                },
                "version": {
                    "type": "integer",
                    "description": "The row's version as you read it. Required: a version the \
                                    row is no longer at refuses the write and names the current \
                                    one, so a lost update is visible instead of overwriting \
                                    another writer.",
                },
                "subject": {
                    "type": "string",
                    "description": "New row text: one line, the what - the why goes in `detail`.",
                },
                "active_form": {
                    "type": "string",
                    "description": "New in-progress wording.",
                },
                "detail": {
                    "type": "string",
                    "description": "Replaces the row's whole `detail`; it is not appended - \
                                    send the full intended text (`tasks__get` first if unsure) \
                                    and check the returned record's detail against what you sent \
                                    (its length and last line). Keep the row a pointer: target \
                                    about 2-4 KB and stay under about 5,200 characters for margin \
                                    - a detail past about 5,500 characters (the measured cut was \
                                    near 5,650) can be silently tail-cut on the board, and the \
                                    write still succeeds and bumps the version while the \
                                    returned record - the row as the write left it - carries the \
                                    same cut; move long material to a file the row names (a \
                                    `links` path or the path in `detail`), and `tasks__get` after \
                                    a large write before believing it.",
                },
                "status": {
                    "type": "string",
                    "enum": ["pending", "in_progress", "waiting", "completed", "failed", "canceled"],
                    "description": "The task's new status. `completed` is not a resting state \
                                    for a landed row with no children and no epic above it: \
                                    it is deleted in the same pass. A landed row under an \
                                    epic - open or already terminal - stays completed and \
                                    terminal so the epic can read `to close`; a verify=user \
                                    row parks in waiting on the user first. A child of an \
                                    epic completes when its deliverable is out - for a \
                                    change, the thread's hand-over is the local head; a \
                                    verify=user child is completed by the user's approve, \
                                    before the merge, and a child whose cut carries no look \
                                    gate completes at the cut's merge, or is canceled with \
                                    the close's verdict when the cut closes without merging, \
                                    with the evidence; for a report or a sweep, concluded means it \
                                    is handed over. A child the cut abandons or supersedes \
                                    is canceled by the orchestrator with the close's verdict, named \
                                    on the row. \
                                    Being committed is not the claim; the `evidence` this move \
                                    states is. Moving a row minted `verify: \"user\"` to \
                                    `waiting` on a row holding no wait mints the look park \
                                    `tasks__approve` records; a row that still holds its wait \
                                    is revived with that wait, not returned to the look. A \
                                    status-only move into `waiting` on a row holding no wait \
                                    and without the gate is refused, because the wait is \
                                    stated by `tasks__wait`, never by the status alone.",
                },
                "owner": {
                    "type": "string",
                    "description": "The label of the session now holding the task. Only the \
                                    project orchestrator may change the owner of a row waiting \
                                    on a user ask - it may take the row over with \
                                    `owner: \"orchestrator\"` or reassign it to another owner; \
                                    an update from any other seat naming another owner on such \
                                    a row is refused.",
                },
                "parent": {
                    "type": "string",
                    "description": "The id of the task this one now belongs under, or any \
                                    unique prefix of one.",
                },
                "rank": { "type": "integer", "description": "New queue order; lower reads first." },
                "verify": {
                    "type": "string",
                    "enum": ["user", "none"],
                    "description": "Whether the row's own completion waits on the user's look. \
                                    Can be set here by the orchestrator; a thread asks its orchestrator \
                                    instead. A `user` gate is the user's to clear: an update \
                                    cannot clear it. The gate is minted on the row, so moving \
                                    the row changes nothing.",
                },
                "parked": {
                    "type": "boolean",
                    "description": "Mark a waiting row's wait as parked by design - the user's \
                                    own deferral - so the chase leaves it alone; the drive \
                                    leaves a parked user ask alone until its `due` passes and \
                                    runs its default past it, while a parked look stays exempt \
                                    past its due and never runs a default; an unparked look's \
                                    due default still runs (`escalate`/`reask` send the \
                                    orchestrator a message and spend or re-arm the deadline; \
                                    `expire` cancels the row) but the look never becomes a \
                                    due-initiated direct ask and keeps its own approve/send-back \
                                    path; a snoozed look is not named in the drive's nudge and \
                                    no thread is nudged for it while its snooze holds. Only a \
                                    waiting row takes it, \
                                    and only the project orchestrator writes it: the park \
                                    records a deferral the orchestrator heard. A parked wait \
                                    keeps the `due` it holds; a fresh period is stated with \
                                    `parked: false` and the new `due`/`default` in the same \
                                    write, then the wait is parked again. Re-stating the same \
                                    wait on a row that has \
                                    not ended keeps it; a wait whose blocker set, words, ask or \
                                    deadline changed clears it, and a restate on a row that has \
                                    ended starts a fresh ask.",
                },
                "links_add": {
                    "type": "array",
                    "description": "Links to attach; a target already on the row is left alone.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "kind": {
                                "type": "string",
                                "enum": ["spec", "plan", "issue", "pr", "branch", "path", "other"],
                            },
                            "label": { "type": "string" },
                            "target": { "type": "string" },
                        },
                        "required": ["target"],
                    },
                },
                "links_remove": {
                    "type": "array",
                    "description": "Links to take off, by exact target.",
                    "items": { "type": "string" },
                },
                "evidence": {
                    "type": "object",
                    "description": "The completion's claim: `commit` (a sha the repository must \
                                    hold), `path` (a file that must exist at that commit, or at \
                                    HEAD when no commit is named), `repo` (the absolute path of \
                                    the git repository the commit and path are checked in - the \
                                    project's own root when omitted, and a path inside a \
                                    repository resolves to the repository git finds there - so \
                                    an artifact living in another repository names it here), \
                                    `orchestrator_verified` (the \
                                    project orchestrator's own verification, in words, for an artifact \
                                    the gate cannot check mechanically - a non-git artifact; \
                                    only the orchestrator seat may state it, and the mechanical check \
                                    is skipped when it is present), and `excerpt` (a bounded \
                                    sample of the output, for the reader). A move to completed \
                                    is refused while the claim is missing or does not check out; \
                                    restating the claim clears its last verdict.",
                    "properties": {
                        "commit": { "type": "string" },
                        "repo": { "type": "string" },
                        "path": { "type": "string" },
                        "orchestrator_verified": { "type": "string" },
                        "excerpt": { "type": "string" },
                    },
                    "additionalProperties": false,
                },
                "due": {
                    "type": "string",
                    "description": "A deadline for the row's current wait (\"30m\", \"2h\", \
                                    \"1d\"), which must be an unparked wait on the person: a \
                                    write that leaves the wait parked, or parks it in the same \
                                    write, takes no new `due`/`default` and keeps the `due` the \
                                    wait holds; the project orchestrator sends `parked: false` \
                                    with the new `due`/`default` in the same write to state a \
                                    fresh period, then parks again. \
                                    It arrives with `default` or not at all; a look takes one as \
                                    any unparked wait on the person does, and a move that takes \
                                    the row off `waiting` refuses the pair.",
                },
                "default": {
                    "type": "string",
                    "enum": ["escalate", "expire", "reask"],
                    "description": "The NAMED default that runs when `due` passes on a wait on \
                                    the person, parked or unparked (a parked look never runs \
                                    one; an unparked look's due default still runs \
                                    (`escalate`/`reask` send the orchestrator a message and \
                                    spend or re-arm the deadline; `expire` cancels the row) \
                                    but the look never becomes a due-initiated direct ask): \
                                    escalate tells the orchestrator the wait went \
                                    unanswered and, for an ask, the direct ask is owed; expire \
                                    ends the row canceled with the reason and keeps the \
                                    record; reask re-notifies the orchestrator, re-arms the \
                                    deadline and, for an ask, owes the direct ask the same \
                                    way. There is no approve default.",
                },
                "estimate": { "type": "string", "description": "A duration estimate." },
            },
            "required": ["id", "version"],
            "additionalProperties": false,
        })
    }

    fn call(&self, input: Value) -> BoxFuture<'_, HostToolOutput> {
        Box::pin(async move {
            let args: UpdateArgs = match serde_json::from_value(input) {
                Ok(args) => args,
                Err(err) => return tool_error(format!("invalid arguments: {err}")),
            };
            // Every write names the version it read: an update that skipped
            // the check could silently overwrite another writer's move.
            if args.patch.version.is_none() {
                return tool_error(
                    "a write names the version it read: pass `version`, the row's version as \
                 tasks__list or tasks__get returned it"
                        .to_owned(),
                );
            }
            match self.facade.update_task(&self.slot, &TaskId::from(args.id.as_str()), args.patch) {
                Ok(task) => match serde_json::to_string_pretty(&task_to_json(&task)) {
                    Ok(json) => HostToolOutput::text(json),
                    Err(err) => tool_error(format!("response serialization failed: {err}")),
                },
                Err(err) => tool_error(format_tasks_error(&err)),
            }
        })
    }
}

struct List {
    facade: Arc<dyn TasksFacade>,
    slot: SessionSlot,
}

/// How many rows a list answer carries when the caller states no limit.
const DEFAULT_LIST_LIMIT: usize = 20;

/// The most a caller may ask a list answer to carry. A stated limit above
/// this is clamped rather than honoured: one poll must not put a project's
/// whole history back through the model's context.
const MAX_LIST_LIMIT: usize = 100;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    status: Option<TaskStatus>,
    #[serde(default)]
    kind: Option<forge_primitives::tasks::TaskKind>,
    #[serde(default)]
    ready: Option<bool>,
    #[serde(default)]
    detail: Option<bool>,
    #[serde(default)]
    limit: Option<usize>,
}

fn waiting_kind_str(kind: WaitingKind) -> &'static str {
    match kind {
        WaitingKind::User => "user",
        WaitingKind::Dependency => "dependency",
        WaitingKind::Resource => "resource",
        WaitingKind::Orchestrator => "orchestrator",
    }
}

/// The statuses a default read leaves out: a completed or canceled row
/// is history, not work in play.
fn is_finished(status: TaskStatus) -> bool {
    matches!(status, TaskStatus::Completed | TaskStatus::Canceled)
}

/// The closing line a default read writes when it withheld finished
/// rows: how many, by status, and the door that reads them. Nothing is
/// dropped silently.
fn withheld_line(withheld: &[crate::board::BoardRow]) -> Option<String> {
    let count =
        |status: TaskStatus| withheld.iter().filter(|row| row.task.status == status).count();
    let mut tally = Vec::new();
    let mut doors = Vec::new();
    for (status, spelled) in
        [(TaskStatus::Completed, "completed"), (TaskStatus::Canceled, "canceled")]
    {
        let rows = count(status);
        if rows > 0 {
            tally.push(format!("{rows} {spelled}"));
            doors.push(format!("status: \"{spelled}\""));
        }
    }
    let total: usize = withheld.len();
    if total == 0 {
        return None;
    }
    let noun = if total == 1 { "row" } else { "rows" };
    let pronoun = if total == 1 { "it" } else { "them" };
    Some(format!(
        "{total} finished {noun} withheld by status: {}. Pass {} to read {pronoun}. A finished \
         row archives a day after it ended and leaves this read entirely; `tasks__get` by its id \
         returns it whole, archived rows included.",
        tally.join(", "),
        doors.join(" or "),
    ))
}

/// The board's marks in the order the description names them.
fn mark_names(marks: crate::board::Marks) -> Vec<&'static str> {
    let mut names = Vec::new();
    for (on, name) in [
        (marks.ready, "ready"),
        (marks.in_review, "in_review"),
        (marks.overdue, "overdue"),
        (marks.stale, "stale"),
        (marks.to_close, "to_close"),
    ] {
        if on {
            names.push(name);
        }
    }
    names
}

/// One wait as the tool output reads it: its kind, its words, the task or
/// tasks or ask it names, and the deadline it carries. `compact` is the list
/// row's size: it leaves the words out, because the List description
/// reserves the detail prose for `detail: true` and tasks__get.
fn waiting_json(
    wait: &Waiting,
    compact: bool,
    updated_at: SystemTime,
    now: SystemTime,
) -> serde_json::Value {
    let mut waiting = serde_json::json!({
        "kind": wait.kind.map(waiting_kind_str),
        "on": wait.on.iter().map(TaskId::as_str).collect::<Vec<_>>(),
        "verification": wait.verification,
        "parked": wait.parked,
    });
    if !compact && let Some(object) = waiting.as_object_mut() {
        object.insert("detail".to_owned(), serde_json::json!(wait.detail));
    }
    // An answer wait's question rides the row; a hand-over wait carries its
    // words in `detail`.
    if let Some(question) = &wait.question
        && let Some(object) = waiting.as_object_mut()
    {
        object.insert("question".to_owned(), serde_json::json!(question));
    }
    // **A wait's deadline travels flat and resolved.** The write side
    // takes a duration (`due`) plus a named default, and the stored wait
    // keeps the resolved instant; the read hands that instant back as
    // `due_at`, the same RFC 3339 shape `created_at` and `verified_at`
    // carry, with the default beside it and `ran_at` when a default's
    // run is recorded - `escalate` records it and stays waiting, an
    // `expire` cancels the row and records `expired_at` instead. Absent
    // together when no deadline was recorded, the same rule every
    // optional field here follows.
    if let Some(deadline) = wait.due
        && let Some(object) = waiting.as_object_mut()
    {
        object.insert("due_at".to_owned(), serde_json::json!(fmt_rfc3339(deadline.at)));
        object.insert("default".to_owned(), serde_json::json!(deadline.default.as_str()));
        if let Some(ran_at) = deadline.ran_at {
            object.insert("ran_at".to_owned(), serde_json::json!(fmt_rfc3339(ran_at)));
        }
    }
    // **A spent wait reads spent.** `expire_ask` leaves the wait on the
    // canceled row with this stamp, so a timer that ran cannot serialize
    // like one still ahead. The other wait markers - its start (`since`),
    // the chase's own marker (`replan`) and the person's seen stamp
    // (`acknowledged_at`) - stay off the echo: the board draws their effect
    // as marks, and none is a field a caller writes. The re-raise stamp
    // (`raised_at`), written through `tasks__raise`, is echoed below, and so
    // is the person's `snoozed`: an orchestrator reading the row can tell a
    // re-raised or snoozed ask from one never raised or active.
    if let Some(expired_at) = wait.expired_at
        && let Some(object) = waiting.as_object_mut()
    {
        object.insert("expired_at".to_owned(), serde_json::json!(fmt_rfc3339(expired_at)));
    }
    // A re-raise reads back on the echo so the orchestrator can see when a
    // wait was last put in front of the person.
    if let Some(raised_at) = wait.raised_at
        && let Some(object) = waiting.as_object_mut()
    {
        object.insert("raised_at".to_owned(), serde_json::json!(fmt_rfc3339(raised_at)));
    }
    // **The person's snooze reads its live state.** The echo carries the
    // live state and RFC3339 instants, mirroring the wait's other times:
    // `until` - a time or `"activity"` - `since`, and `active`, whether the
    // deferral still holds at the read's clock, so a reader can tell a quiet
    // ask from an active one without deriving it from marks.
    if let Some(snoozed) = wait.snoozed
        && let Some(object) = waiting.as_object_mut()
    {
        let until = match snoozed.until {
            SnoozeUntil::At(at) => serde_json::json!({ "at": fmt_rfc3339(at) }),
            SnoozeUntil::Activity => serde_json::json!("activity"),
        };
        object.insert(
            "snoozed".to_owned(),
            serde_json::json!({
                "until": until,
                "since": fmt_rfc3339(snoozed.since),
                "active": crate::tasks::snooze_active(wait, updated_at, now),
            }),
        );
    }
    waiting
}

/// One board row as the tool output reads it: the record, what the board
/// derived, and the wait it is sitting on.
fn board_row_to_json(row: &crate::board::BoardRow) -> serde_json::Value {
    let mut map = match task_to_json(&row.task) {
        serde_json::Value::Object(map) => map,
        other => return other,
    };
    map.insert("worked".to_owned(), serde_json::json!(crate::board::fmt_secs(row.worked_secs)));
    map.insert(
        "updated_ago".to_owned(),
        serde_json::json!(crate::board::fmt_secs(row.updated_secs_ago)),
    );
    map.insert("marks".to_owned(), serde_json::json!(mark_names(row.marks)));
    if let Some((done, total)) = row.rollup {
        map.insert("rollup".to_owned(), serde_json::json!(format!("{done}/{total}")));
    }
    if let Some(parent_subject) = &row.parent_subject {
        map.insert("parent_subject".to_owned(), serde_json::json!(parent_subject));
    }
    map.insert(
        "blocks".to_owned(),
        serde_json::json!(row.blocks.iter().map(TaskId::as_str).collect::<Vec<_>>()),
    );
    serde_json::Value::Object(map)
}

/// One board row at the size a first orientation reads it: identity, the
/// state it is in, what it is waiting on, what the board derives, its
/// estimate or cadence, and whether its evidence has been checked.
///
/// Everything else - the brief, the links, the hierarchy, the worked time,
/// the history - is the detail verb's, so a list answer stays deliverable
/// however busy the project is.
fn board_row_compact(row: &crate::board::BoardRow) -> serde_json::Value {
    let task = &row.task;
    let mut map = serde_json::Map::new();
    map.insert("id".to_owned(), serde_json::json!(task.id.as_str()));
    map.insert("subject".to_owned(), serde_json::json!(task.subject));
    map.insert("status".to_owned(), serde_json::json!(status_str(task.status)));
    map.insert("kind".to_owned(), serde_json::json!(kind_str(task.kind)));
    for (key, value) in [
        ("estimate", task.estimate.as_ref().map(|e| e.words.as_str())),
        ("cadence", task.cadence.as_ref().map(|c| c.words.as_str())),
        ("owner", task.owner.as_ref().map(SessionSlot::label)),
    ] {
        if let Some(value) = value {
            map.insert(key.to_owned(), serde_json::json!(value));
        }
    }
    map.insert("marks".to_owned(), serde_json::json!(mark_names(row.marks)));
    if let Some(wait) = &task.waiting_on {
        map.insert(
            "waiting".to_owned(),
            waiting_json(wait, true, task.updated_at, SystemTime::now()),
        );
    }
    if let Some(evidence) = &task.evidence {
        map.insert("evidence".to_owned(), serde_json::json!(evidence_state(evidence)));
    }
    if !row.blocks.is_empty() {
        map.insert(
            "blocks".to_owned(),
            serde_json::json!(row.blocks.iter().map(TaskId::as_str).collect::<Vec<_>>()),
        );
    }
    serde_json::Value::Object(map)
}

/// The board's compact state word: `verified`, `failed` or `unchecked`.
/// `verified` covers both what the stamp covers - a passed check of the
/// artifact, and the project orchestrator's word for one the check cannot reach -
/// because a orchestrator-vouched completion is stamped like any other. `failed`
/// is unreachable unless the store is hand-edited: a refusal refuses the
/// move and never lands on the row, so a live row reads `verified` or
/// `unchecked`. Which form verified it is on the block, and the block
/// reaches the detail read and the socket's board rows - the compact list
/// and its `tasks__list` answer carry this word alone.
fn evidence_state(evidence: &forge_primitives::tasks::Evidence) -> &'static str {
    match (&evidence.verified_at, &evidence.problem) {
        (Some(_), _) => "verified",
        (None, Some(_)) => "failed",
        (None, None) => "unchecked",
    }
}

impl HostTool for List {
    fn name(&self) -> &'static str {
        "tasks__list"
    }

    fn description(&self) -> &'static str {
        "List the board of YOUR project. The answer is an envelope: `rows`, then `returned` (how \
         many this answer carries), `total` (how many the filters match), `truncated` (true \
         when `returned` is smaller), and `narrow`, the doors that cut it down. The default \
         limit is 20 and the most a caller may ask for is 100, so an answer always fits. \
         Each row is compact: id, subject, status, kind, owner, the wait it is on (when a \
         deadline is recorded: `due_at`, its named `default`, `ran_at` when a default's run \
         is recorded, and `expired_at` when an expiry spent it), the five \
         marks (ready, in_review, overdue, stale, to_close), its estimate or cadence, \
         `blocks` (the ids of the live rows waiting directly on it, sorted) when it blocks \
         any, and whether its \
         evidence is `verified`, `failed` or `unchecked`. The default read \
         carries pending, in_progress, waiting and failed rows - a completed or canceled row \
         is history and is left out, and the read ends with a line counting what was withheld \
         by status and naming `status` as the door. A `status` filter overrides that default, \
         so `status: \"completed\"` returns the completed rows. For one row's whole record - \
         the `detail` prose, the links, the parent and its subject, the wait's words, the \
         evidence and its check, and the history - use `tasks__get`; `detail: true` here is \
         the heavier per-row echo and is meant for a short, narrowed read. Narrow with `owner` \
         (a session label), `parent` (a task id), `status`, `kind` (finite or standing), or \
         `ready` (true = pending with nothing waiting on it and not reserved for the user; \
         ownership is NOT part of the mark, so read `owner` too when the question is an \
         unowned row). An empty `rows` means your project has no tasks in flight (or only \
         terminal rows, which the closing line names, or archived rows, which `tasks__get` reads \
         by id), or that your project could not be resolved. **A board this run could not load \
         is an error naming that**, never an empty list. Any session in the project may call \
         this."
    }

    fn input_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "owner": {
                    "type": "string",
                    "description": "Only tasks held by this session label.",
                },
                "parent": {
                    "type": "string",
                    "description": "Only the tasks under this task id, or any unique prefix \
                                    of one.",
                },
                "status": {
                    "type": "string",
                    "enum": ["pending", "in_progress", "waiting", "completed", "failed", "canceled"],
                    "description": "Only tasks in this state.",
                },
                "kind": {
                    "type": "string",
                    "enum": ["finite", "standing"],
                    "description": "Only finite work or only standing work.",
                },
                "ready": {
                    "type": "boolean",
                    "description": "True lists only rows something can start: pending, \
                                    with nothing waiting on it, and not reserved for the \
                                    user. Ownership is not part of the mark: read `owner` \
                                    for an unowned row.",
                },
                "detail": {
                    "type": "boolean",
                    "description": "Optional. Set true to return each row's whole record \
                                    instead of the compact row: the parent and its subject, \
                                    the `detail` prose, `active_form`, the wait's detail \
                                    words, any attestation quote, how long since the last \
                                    touch, and the created/updated timestamps. Off by \
                                    default; for one row use tasks__get.",
                },
                "limit": {
                    "type": "integer",
                    "description": "How many rows this answer carries. Defaults to 20 and is \
                                    clamped to 100; `total` in the envelope says how many \
                                    the filters matched.",
                },
            },
            "additionalProperties": false,
        })
    }

    fn call(&self, input: Value) -> BoxFuture<'_, HostToolOutput> {
        Box::pin(async move {
            let args: ListArgs = match serde_json::from_value(input) {
                Ok(args) => args,
                Err(err) => return tool_error(format!("invalid arguments: {err}")),
            };
            let parent = args.parent.as_deref().map(TaskId::from);
            let rows = match self.facade.list_tasks(
                &self.slot,
                args.owner.as_deref(),
                parent.as_ref(),
                args.status,
                args.kind,
                args.ready,
            ) {
                Ok(rows) => rows,
                Err(err) => return tool_error(format_tasks_error(&err)),
            };
            // A first orientation read has to fit (#3030), so the default is
            // the rows still in play, and each is compact. A stated `status`
            // is the caller naming exactly the rows it wants, so it overrides
            // the terminal exclusion; otherwise the closing line says what was
            // withheld, so nothing is dropped silently.
            let (rows, withheld) = match args.status {
                Some(_) => (rows, Vec::new()),
                None => rows.into_iter().partition(|row| !is_finished(row.task.status)),
            };
            // The envelope: how many came back of how many there are, whether
            // the answer was cut, and the doors that narrow it. A caller never
            // has to infer a truncation from a row count.
            let total = rows.len();
            let limit = args.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT);
            let full = args.detail.unwrap_or(false);
            let shown: Vec<serde_json::Value> = rows
                .iter()
                .take(limit)
                .map(|row| if full { board_row_to_json(row) } else { board_row_compact(row) })
                .collect();
            let truncated = total > shown.len();
            let envelope = serde_json::json!({
                "rows": shown,
                "returned": shown.len(),
                "total": total,
                "truncated": truncated,
                "narrow": "narrow with `owner`, `parent`, `status`, `kind` or `ready`, or raise \
                           `limit` (max 100); `tasks__get` reads one row whole",
            });
            match serde_json::to_string_pretty(&envelope) {
                Ok(json) => {
                    let mut blocks = vec![HostToolBlock::Text(format!(
                        "now {}\n{json}",
                        fmt_rfc3339(SystemTime::now())
                    ))];
                    // The closing line is its OWN block: the first block stays
                    // the clock line plus the envelope, which is what a card
                    // parses, and the extra block is drawn beside it rather
                    // than swallowed.
                    if let Some(line) = withheld_line(&withheld) {
                        blocks.push(HostToolBlock::Text(line));
                    }
                    HostToolOutput { blocks, is_error: false }
                }
                Err(err) => tool_error(format!("task-list serialization failed: {err}")),
            }
        })
    }
}

struct Get {
    facade: Arc<dyn TasksFacade>,
    slot: SessionSlot,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GetArgs {
    id: String,
}

impl HostTool for Get {
    fn name(&self) -> &'static str {
        "tasks__get"
    }

    fn description(&self) -> &'static str {
        "Read ONE task of YOUR project whole: its identity and state, the `detail` brief, the \
         links, the parent and its subject, the wait it is on with its words and, when a \
         deadline is recorded, its `due_at`, named `default`, `ran_at` when a default's run \
         is recorded, and `expired_at` when an expiry spent it, `blocks` (the ids of the \
         live rows waiting directly on it, sorted, empty when none), its evidence and \
         the gate's check of it, what the board derives (the marks, the worked time, the touch \
         age, the rollup) and its history - the newest transitions, with `history_total` \
         saying how many there are when the tail is capped. A row that has left the live board \
         reads from the archive, with `archived_at` set and no history. A task is named by its \
         full id or any unique prefix of one; an exact id wins over a longer id it prefixes, \
         and a prefix matching more than one row is refused with the matching rows named. Use \
         this after `tasks__list` names a row you need the rest of; keep the list read \
         compact. After a write whose `detail` is past about 5,500 characters (keep rows under \
         about 5,200 for margin), `tasks__get` the row and check the returned detail against \
         what you sent (its length and last line) before believing it: a longer detail is \
         silently tail-cut on the board, and the write's returned record carries the same cut. \
         Any session in the project may call this."
    }

    fn input_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "The task id to read, or any unique prefix of one.",
                },
            },
            "required": ["id"],
            "additionalProperties": false,
        })
    }

    fn call(&self, input: Value) -> BoxFuture<'_, HostToolOutput> {
        Box::pin(async move {
            let args: GetArgs = match serde_json::from_value(input) {
                Ok(args) => args,
                Err(err) => return tool_error(format!("invalid arguments: {err}")),
            };
            match self.facade.get_task(&self.slot, &TaskId::from(args.id.as_str())) {
                Ok(row) => {
                    let mut body = board_row_to_json(&row);
                    if let serde_json::Value::Object(map) = &mut body {
                        map.insert("history".to_owned(), serde_json::json!(row.history));
                        map.insert(
                            "history_total".to_owned(),
                            serde_json::json!(row.history_total),
                        );
                    }
                    match serde_json::to_string_pretty(&body) {
                        Ok(json) => HostToolOutput::text(json),
                        Err(err) => tool_error(format!("response serialization failed: {err}")),
                    }
                }
                Err(err) => tool_error(format_tasks_error(&err)),
            }
        })
    }
}

struct Delete {
    facade: Arc<dyn TasksFacade>,
    slot: SessionSlot,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteArgs {
    id: String,
    version: u64,
}

impl HostTool for Delete {
    fn name(&self) -> &'static str {
        "tasks__delete"
    }

    fn description(&self) -> &'static str {
        "Remove a task in YOUR project by id together with its children in the same call, so a \
         parent never leaves subtasks pointing at a task that is gone. Use this to clear work \
         that is over: the board is for running work, so a landed row - its work merged, \
         delivered or concluded - with no children and no epic above it is deleted in the \
         same pass, never left completed; a landed row under an epic - open or already \
         terminal - is completed and left terminal instead, so the epic can read `to close` \
         (a verify=user row parks in waiting on the user first). Nothing \
         is archived. A row waiting on the user is not a delete's to \
         take - the board's answer or approve settles it, and deleting it (or a tree holding \
         it) is refused rather than taken as a way around the ask. A dependency wait is not \
         such an ask: the row waits on the task or tasks it names, not on the user, even when \
         the epic is `verify: user`. When the row you delete is named by another row's \
         dependency wait, the core removes it from that wait's blocker set in the same pass: \
         a row whose last blocker went has its wait cleared and returns to pending, and one \
         with blockers left keeps waiting \
         on the rest. \
         An ask that has gone moot is withdrawn, not removed: `tasks__update` cancels it with \
         the reason it goes away, and the row records why. The task is named by its \
         full id or any unique \
         prefix of one; an exact id wins over any longer id that starts with it, and a prefix \
         matching more than one row is refused with the matching rows named. An unknown id is an \
         error, not a no-op. Returns the removed task and how many descendants went with it. Any \
         session in the project may call this."
    }

    fn input_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "The task id to remove, or any unique prefix of one.",
                },
                "version": {
                    "type": "integer",
                    "description": "The row's version as you read it. A delete that would land \
                                    on a row another writer has since changed is refused with \
                                    the current version.",
                },
            },
            "required": ["id", "version"],
            "additionalProperties": false,
        })
    }

    fn call(&self, input: Value) -> BoxFuture<'_, HostToolOutput> {
        Box::pin(async move {
            let args: DeleteArgs = match serde_json::from_value(input) {
                Ok(args) => args,
                Err(err) => return tool_error(format!("invalid arguments: {err}")),
            };
            match self.facade.delete_task(&self.slot, &TaskId::from(args.id.as_str()), args.version)
            {
                Ok(removed) => {
                    let mut envelope = removed_record(&task_to_json(&removed.task));
                    envelope["descendants_removed"] =
                        serde_json::json!(removed.descendants_removed);
                    match serde_json::to_string_pretty(&envelope) {
                        Ok(json) => HostToolOutput::text(json),
                        Err(err) => tool_error(format!("response serialization failed: {err}")),
                    }
                }
                Err(err) => tool_error(format_tasks_error(&err)),
            }
        })
    }
}

struct Claim {
    facade: Arc<dyn TasksFacade>,
    slot: SessionSlot,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimArgs {
    id: String,
    version: u64,
}

impl HostTool for Claim {
    fn name(&self) -> &'static str {
        "tasks__claim"
    }

    fn description(&self) -> &'static str {
        "Claim a task in YOUR project: one atomic write that makes you its owner and marks it \
         in progress. Pass `id`, a full task id or any unique prefix of one, and `version`, \
         the row as you read it; an exact id wins over any longer id that starts with it, and \
         a prefix matching more than one row is refused with the matching rows named. Refused \
         when a live seat holds the row (named), when it is not pending, when it is waiting on \
         something, when it is reserved for the user (`reserved: \"user\"` - the user's pick \
         and nobody else's), when the version you named is stale, or when you already have a \
         row in progress: one in progress per thread. Claiming is for unassigned rows: a row a \
         orchestrator created for you already names you as `owner`, so work it without claiming. \
         Returns the claimed record."
    }

    fn input_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "The task id to claim, or any unique prefix of one.",
                },
                "version": {
                    "type": "integer",
                    "description": "The row's version as you read it. A claim that would land \
                                    on a row another writer has since changed is refused with \
                                    the current version.",
                },
            },
            "required": ["id", "version"],
            "additionalProperties": false,
        })
    }

    fn call(&self, input: Value) -> BoxFuture<'_, HostToolOutput> {
        Box::pin(async move {
            let args: ClaimArgs = match serde_json::from_value(input) {
                Ok(args) => args,
                Err(err) => return tool_error(format!("invalid arguments: {err}")),
            };
            match self.facade.claim_task(&self.slot, &args.id, args.version) {
                Ok(task) => match serde_json::to_string_pretty(&task_to_json(&task)) {
                    Ok(json) => HostToolOutput::text(json),
                    Err(err) => tool_error(format!("response serialization failed: {err}")),
                },
                Err(err) => tool_error(format_tasks_error(&err)),
            }
        })
    }
}

struct Wait {
    facade: Arc<dyn TasksFacade>,
    slot: SessionSlot,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitArgs {
    id: String,
    kind: WaitingKind,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    on: Option<Vec<String>>,
    /// The ask's kind when it is on the person: decision, clarification,
    /// exception or teaching. A look needs no `ask` (it is the gate's).
    #[serde(default)]
    ask: Option<forge_primitives::tasks::AskKind>,
    /// The ask's question, one sentence: the card's headline for an ask on
    /// the person, and the whole ask for a orchestrator wait.
    #[serde(default)]
    question: Option<String>,
    /// A decision's enumerated options; empty for every other kind.
    #[serde(default)]
    options: Vec<String>,
    /// A teaching's class: the recurring trouble the lesson settles.
    #[serde(default)]
    class: Option<String>,
    /// How long until the deadline default runs ("30m", "2h", "1d").
    #[serde(default)]
    due: Option<String>,
    /// The named default that runs when `due` passes: escalate, expire or
    /// reask. Never approve, and never without `due`.
    #[serde(default)]
    default: Option<forge_primitives::tasks::DefaultIfIgnored>,
    version: u64,
}

impl HostTool for Wait {
    fn name(&self) -> &'static str {
        "tasks__wait"
    }

    fn description(&self) -> &'static str {
        "Put a row you hold into waiting and state what it waits on - the orchestrator may put \
         a `kind: user` ask on any owned row in its project, a thread's row included; a thread \
         never waits another seat's row. `kind` is user (the \
         person), dependency (one or more other tasks: put their ids in the `on` array; the \
         row waits for all of them and the last to end or be deleted clears the wait and \
         returns the row to pending), resource \
         (an account, a CI \
         run, a machine, or an open PR from a cut, waited on until the PR merges or closes), or orchestrator (the project orchestrator's answer, for a thread's block, or a hand-over wait held to the cut's merge or close). An ask \
         on the person also carries `ask`, its kind: decision (a choice \
         among `options`, which are required), clarification (a fact only the person has, \
         answered in their own words), exception (a disposition: retry, rescope, drop or \
         diagnose), or teaching (a lesson that becomes project policy for the `class` it \
         names). `question` is the ask in one sentence: for an ask on the person it becomes \
         the card's headline, and for a orchestrator wait it is the whole ask, or none for a \
         hand-over wait; `detail` is the why (refused beside a orchestrator wait's `question`, \
         which is the whole ask; a hand-over wait carries it). `detail` here is the wait's \
         own field, shown under `waiting.detail` and separate from the row's `detail`: \
         stating it leaves the row detail alone. A \
         teaching's class is what stops the trouble recurring: an ask \
         whose class a policy note already settles is refused with the note quoted. An ask whose \
         answer is a manual step only the person can perform (running a release, restarting \
         forge) is raised the same way: a `clarification` whose question states the step \
         (record their answer with `tasks__answer` and complete the row), or a `decision` with \
         its options. Every ask on the person other than a thread's four direct cases - \
         non-convergence, a look (a preview the user looks at directly, or the board's \
         `verify: user` look), a fact only the user has, and the brainstorm it owns, \
         which the thread asks directly in its own chat (for a look, showing the proof in the \
         chat as screenshots or measured evidence (not a hand-off) first) - is minted here as \
         a board row waiting on the user, with its waiting period: its `due` (24h escalate by \
         default), which stays on the wait when parked. \
         While the waiting period runs the row sits on the board, an \
         unparked, unsnoozed ask is re-surfaced at each board sweep - at session start, on a \
         drive nudge, and on demand - with `tasks__raise`, and an ask whose answer a \
         recommendation can carry proceeds on the recommendation; once the waiting period has \
         passed (its `due` has passed) and the ask is still unanswered - parked or unparked, \
         snoozed or not - its default runs: `expire` ends the row canceled, and for an ask \
         `escalate` and `reask` initiate the direct ask. When the direct ask is initiated, \
         the seat \
         holding the row puts the question to the user directly with `AskUserQuestion` and \
         records the answer on the row (`tasks__answer`) - the orchestrator when it holds \
         the row, including a row whose holding thread is gone - failed or despawned; a \
         sleeping thread is nudged at its next start and is not gone - or an ask on an \
         unowned row - a row with no owner, never a row that was never minted, which \
         `tasks__wait` refuses until taken - after it takes the row with `tasks__update` \
         `owner: \"orchestrator\"`, or \
         the thread holding the row, which asks the user directly, records the answer on \
         its own row with `tasks__answer`, and messages its orchestrator the outcome with \
         `agents__send_message`; the orchestrator records nothing for an ask on a row a thread \
         holds. A \
         parked user ask stays exempt only until its `due` passes, never past it; a parked \
         look stays exempt past its due and never runs a default; an unparked look's due \
         default still runs (`escalate`/`reask` send the orchestrator a message and spend or \
         re-arm the deadline; `expire` cancels the row) but the look never becomes a \
         due-initiated direct ask and keeps its own approve/send-back path; a snoozed look \
         is not named in the drive's nudge and no thread is nudged for it while its snooze \
         holds; \
         a fresh \
         deferral is two writes (`tasks__update` with `parked: false` and the new \
         `due`/`default`, then park again); a user ask carrying no `due` is given one with \
         `tasks__update` at the sweep (a parked one by that two-write path). A `due` duration \
         with a `default` - escalate, expire or reask - gives an ask on the person a deadline \
         whose NAMED default runs when it passes; the two arrive together, there is no approve \
         default, and every other wait refuses the pair. A user wait that the orchestrator has \
         not parked (`parked: true`, its recorded deferral) and the person has not snoozed \
         (`snooze`, their own deferral until it passes) carries its recommendation in one word \
         in `detail` when one exists. When the drive names an acknowledgement as forgotten, \
         for an ask the direct ask is owed the same way: the holding seat puts the question \
         to the user directly, the holding thread records the \
         answer on the row itself with `tasks__answer` and messages its orchestrator the \
         outcome, while the orchestrator asks and records the asks on rows it holds \
         (`tasks__answer` for an ask, `tasks__approve` for an approve, a send-back: the row's \
         existing detail with the user's words composed onto it, re-sent whole (`tasks__get` \
         first) as the row moves back to in_progress with `tasks__update`, then the owner \
         told to resume with `agents__send_message`). A look, \
         the `verify: user` gate's wait, carries no recommendation; the seat holding a look \
         shows the proof in the chat as screenshots or measured evidence - never a \
         `documents__hand_off` reviewable card or a `browser_hand_off` - and puts it to the \
         user directly with `AskUserQuestion` (approve or send back). A \
         thread holding a look does so itself in its own chat, then messages the outcome to \
         its orchestrator, which records the user's approve with `tasks__approve` (a \
         send-back updates the row as before); the orchestrator holding a look shows the \
         proof and asks the user directly itself. The orchestrator never re-asks a question \
         a thread is putting or has put to the user. \
         Acknowledge and snooze are the person's own acts on the board, never tools. A look is \
         not this door's: it is the verify gate's, minted by a `verify: \"user\"` row's \
         completion or by moving that row into `waiting` while it holds no wait, and \
         `tasks__approve` records the look and completes the row. A user wait is the \
         at-convenience channel: an orchestrator who can continue but wants the person's \
         answer puts the ask on a board row rather than in prose, because prose is not a \
         surface. **Urgency picks the channel**: a thread's four direct cases are asked \
         directly in its own chat, not minted here; every other user ask is minted by the \
         orchestrator here with `tasks__wait` first, even for an ask needed now (the answer \
         changes what this turn does and nothing else can run). A needed-now \
         ask is asked directly at once by the seat holding the row - the orchestrator on its \
         row, which records the answer with `tasks__answer`; on a thread's row the orchestrator \
         tells the holding thread to ask, and the thread asks directly, records the answer \
         itself with `tasks__answer`, and messages its orchestrator the outcome with \
         `agents__send_message` - while an ask that is not immediate waits out its waiting \
         period, and once the period passes its default runs: `escalate` and `reask` mean the \
         seat holding the row asks directly, and `expire` ends it canceled. A direct ask parks \
         the whole session: crons, peer messages and thread \
         reports queue behind it, so use a direct ask on your own schedule only when the \
         answer changes what this turn does and nothing else can run; once the wait's waiting \
         period has passed (its `due` has run, parked or not, snoozed or not) and the ask is \
         still unanswered, its default runs - `expire` ends the row canceled, and for an ask \
         `escalate` and `reask` make the direct ask owed - and when the drive names an \
         acknowledgement as forgotten, for an ask the direct ask is owed the same way. When a \
         recommendation exists and other work can \
         proceed, put the ask on the board with its waiting period, proceed on the \
         recommendation, and report both. Route a decision to the person when they asked for \
         a hold, when something is still genuinely ambiguous after the decision model, peer \
         opinions and the team's own review, or when the person should look at the work when \
         they come back. Raise a clarification for a fact only they have, an exception for a \
         disposition on a fault, and a teaching when a class keeps recurring and a lesson \
         settles it. Do not use any of them to park work the decision model, your peers or the \
         review can settle. A thread \
         whose next step is blocked on its orchestrator's answer parks the row with `kind: orchestrator` and \
         its `question`, and messages its orchestrator about the wait in the same turn - a waiting \
         state is never a resting state; a thread handing over a change with no look gate holds the row with `kind: orchestrator` and no question, and the orchestrator completes it at the cut's merge or cancels it with the close's verdict - the thread instructions carry the rest. A thread waiting on an open PR from its cut can hold a row it owns with `kind: resource`, naming the PR's repository and number or link in `detail`; the thread moves the row off waiting once the PR merges or closes, when the orchestrator messages it that the PR merged or closed or on its next turn. A dependency wait is on the task or tasks it names, not on the user. A blocker parked on \
         the user's look has not ended, so the chain keeps waiting until the user approves it. \
         The waiting row is not itself waiting on the user: a row's `verify: user` gates its own \
         completion, not its dependency wait, so the row stays movable and deletable. A \
         dependency wait names one to 16 tasks in `on`: every blocker must end or be deleted \
         before the row is released; when one blocker ends or is deleted while others remain, \
         the wait shrinks to what remains and keeps its start and the orchestrator's `parked` \
         deferral, while a legacy wait stored with `on` on another kind also keeps the chase's \
         re-plan marker and any deadline it held (a dependency wait itself takes no deadline); \
         when the last blocker ends or is deleted, the wait clears and the row returns to \
         pending. A \
         blocker that already ended, the row itself, and a cycle through dependency edges are \
         refused; a non-empty `on` is refused on any other wait kind. A blocked \
         row is never a parking spot: put it in waiting here and take up ready work; a \
         thread holds exactly one row it is actively acting on. (`parked: true` is the \
         orchestrator's recorded deferral, not this move.) Only the orchestrator raises a user \
         ask as a board row: a thread that believes the call is the person's hands it to its \
         orchestrator, which mints it on the board row with `tasks__wait` - a thread's own row \
         included; a thread's four direct cases are asked directly in its own chat, not minted \
         as board asks. The holding thread records any answer to an ask whenever the user \
         gives it; it asks directly on a needed-now ask its orchestrator minted on its row and \
         told it to ask, and once the waiting period passes unanswered with a default that \
         initiates the direct ask (`escalate` or `reask`) - or the drive names the \
         acknowledgement as forgotten - it puts the question to the user directly and records \
         the answer with `tasks__answer`, while an `expire` default ends the row canceled; \
         a look stays the orchestrator's to \
         attest: the seat holding the look shows the proof in the chat as screenshots or \
         measured evidence - never a `documents__hand_off` reviewable card or a \
         `browser_hand_off` - and asks the user directly with `AskUserQuestion` (approve or \
         send back), a thread holding a look messaging the outcome to its orchestrator, \
         which records the approve with `tasks__approve`. A wait on \
         the user that has gone \
         moot is withdrawn, not stranded: a orchestrator cancels \
         the row with the reason it goes away (`tasks__update`, `detail`), and the row records \
         why. Re-stating the same wait - the same kind, detail, question, blocker set (in any \
         order), ask and deadline (its period and default, not the instant each restate mints) - is the same \
         wait only on a row that has not ended: it keeps its start, the chase's re-plan marker \
         if the chase parked it, and the orchestrator's `parked` deferral if one was set. A wait whose \
         blocker set, words, ask or deadline changed is a new wait, and a restate on a row that \
         has ended starts a fresh ask: both carry none of them. The row and every `on` \
         blocker are named by a full id or any unique prefix of \
         one; an exact id wins over any longer id that starts with it, and a prefix matching \
         more than one row is refused with the matching rows named. The row must be yours - \
         the orchestrator may put a user ask (`kind: user`) on any owned row in its project, \
         a thread's row included, and the row stays its owner's. Refused for a row you do not \
         hold (except the orchestrator's `kind: user` ask on an owned row), or one that is not \
         there, and for a dependency \
         wait naming no blocker or more than 16 blockers, a blocker that already ended, the \
         row itself, or a cycle. Returns the record in waiting."
    }

    fn input_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "The task id to put into waiting, or any unique prefix of one.",
                },
                "kind": {
                    "type": "string",
                    "enum": ["user", "dependency", "resource", "orchestrator"],
                    "description": "What it waits on: `user` is the person (an ask), \
                                    `dependency` one or more other tasks (their ids in \
                                    `on`), `resource` an account, CI, a machine, or an open PR \
                                    from a cut, waited on until the PR merges or closes, and \
                                    `orchestrator` the project orchestrator's answer, or a \
                                    hand-over wait held to the cut's merge or close.",
                },
                "detail": {
                    "type": "string",
                    "description": "The wait's own words, separate from the row's `detail`: \
                                    setting it leaves the row detail alone. What exactly is being \
                                    waited for. For a user wait: \
                                    why it needs the user specifically, what is already decided, \
                                    what is open, the recommendation in one word when one \
                                    exists, what their answer changes, and the links to \
                                    read - a bare question with no why is its own failure, and \
                                    the flag exists to make the return cheap. Refused beside a \
                                    `kind: orchestrator` wait's `question`, which is the whole \
                                    ask; a hand-over wait (no question) carries the hand-over \
                                    words - the local head, branch and repo. A resource wait \
                                    names what is being waited on - for an open PR from a cut, \
                                    the PR's repository and number or link. A wait is a flag, \
                                    not a stop: carry on with \
                                    your next held row and let the answer resume this one, \
                                    unless the user asked for a stop.",
                },
                "on": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 16,
                    "items": { "type": "string" },
                    "description": "For a dependency: the task ids it waits on, one to 16, \
                                    each a full id or any unique prefix of one. The row waits \
                                    for all of them; when the last ends or is deleted the \
                                    wait clears and the row returns to pending. Refused on \
                                    any other kind.",
                },
                "ask": {
                    "type": "string",
                    "enum": ["decision", "clarification", "exception", "teaching"],
                    "description": "The ask's kind when it is on the person. A look needs no \
                                    `ask`: it is the verify gate's.",
                },
                "question": {
                    "type": "string",
                    "description": "The ask's question, in one sentence. It becomes the card's \
                                    headline for an ask on the person, so state the ask rather \
                                    than the background. Required for `kind: orchestrator` except a hand-over wait, which carries no question; refused for \
                                    a dependency or resource.",
                },
                "options": {
                    "type": "array",
                    "description": "A decision's choices, each a short phrase, at least one. \
                                    The person answers by picking one, so list the real \
                                    alternatives rather than one option and a rest. A \
                                    clarification or exception carries none.",
                    "items": { "type": "string" },
                },
                "class": {
                    "type": "string",
                    "description": "A teaching's class: the recurring trouble the lesson \
                                    settles, a short slug. An ask of a class a policy note \
                                    already settles is refused with the note quoted.",
                },
                "due": {
                    "type": "string",
                    "description": "A deadline for a wait on the person (\"30m\", \"2h\", \
                                    \"1d\"), the wait's waiting period: the drive runs its \
                                    default when `due` passes, parked or unparked (a parked \
                                    look never runs one); a parked wait keeps the `due` it \
                                    holds. A dependency, resource or \
                                    orchestrator wait refuses it. It arrives with `default` or \
                                    not at all.",
                },
                "default": {
                    "type": "string",
                    "enum": ["escalate", "expire", "reask"],
                    "description": "The NAMED default that runs when `due` passes on a wait on \
                                    the person, parked or unparked (a parked look never runs \
                                    one; an unparked look's due default still runs \
                                    (`escalate`/`reask` send the orchestrator a message and \
                                    spend or re-arm the deadline; `expire` cancels the row) \
                                    but the look never becomes a due-initiated direct ask): \
                                    escalate tells the orchestrator the wait went \
                                    unanswered and, for an ask, the direct ask is owed; expire \
                                    ends the row canceled with the reason and keeps the \
                                    record; reask re-notifies the orchestrator, re-arms the \
                                    deadline and, for an ask, owes the direct ask the same \
                                    way. There is no approve default.",
                },
                "version": {
                    "type": "integer",
                    "description": "The row's version as you read it. A wait that would land \
                                    on a row another writer has since changed is refused with \
                                    the current version.",
                },
            },
            "required": ["id", "kind", "version"],
            "additionalProperties": false,
        })
    }

    fn call(&self, input: Value) -> BoxFuture<'_, HostToolOutput> {
        Box::pin(async move {
            // **A string `on` is the pre-array catalogue.** A session resumed
            // across the tool-list change keeps its old schema and sends one id;
            // decoding would fail with a bare type error, so handle it before
            // decoding. A dependency call hears the shape shift and the way out;
            // any other stated kind keeps its own kind-naming refusal, the same
            // sentence the array form gets, and a missing or unknown kind falls
            // back to the shape hint.
            if let Some(object) = input.as_object()
                && object.get("on").is_some_and(serde_json::Value::is_string)
            {
                let kind = object.get("kind").and_then(serde_json::Value::as_str).and_then(|raw| {
                    serde_json::from_value::<WaitingKind>(serde_json::Value::String(raw.to_owned()))
                        .ok()
                });
                if let Some(kind) = kind.filter(|kind| *kind != WaitingKind::Dependency) {
                    return tool_error(crate::tasks::blockers_need_a_dependency(kind));
                }
                return tool_error(
                    "`on` is now an array of one or more task ids, not a single id: re-issue \
                 the call with `on: [\"<id>\"]`. If this session's catalogue still offers a \
                 string `on`, it was resumed across the tool-list change and keeps the \
                 catalogue it was spawned with: have the user restart the session, then \
                 re-issue the wait"
                        .to_owned(),
                );
            }
            let args: WaitArgs = match serde_json::from_value(input) {
                Ok(args) => args,
                Err(err) => return tool_error(format!("invalid arguments: {err}")),
            };
            let blocks_on = args.on.unwrap_or_default();
            if args.kind != WaitingKind::Dependency && !blocks_on.is_empty() {
                return tool_error(crate::tasks::blockers_need_a_dependency(args.kind));
            }
            if args.kind == WaitingKind::Dependency && blocks_on.is_empty() {
                return tool_error(
                "a dependency wait needs `on`, one or more task ids it waits on. If you stated \
                 it, this call arrived without it: re-issue the call, and if it keeps \
                 vanishing, have the user respawn the session - a seat resumed across a \
                 tool-list change keeps the catalogue it was spawned with, and a field that \
                 catalogue does not offer is dropped before forge reads it"
                    .to_owned(),
            );
            }
            // **The raw-id cap is checked before any id resolves**, after a
            // cheap dedupe of the stated strings, so an oversized array never
            // reaches the engine's resolve loop.
            if args.kind == WaitingKind::Dependency {
                let distinct = blocks_on
                    .iter()
                    .map(String::as_str)
                    .collect::<std::collections::HashSet<_>>()
                    .len();
                if distinct > crate::tasks::MAX_DEPENDENCY_BLOCKERS {
                    return tool_error(
                        crate::tasks::MoveError::TooManyBlockers {
                            count: distinct,
                            max: crate::tasks::MAX_DEPENDENCY_BLOCKERS,
                        }
                        .to_string(),
                    );
                }
            }
            let on: Vec<TaskId> = blocks_on.into_iter().map(TaskId::from).collect();
            // **A orchestrator wait is answered, not timed or routed.** Its question is
            // the ask; the timer fields only ride an ask on the person, so a
            // orchestrator wait naming one is refused rather than silently dropped.
            if args.kind == WaitingKind::Orchestrator
                && (args.ask.is_some() || args.due.is_some() || args.default.is_some())
            {
                return tool_error(ORCHESTRATOR_WAIT_TIMER_REFUSAL.to_owned());
            }
            // **The drive times only a wait on the person.** A timer on a
            // dependency or resource wait would be a deadline nothing
            // consults, so it is refused by name rather than dropped behind
            // a success.
            let timer_refusal = match args.kind {
                WaitingKind::Dependency => Some(DEPENDENCY_WAIT_TIMER_REFUSAL),
                WaitingKind::Resource => Some(RESOURCE_WAIT_TIMER_REFUSAL),
                WaitingKind::User | WaitingKind::Orchestrator => None,
            };
            if let Some(refusal) = timer_refusal
                && (args.due.is_some() || args.default.is_some())
            {
                return tool_error(refusal.to_owned());
            }
            // **A orchestrator wait's question is the whole ask, or none for a
            // hand-over.** The ask-shaped fields are refused rather than silently
            // dropped, and `detail` rides only the hand-over shape: beside a
            // question it would be a second statement no surface draws, so a
            // caller that supplied one would believe it reached the orchestrator.
            let hand_over = args.kind == WaitingKind::Orchestrator
                && args.question.as_deref().is_none_or(|question| question.trim().is_empty());
            if args.kind == WaitingKind::Orchestrator
                && (!args.options.is_empty()
                    || args.class.is_some()
                    || (args.detail.is_some() && !hand_over))
            {
                return tool_error(
                "a orchestrator wait carries no `options` or `class`, and no `detail` beside a \
                 `question`: its `question` is the whole ask, while a hand-over wait (no \
                 question) may state its `detail`"
                    .to_owned(),
            );
            }
            // **A question is a orchestrator wait's or an ask on the person's.** It is
            // refused here for a dependency or resource wait, so the description
            // is true rather than silently folding the wait into a user ask.
            if args.question.is_some()
                && !matches!(args.kind, WaitingKind::Orchestrator | WaitingKind::User)
            {
                return tool_error(
                "a `question` belongs to a orchestrator wait or an ask on the person; a dependency or \
                 resource wait states its `detail`"
                    .to_owned(),
            );
            }
            let question =
                if args.kind == WaitingKind::Orchestrator { args.question.clone() } else { None };
            // A orchestrator wait's question is the whole ask; a hand-over wait
            // carries no question, and its detail rides through as the cut's own
            // words. A detail beside a question is refused above.
            // An ask on the person needs a kind; a decision without one is the
            // historical shape and reads as a decision.
            let ask = match (args.ask, args.question) {
                _ if args.kind == WaitingKind::Orchestrator => None,
                (None, None) => None,
                (kind, question) => Some(AskDraft {
                    kind: kind.unwrap_or_default(),
                    question: question.unwrap_or_default(),
                    options: args.options,
                    class: args.class,
                    due: args.due,
                    default: args.default,
                }),
            };
            match self.facade.wait_task(
                &self.slot,
                &TaskId::from(args.id.as_str()),
                args.kind,
                args.detail,
                question,
                &on,
                ask,
                args.version,
            ) {
                Ok(task) => match serde_json::to_string_pretty(&task_to_json(&task)) {
                    Ok(json) => HostToolOutput::text(json),
                    Err(err) => tool_error(format!("response serialization failed: {err}")),
                },
                Err(err) => tool_error(format_tasks_error(&err)),
            }
        })
    }
}

struct Approve {
    facade: Arc<dyn TasksFacade>,
    slot: SessionSlot,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ApproveArgs {
    id: String,
    /// The approval as the user gave it, quoted.
    approval: String,
    version: u64,
}

impl HostTool for Approve {
    fn name(&self) -> &'static str {
        "tasks__approve"
    }

    fn description(&self) -> &'static str {
        "Orchestrator-only. Complete a row waiting on the user's LOOK by recording the approval the \
         user already gave, quoted from the chat or the look record. The seat holding a look \
         shows the proof in the chat as screenshots or measured evidence - never a \
         `documents__hand_off` reviewable card or a `browser_hand_off` - and puts it to the \
         user directly with `AskUserQuestion` (approve or send back); a thread holding a look \
         asks the user directly in its own chat and messages the outcome to its orchestrator, \
         and the orchestrator records the user's approve here, quoted - it never re-asks the \
         question. \
         `approval` is that quote \
         and must not be empty: it lands in the row's detail and is the evidence the board \
         draws as orchestrator-attested. This door is for a look only - never a decision or a \
         question, which are the user's to answer - and only the project orchestrator may call it. \
         A `verify: \"user\"` row reaches the look by completing - the gate parks the \
         completion on it - or by a move into `waiting` on a row holding no wait, which \
         mints the same park; a row that still holds its wait is revived with that wait, \
         not returned to the look; either way `tasks__approve` records the look and \
         completes the row. A verification wait \
         on a row with no `verify: \"user\"` gate of its own is a stale \
         park, not a look: never attest it, and clear it with a move off waiting, or a \
         withdraw only when the ask is moot. \
         The user's own approve, send-back and cancel doors stay; the user's reopen strikes \
         the attestation, re-mints the look gate and parks the row on them again. A task is \
         named by its full id or any unique prefix of one. Refused when the row is not \
         waiting on a look, when the quote is empty, when the version you named is stale, or \
         when the caller is not the orchestrator. The approve is a completion, so it runs the same \
         evidence gate: a commit or path the repository cannot back is refused, while a row \
         carrying the orchestrator's `orchestrator_verified` approves on that word without a repository \
         check. `approval` is the look's attestation, not the completion's evidence: this \
         verb takes no evidence parameter, so write the claim first with `tasks__update` \
         (its `evidence` block: commit, path, repo, `orchestrator_verified`, excerpt), then \
         approve with the version the update returned; an approve of a row carrying no claim \
         is refused by the same gate."
    }

    fn input_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "The row waiting on the look, or any unique prefix of its id.",
                },
                "approval": {
                    "type": "string",
                    "description": "The user's approval, quoted as they gave it (e.g. \
                                    \"Looks right - merge\"). Required and non-empty.",
                },
                "version": {
                    "type": "integer",
                    "description": "The row's version as you read it. An approve that would \
                                    land on a row another writer has since changed is refused \
                                    with the current version.",
                },
            },
            "required": ["id", "approval", "version"],
            "additionalProperties": false,
        })
    }

    fn call(&self, input: Value) -> BoxFuture<'_, HostToolOutput> {
        Box::pin(async move {
            let args: ApproveArgs = match serde_json::from_value(input) {
                Ok(args) => args,
                Err(err) => return tool_error(format!("invalid arguments: {err}")),
            };
            let approval = args.approval.trim();
            if approval.is_empty() {
                return tool_error(
                "an attestation needs the user's approval quoted in `approval`; it must not be \
                 empty"
                    .to_owned(),
            );
            }
            match self.facade.attest_task(
                &self.slot,
                &TaskId::from(args.id.as_str()),
                approval,
                args.version,
            ) {
                Ok(task) => match serde_json::to_string_pretty(&task_to_json(&task)) {
                    Ok(json) => HostToolOutput::text(json),
                    Err(err) => tool_error(format!("response serialization failed: {err}")),
                },
                Err(err) => tool_error(format_tasks_error(&err)),
            }
        })
    }
}

struct Answer {
    facade: Arc<dyn TasksFacade>,
    slot: SessionSlot,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AnswerArgs {
    id: String,
    /// A decision's choice: one of the row's options.
    #[serde(default)]
    choice: Option<String>,
    /// A clarification's or teaching's answer, in the person's words.
    #[serde(default)]
    text: Option<String>,
    /// An exception's disposition: retry, rescope, drop or diagnose.
    #[serde(default)]
    disposition: Option<String>,
    /// A teaching's lesson: the policy text its class is settled by.
    #[serde(default)]
    lesson: Option<String>,
    /// The note they left with it, when they left one.
    #[serde(default)]
    note: Option<String>,
    version: u64,
}

impl HostTool for Answer {
    fn name(&self) -> &'static str {
        "tasks__answer"
    }

    fn description(&self) -> &'static str {
        "Record the person's answer to a row waiting on an ask, with the ONE value that ask's \
         kind needs: `choice` for a decision (one of the row's options), `text` for a \
         clarification (the fact, in their words) and for a teaching (the lesson, with \
         `lesson` stating the policy text its class is settled by), or `disposition` for an \
         exception (retry, rescope, drop or diagnose). `note` is the short note they left with \
         it. The answer is stored as the row's request record and the row resumes in progress; \
         a teaching also writes the project policy note, so the class stops recurring. A \
         caller is the orchestrator or the thread holding the row: the orchestrator may \
         record any ask in its project; the workflow leaves a live thread's row to the \
         holding thread, which records any answer to an ask here whenever the user gives it, \
         asks the person directly on a needed-now ask its orchestrator minted on its row and \
         told it to ask, and asks the person directly once the waiting period passes \
         unanswered with a default that initiates the direct ask (`escalate` or `reask`) - or \
         the drive names the acknowledgement as forgotten - and messages its orchestrator the \
         outcome with `agents__send_message`; an `expire` default ends the row canceled. The \
         orchestrator takes a row whose holding thread is gone \
         - failed or despawned; a sleeping thread is nudged at its next start and is not \
         gone - or an ask on an unowned row - a row with no owner, never a row that was \
         never minted, which `tasks__wait` refuses until taken - with `tasks__update` \
         `owner: \"orchestrator\"` before it asks and records it; a thread records only an \
         ask on a row it holds. **Never answer with your own opinion**: the ask is the person's to answer, \
         and if they have not answered the row stays waiting for them. A look is not an ask - \
         that door is tasks__approve. A task is named by its full id or any unique prefix of \
         one. Refused when the row is not waiting on an ask for the person, when the value's \
         shape does not fit the kind, when the choice is not one of its options, or when the \
         caller is neither the orchestrator nor the row's holder."
    }

    fn input_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "The row waiting on the ask, or any unique prefix of its id.",
                },
                "choice": {
                    "type": "string",
                    "description": "For a decision: the option the person picked, as one of \
                                    the row's options.",
                },
                "text": {
                    "type": "string",
                    "description": "For a clarification: the fact the ask needed, in the \
                                    person's words. For a teaching: the lesson.",
                },
                "disposition": {
                    "type": "string",
                    "enum": ["retry", "rescope", "drop", "diagnose"],
                    "description": "For an exception: the disposal the person chose.",
                },
                "lesson": {
                    "type": "string",
                    "description": "For a teaching: the policy text the lesson settles its \
                                    class by, written to the project's policy notes.",
                },
                "note": {
                    "type": "string",
                    "description": "The short note the person left with the answer, if any.",
                },
                "version": {
                    "type": "integer",
                    "description": "The row's version as you read it. An answer that would \
                                    land on a row another writer has since changed is refused \
                                    with the current version.",
                },
            },
            "required": ["id", "version"],
            "additionalProperties": false,
        })
    }

    fn call(&self, input: Value) -> BoxFuture<'_, HostToolOutput> {
        Box::pin(async move {
            let args: AnswerArgs = match serde_json::from_value(input) {
                Ok(args) => args,
                Err(err) => return tool_error(format!("invalid arguments: {err}")),
            };
            // One door, one value: the ask's kind decides which, and the shape
            // is refused here where the caller can see all three fields.
            let stated = [args.choice.is_some(), args.text.is_some(), args.disposition.is_some()]
                .iter()
                .filter(|stated| **stated)
                .count();
            if stated != 1 {
                return tool_error(
                    "an answer states exactly one of `choice`, `text` or `disposition`".to_owned(),
                );
            }
            match self.facade.answer_task(
                &self.slot,
                &TaskId::from(args.id.as_str()),
                args.choice.as_deref(),
                args.text.as_deref(),
                args.disposition.as_deref(),
                args.note.as_deref(),
                args.lesson.as_deref(),
                args.version,
            ) {
                Ok(task) => match serde_json::to_string_pretty(&task_to_json(&task)) {
                    Ok(json) => HostToolOutput::text(json),
                    Err(err) => tool_error(format!("response serialization failed: {err}")),
                },
                Err(err) => tool_error(format_tasks_error(&err)),
            }
        })
    }
}

struct Raise {
    facade: Arc<dyn TasksFacade>,
    slot: SessionSlot,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RaiseArgs {
    id: String,
    version: u64,
}

impl HostTool for Raise {
    fn name(&self) -> &'static str {
        "tasks__raise"
    }

    fn description(&self) -> &'static str {
        "Orchestrator-only. Re-raise a row waiting on the user - an ask or a look - so it \
         comes back in front of them. Stamps a fresh raise time on the wait: the person's \
         wait notification fires again, while the wait keeps its own start and age. The \
         re-surface duty at every \
         sweep - at session start, on a drive nudge, and on demand - is this verb on each \
         unparked, unsnoozed user wait while its waiting period runs, never a report line \
         alone. Once a user wait's waiting period has passed (its `due` has run, parked or \
         not, snoozed or not) and the ask is still unanswered, its default runs: `expire` \
         ends the row canceled, and for an ask `escalate` and `reask` initiate the direct \
         ask; when the drive names an acknowledgement as forgotten, for an ask the direct \
         ask is owed the same way. \
         The seat holding the row puts the question to the user directly with \
         `AskUserQuestion` (the row's question and its options) and records the answer on the \
         row - the orchestrator when it \
         holds the row, including a row whose holding thread is gone - failed or despawned; \
         a sleeping thread is nudged at its next start and is not gone - or an ask on an \
         unowned row - a row with no owner, never a row that was never minted, which \
         `tasks__wait` refuses until taken - after it takes the row with `tasks__update` \
         `owner: \"orchestrator\"`; a thread holding it asks the user directly, records the \
         answer on the row itself \
         with `tasks__answer`, and messages its orchestrator the outcome with \
         `agents__send_message`, while the orchestrator records nothing for an ask on a row a \
         thread holds; the seat holding a look shows the proof in the chat as screenshots or \
         measured evidence - never a `documents__hand_off` reviewable card or a \
         `browser_hand_off` - and puts it to the user directly with `AskUserQuestion` (approve \
         or send back) - a thread holding a look does so itself in its own chat, then \
         messages the outcome to its orchestrator, which records the user's approve with \
         `tasks__approve` (a send-back updates the row as before); the orchestrator holding a \
         look shows the proof and asks the user directly itself; never re-ask a question a \
         thread is putting or has put to the user; record it: an ask's answer \
         with `tasks__answer`, an approve with `tasks__approve`, a send-back as the row's \
         existing detail with the user's words composed onto it, re-sent whole (`tasks__get` \
         first) as the row moves back to in_progress with `tasks__update`, then the owner \
         told to resume with `agents__send_message`. A parked \
         user ask stays exempt only until its `due` passes, never past it; a parked look \
         stays exempt past its due and never runs a default; an unparked look's due default \
         still runs (`escalate`/`reask` send the orchestrator a message and spend or re-arm \
         the deadline; `expire` cancels the row) but the look never becomes a due-initiated \
         direct ask and keeps its own approve/send-back path; a snoozed look is not named \
         in the drive's nudge and no thread is nudged for it while its snooze holds; this \
         verb still refuses a parked wait. \
         A task is named by its full id or any unique \
         prefix of one. Refused when the row is not waiting on the user, when the wait is \
         parked or its snooze is still active, when the version you named is stale, or when \
         the caller is not the orchestrator. Returns the record in waiting."
    }

    fn input_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "The row waiting on the user, or any unique prefix of its id.",
                },
                "version": {
                    "type": "integer",
                    "description": "The row's version as you read it. A raise that would land \
                                    on a row another writer has since changed is refused with \
                                    the current version.",
                },
            },
            "required": ["id", "version"],
            "additionalProperties": false,
        })
    }

    fn call(&self, input: Value) -> BoxFuture<'_, HostToolOutput> {
        Box::pin(async move {
            if self.slot.label() != crate::ORCHESTRATOR_LABEL {
                return tool_error(
                    "only the project orchestrator re-raises a user wait; this session is a thread"
                        .to_owned(),
                );
            }
            let args: RaiseArgs = match serde_json::from_value(input) {
                Ok(args) => args,
                Err(err) => return tool_error(format!("invalid arguments: {err}")),
            };
            match self.facade.raise_task(&self.slot, &TaskId::from(args.id.as_str()), args.version)
            {
                Ok(task) => match serde_json::to_string_pretty(&task_to_json(&task)) {
                    Ok(json) => HostToolOutput::text(json),
                    Err(err) => tool_error(format!("response serialization failed: {err}")),
                },
                Err(err) => tool_error(format_tasks_error(&err)),
            }
        })
    }
}

struct Policy {
    facade: Arc<dyn TasksFacade>,
    slot: SessionSlot,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyArgs {
    #[serde(default)]
    class: Option<String>,
    #[serde(default)]
    text: Option<String>,
}

impl HostTool for Policy {
    fn name(&self) -> &'static str {
        "tasks__policy"
    }

    fn description(&self) -> &'static str {
        "Orchestrator-only. Read YOUR project's policy notes - the lessons earlier teaching answers \
         settled, keyed by `class` - or write one yourself with `class` and `text`. A note is \
         the class's standing rule: it is appended to a orchestrator's prompt at spawn, and an ask of a \
         class a note settles is refused with the note quoted, so the trouble stops recurring. \
         **A resumed orchestrator does not see a note added since its spawn until its next spawn or \
         this read.** Call with neither argument to list; with both to write."
    }

    fn input_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "class": {
                    "type": "string",
                    "description": "The recurring class of ask the note settles, a short slug.",
                },
                "text": {
                    "type": "string",
                    "description": "The lesson itself: the policy the class is settled by.",
                },
            },
            "additionalProperties": false,
        })
    }

    fn call(&self, input: Value) -> BoxFuture<'_, HostToolOutput> {
        Box::pin(async move {
            let args: PolicyArgs = match serde_json::from_value(input) {
                Ok(args) => args,
                Err(err) => return tool_error(format!("invalid arguments: {err}")),
            };
            let note_json = |note: &crate::store::policy::PolicyNote| {
                serde_json::json!({
                    "class": note.class,
                    "text": note.text,
                    "source_task": note.source_task,
                    "at": fmt_rfc3339(note.at),
                })
            };
            match (args.class.as_deref(), args.text.as_deref()) {
                (None, None) => match self.facade.policy_notes(&self.slot) {
                    Ok(notes) => {
                        let notes: Vec<serde_json::Value> = notes.iter().map(note_json).collect();
                        match serde_json::to_string_pretty(&serde_json::json!({ "notes": notes })) {
                            Ok(json) => HostToolOutput::text(json),
                            Err(err) => tool_error(format!("response serialization failed: {err}")),
                        }
                    }
                    Err(err) => tool_error(format_tasks_error(&err)),
                },
                (Some(class), Some(text)) => {
                    match self.facade.add_policy_note(&self.slot, class, text) {
                        Ok(note) => match serde_json::to_string_pretty(&note_json(&note)) {
                            Ok(json) => HostToolOutput::text(json),
                            Err(err) => tool_error(format!("response serialization failed: {err}")),
                        },
                        Err(err) => tool_error(format_tasks_error(&err)),
                    }
                }
                _ => tool_error(
                    "a policy write states both `class` and `text`; a read states neither"
                        .to_owned(),
                ),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::Catalogue;
    use crate::mcp::tasks::facade::{
        AskDraft, MockTasksFacade, ProdTasksFacade, RemovedTaskTree, TaskDraft, TaskPatch,
    };
    use crate::mcp::test_support::{block_text, text_of};
    use forge_primitives::tasks::{
        AskKind, Attestation, Deadline, DefaultIfIgnored, Estimate, ReservedBy, Snooze,
        SnoozeUntil, TaskLink, Verify, Waiting,
    };
    use forge_sdk::host_tools::HostToolProvider;
    use std::time::Duration;

    fn orchestrator_slot() -> SessionSlot {
        SessionSlot::orchestrator("TestOrg", "myproj")
    }

    /// A delivery that reaches no seat: the ladder's mark-alone path.
    struct NoDelivery;

    impl crate::chase::Deliver for NoDelivery {
        fn to_seat(&self, _slot: &SessionSlot, _text: &str) -> crate::chase::Delivery {
            crate::chase::Delivery::NoSession("no seat for the test".to_owned())
        }
    }

    fn input(value: serde_json::Value) -> serde_json::Value {
        value
    }

    /// A `TaskDraft` with only the optional fields the test states, and an
    /// owner when it names one.
    fn task_draft(
        subject: &str,
        owner: Option<&str>,
        status: Option<TaskStatus>,
        estimate: Option<&str>,
    ) -> TaskDraft {
        TaskDraft {
            subject: subject.to_owned(),
            active_form: None,
            detail: None,
            status,
            owner: owner.map(str::to_owned),
            parent: None,
            estimate: estimate.map(str::to_owned),
            kind: None,
            cadence: None,
            rank: None,
            verify: None,
            reserved: None,
            links: Vec::new(),
            evidence: None,
        }
    }

    /// An `AskDraft` of the clarification kind carrying its question and,
    /// when stated, its deadline pair.
    fn clarification_ask(
        question: &str,
        due: Option<&str>,
        default: Option<DefaultIfIgnored>,
    ) -> AskDraft {
        AskDraft {
            kind: AskKind::Clarification,
            question: question.to_owned(),
            options: Vec::new(),
            class: None,
            due: due.map(str::to_owned),
            default,
        }
    }

    #[tokio::test]
    async fn create_threads_every_optional_field_to_the_facade() {
        let facade = Arc::new(MockTasksFacade::default());
        let out = Create { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({
                "subject": "Merge peers and threads",
                "active_form": "Merging peers and threads",
                "detail": "One agents family.",
                "status": "in_progress",
                "owner": "agents-merge",
                "parent": "epic",
                "rank": 10,
                "verify": "user",
                "reserved": "user",
                "links": [
                    { "kind": "issue", "label": "PR #1173", "target": "https://example.invalid/pull/1173" },
                    { "target": "docs/plan.md" }
                ],
                "estimate": "1d",
            })))
            .await;
        assert!(!out.is_error, "create succeeds: {out:?}");
        let calls = facade.created.lock();
        assert_eq!(calls.len(), 1, "one task created");
        let draft = &calls[0].1;
        assert_eq!(draft.subject, "Merge peers and threads");
        assert_eq!(calls[0].2.project_name, "myproj", "stamped with the caller's project");
        assert_eq!(draft.active_form.as_deref(), Some("Merging peers and threads"));
        assert_eq!(draft.detail.as_deref(), Some("One agents family."));
        assert_eq!(draft.status, Some(TaskStatus::InProgress));
        assert_eq!(draft.owner.as_deref(), Some("agents-merge"));
        assert_eq!(draft.parent.as_deref(), Some("epic"));
        assert_eq!(draft.rank, Some(10));
        assert_eq!(draft.verify, Some(forge_primitives::tasks::Verify::User));
        assert_eq!(
            draft.reserved,
            Some(forge_primitives::tasks::ReservedBy::User),
            "the reserved pick reaches the facade",
        );
        assert_eq!(draft.links.len(), 2);
        assert_eq!(draft.links[0].kind, Some(LinkKind::Issue));
        assert_eq!(
            draft.links[1].kind, None,
            "an omitted kind is derived at the facade, not guessed here",
        );
        assert_eq!(draft.links[1].target, "docs/plan.md");
        assert_eq!(draft.estimate.as_deref(), Some("1d"));
    }

    #[tokio::test]
    async fn create_rejects_a_missing_subject_without_touching_the_facade() {
        let facade = Arc::new(MockTasksFacade::default());
        let out = Create { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "detail": "no subject" })))
            .await;
        assert!(out.is_error, "subject is required");
        assert!(facade.created.lock().is_empty(), "invalid input never reaches the facade");
    }

    #[tokio::test]
    async fn approve_threads_the_quote_and_the_caller_to_the_facade() {
        let facade = Arc::new(MockTasksFacade::default());
        let out = Approve { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(
                serde_json::json!({ "id": "t-1", "approval": " looks good ", "version": 3 }),
            ))
            .await;
        assert!(!out.is_error, "approve succeeds: {out:?}");
        let calls = facade.attested.lock();
        assert_eq!(calls.len(), 1, "one attestation reached the facade");
        assert_eq!(calls[0].1, TaskId::from("t-1"), "the row the caller named");
        assert_eq!(calls[0].2, "looks good", "the quote is trimmed, not dropped");
    }

    #[tokio::test]
    async fn approve_refuses_an_empty_quote_without_touching_the_facade() {
        let facade = Arc::new(MockTasksFacade::default());
        let out = Approve { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "id": "t-1", "approval": "   ", "version": 3 })))
            .await;
        assert!(out.is_error, "an empty approval is nothing to stand behind");
        assert!(facade.attested.lock().is_empty(), "invalid input never reaches the facade");
    }

    /// The raise verb threads the row id and the version it read to the
    /// facade and echoes the row the facade returned with its raised stamp.
    #[tokio::test]
    async fn raise_threads_id_and_version_and_echoes_the_row() {
        let facade = Arc::new(MockTasksFacade::default());
        let out = Raise { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "id": "t-1", "version": 4 })))
            .await;
        assert!(!out.is_error, "the raise succeeds: {out:?}");
        {
            let calls = facade.raised.lock();
            assert_eq!(calls.len(), 1, "one raise reached the facade");
            assert_eq!(calls[0].1, TaskId::from("t-1"), "the stated id reaches the facade");
            assert_eq!(calls[0].2, 4, "the version read reaches the facade");
        }
        let json: serde_json::Value =
            serde_json::from_str(text_of(&out)).expect("the result is the raised record");
        assert_eq!(json["status"], "waiting", "the row comes back in waiting: {json}");
        assert_eq!(
            json["waiting"]["raised_at"], "1970-01-01T00:00:00Z",
            "the mock's raise stamp echoes as RFC3339: {json}",
        );
    }

    /// The orchestrator door is shipped text (#2423/B): a caller learns it is
    /// orchestrator-only and look-only, that the quote is required, and that the
    /// user's reopen is the way back. The approve takes no evidence parameter
    /// but runs the completion's evidence gate: the claim is written first
    /// with `tasks__update`, and an approve of a row carrying no claim is
    /// refused by the same gate. The gate is minted on the row, never
    /// inherited, so a verification wait left behind by an inherited gate is
    /// a stale park - not a look the orchestrator can attest; its door is a
    /// move or a withdraw, and the description says so where the orchestrator
    /// reads the door's scope.
    #[test]
    fn the_approve_description_states_the_orchestrator_door() {
        let approve =
            Approve { facade: MockTasksFacade::new().into_arc(), slot: orchestrator_slot() };
        for clause in [
            "Orchestrator-only",
            "never a decision or a question",
            "must not be empty",
            "the user's reopen strikes the attestation",
            "The seat holding a look shows the proof in the chat as screenshots or measured \
             evidence - never a `documents__hand_off` reviewable card or a \
             `browser_hand_off` - and puts it to the user directly with `AskUserQuestion` \
             (approve or send back); a thread holding a look asks the user directly in its \
             own chat and messages the outcome to its orchestrator, and the orchestrator \
             records the user's approve here, quoted - it never re-asks the question.",
        ] {
            assert!(
                approve.description().contains(clause),
                "tasks__approve does not state the door ({clause}): {}",
                approve.description(),
            );
        }
        for clause in [
            "`approval` is the look's attestation, not the completion's evidence",
            "this verb takes no evidence parameter",
            "write the claim first with `tasks__update`",
            "(its `evidence` block: commit, path, repo, `orchestrator_verified`, excerpt)",
            "approve with the version the update returned",
            "an approve of a row carrying no claim is refused by the same gate",
        ] {
            assert!(
                approve.description().contains(clause),
                "tasks__approve does not name the claim written first ({clause}): {}",
                approve.description(),
            );
        }
        assert!(
            approve.description().contains(
                "A verification wait on a row with no `verify: \"user\"` gate of its own is a \
                 stale park, not a look"
            ),
            "the stale park is separated from the look: {}",
            approve.description(),
        );
        assert!(
            approve.description().contains(
                "never attest it, and clear it with a move off waiting, or a withdraw only \
                 when the ask is moot"
            ),
            "the stale park's own door and its moot condition are pinned: {}",
            approve.description(),
        );
        assert_eq!(
            approve.input_schema()["required"],
            serde_json::json!(["id", "approval", "version"]),
            "the quote and the version it read are required at the schema",
        );
        assert!(
            approve.input_schema()["properties"].get("evidence").is_none(),
            "the approve schema carries no evidence parameter: {}",
            approve.input_schema(),
        );
    }

    /// The look's sequence is shipped text (#3260): a row minted
    /// `verify: "user"` reaches the look either by completing (the gate
    /// parks the completion on it) or by a move into `waiting` on a row
    /// holding no wait (which mints the same park); a row that still
    /// holds its wait is revived with that wait, not returned to the
    /// look. The three doors say so plainly, and a status-only move into
    /// `waiting` on a row holding no wait and without the gate is named
    /// as refused.
    #[test]
    fn the_task_descriptions_name_the_look_sequence() {
        let update =
            Update { facade: MockTasksFacade::new().into_arc(), slot: orchestrator_slot() };
        let wait = Wait { facade: MockTasksFacade::new().into_arc(), slot: orchestrator_slot() };
        let approve =
            Approve { facade: MockTasksFacade::new().into_arc(), slot: orchestrator_slot() };
        for (site, text, clauses) in [
            (
                "tasks__update",
                update.description().to_owned(),
                vec![
                    "A `verify: \"user\"` row reaches the look two ways: completing it, which \
                     parks the completion on the look, or a move into `waiting` on a row \
                     holding no wait, which mints the same park; a row that still holds its \
                     wait is revived with that wait, not returned to the look; \
                     `tasks__approve` records the user's look, quoted, and completes the row",
                    "A status-only move into `waiting` on a row holding no wait and without \
                     the gate is refused: a waiting row holds a wait, and the wait is stated \
                     by `tasks__wait`, never by the status alone",
                ],
            ),
            (
                "tasks__wait",
                wait.description().to_owned(),
                vec![
                    "A look is not this door's: it is the verify gate's, minted by a \
                     `verify: \"user\"` row's completion or by moving that row into `waiting` \
                     while it holds no wait, and `tasks__approve` records the look and \
                     completes the row",
                ],
            ),
            (
                "tasks__approve",
                approve.description().to_owned(),
                vec![
                    "A `verify: \"user\"` row reaches the look by completing - the gate parks \
                     the completion on it - or by a move into `waiting` on a row holding no \
                     wait, which mints the same park; a row that still holds its wait is \
                     revived with that wait, not returned to the look; either way \
                     `tasks__approve` records the look and completes the row",
                ],
            ),
        ] {
            for clause in clauses {
                assert!(
                    text.contains(clause),
                    "{site} does not name the look sequence ({clause}): {text}",
                );
            }
        }
        let update_status = update.input_schema()["properties"]["status"]["description"]
            .as_str()
            .expect("the status property carries a description")
            .to_owned();
        assert!(
            update_status.contains(
                "Moving a row minted `verify: \"user\"` to `waiting` on a row holding no wait \
                 mints the look park `tasks__approve` records"
            ) && update_status.contains(
                "a row that still holds its wait is revived with that wait, not returned to \
                 the look"
            ) && update_status.contains(
                "A status-only move into `waiting` on a row holding no wait and without the \
                 gate is refused"
            ),
            "the update status property names the mint, its limit and the revive: \
             {update_status}",
        );
        let create =
            Create { facade: MockTasksFacade::new().into_arc(), slot: orchestrator_slot() };
        let create_status = create.input_schema()["properties"]["status"]["description"]
            .as_str()
            .expect("the status property carries a description")
            .to_owned();
        assert!(
            create_status.contains("A `waiting` start needs `verify: \"user\"`")
                && create_status.contains("create it in `pending` with its `owner`"),
            "the create door says which row takes a waiting start and how the rest is \
             reached: {create_status}",
        );
    }

    /// The refusal says which case it is at every write door: an id another
    /// project owns reads differently from one no project has, so neither
    /// can be taken for the other, and an unknown id is an error rather than
    /// a silent no-op.
    #[tokio::test]
    async fn update_refusals_name_the_case() {
        async fn call_door(
            door: &str,
            facade: Arc<MockTasksFacade>,
            payload: serde_json::Value,
        ) -> HostToolOutput {
            let slot = orchestrator_slot();
            match door {
                "tasks__update" => Update { facade, slot }.call(input(payload)).await,
                "tasks__delete" => Delete { facade, slot }.call(input(payload)).await,
                "tasks__claim" => Claim { facade, slot }.call(input(payload)).await,
                "tasks__wait" => Wait { facade, slot }.call(input(payload)).await,
                other => unreachable!("unknown door {other}"),
            }
        }
        fn set_result(door: &str, facade: &MockTasksFacade, err: TasksError) {
            match door {
                "tasks__update" => *facade.update_result.lock() = Some(Err(err)),
                "tasks__delete" => *facade.delete_result.lock() = Some(Err(err)),
                "tasks__claim" => *facade.claim_result.lock() = Some(Err(err)),
                "tasks__wait" => *facade.wait_result.lock() = Some(Err(err)),
                other => unreachable!("unknown door {other}"),
            }
        }
        for door in ["tasks__update", "tasks__delete", "tasks__claim", "tasks__wait"] {
            let facade = Arc::new(MockTasksFacade::default());
            let payload = match door {
                "tasks__update" => {
                    serde_json::json!({ "id": "t-9", "status": "pending", "version": 0 })
                }
                "tasks__wait" => {
                    serde_json::json!({ "id": "t-9", "kind": "resource", "version": 0 })
                }
                _ => serde_json::json!({ "id": "t-9", "version": 0 }),
            };

            set_result(
                door,
                &facade,
                TasksError::TaskInAnotherProject {
                    id: "t-9".to_owned(),
                    project: "otherproj".to_owned(),
                },
            );
            let elsewhere = call_door(door, facade.clone(), payload.clone()).await;
            assert!(elsewhere.is_error, "{door}: another project's row is refused");
            assert_eq!(
                text_of(&elsewhere),
                "task t-9 exists in project otherproj, not in your project",
                "{door}: the refusal names the project that owns the row",
            );

            set_result(door, &facade, TasksError::NoSuchTask { id: "t-9".to_owned() });
            let absent = call_door(door, facade.clone(), payload).await;
            assert!(absent.is_error, "{door}: an absent id is refused");
            assert_eq!(
                text_of(&absent),
                "no task with id t-9 in your project",
                "{door}: an id no project has must not read as another project's row",
            );
        }

        // An id through the door finds nothing: the default mock refuses,
        // and the refusal names the id the caller sent.
        let facade = Arc::new(MockTasksFacade::default());
        let unknown = call_door(
            "tasks__update",
            facade,
            serde_json::json!({ "id": "nope", "status": "completed", "version": 0 }),
        )
        .await;
        assert!(unknown.is_error, "an unknown id is an error, not a no-op");
        assert!(
            text_of(&unknown).contains("nope"),
            "the refusal names the id it was given, so the caller can see what it sent: {unknown:?}",
        );
        let facade = Arc::new(MockTasksFacade::default());
        let unknown =
            call_door("tasks__delete", facade, serde_json::json!({ "id": "nope", "version": 0 }))
                .await;
        assert!(unknown.is_error, "an unknown id is an error, not a no-op");

        // The core's refusal is read by the caller: the seat that holds the
        // row is named, not hidden behind a generic failure.
        let facade = Arc::new(MockTasksFacade::default());
        *facade.claim_result.lock() =
            Some(Err(TasksError::Refused("w-1 holds this row".to_owned())));
        let refused =
            call_door("tasks__claim", facade, serde_json::json!({ "id": "t-1", "version": 0 }))
                .await;
        assert!(refused.is_error, "the claim is refused");
        assert!(
            text_of(&refused).contains("w-1 holds this row"),
            "and the refusal names the holder: {:?}",
            text_of(&refused),
        );
    }

    /// The update result is the record it wrote, so the caller can name
    /// the task it moved and read the state it now holds - `updated task
    /// <id>` named neither.
    #[tokio::test]
    async fn update_echoes_the_updated_record() {
        let facade = Arc::new(MockTasksFacade::default());
        let mut task = sample_task();
        task.status = TaskStatus::InProgress;
        task.owner = Some(SessionSlot::orchestrator("TestOrg", "myproj"));
        *facade.update_result.lock() = Some(Ok(task));
        let out = Update { facade, slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "id": "t-1", "status": "in_progress", "version": 0 })))
            .await;
        assert!(!out.is_error, "update succeeds: {out:?}");
        let json: serde_json::Value =
            serde_json::from_str(text_of(&out)).expect("the result is the task record, not prose");
        assert_eq!(json["id"], "t-1", "the record names the task it moved: {json}");
        assert_eq!(json["subject"], "Merge peers and threads");
        assert_eq!(json["status"], "in_progress", "and the state it now holds");
        assert_eq!(json["owner"], "orchestrator");
    }

    /// **A write's echo carries the wait it left.** The orchestrator that parked a
    /// wait could not confirm the park from tasks__update's answer
    /// (65c37a58): the record returned there omitted the wait entirely, so
    /// the park read only through a second tasks__get. The echo now carries
    /// it whole - kind, words, question, park and deadline - so the write
    /// that parks is its own confirmation.
    #[tokio::test]
    async fn an_update_echo_carries_the_wait_it_left() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let waiting = Waiting {
            detail: Some("deferred to Monday".to_owned()),
            parked: true,
            question: Some("Release now?".to_owned()),
            due: Some(Deadline {
                at,
                default: DefaultIfIgnored::Escalate,
                ran_at: None,
                period_secs: None,
            }),
            ..user_wait()
        };
        let facade = Arc::new(MockTasksFacade::default());
        *facade.update_result.lock() = Some(Ok(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(waiting),
            ..sample_task()
        }));
        let out = Update { facade, slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "id": "t-1", "parked": true, "version": 0 })))
            .await;
        assert!(!out.is_error, "update succeeds: {out:?}");
        let json: serde_json::Value =
            serde_json::from_str(text_of(&out)).expect("the result is the task record");
        assert_eq!(json["waiting"]["kind"], "user", "the wait rides the echo: {json}");
        assert_eq!(json["waiting"]["detail"], "deferred to Monday");
        assert_eq!(json["waiting"]["parked"], true, "the park is what the write confirms");
        assert_eq!(json["waiting"]["question"], "Release now?");
        assert_eq!(json["waiting"]["due_at"], "2023-11-14T22:13:20Z", "and its deadline");
        assert_eq!(json["waiting"]["default"], "escalate");
        assert_eq!(
            json["waiting"]["on"],
            serde_json::json!([]),
            "a user wait names no blockers and still emits an empty on array: {json}",
        );
    }

    /// **The wait verb's own echo carries the wait it just wrote.** The
    /// same seam answers every write verb, so a dependency wait's answer
    /// names the task or tasks it waits on instead of leaving the caller to re-read.
    #[tokio::test]
    async fn a_dependency_wait_emits_its_blocker_list_in_the_echo() {
        let facade = Arc::new(MockTasksFacade::default());
        *facade.wait_result.lock() = Some(Ok(Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting {
                on: vec![TaskId::from("t-9"), TaskId::from("t-10")],
                ..dependency_wait()
            }),
            ..sample_task()
        }));
        let out = Wait { facade, slot: orchestrator_slot() }
            .call(input(serde_json::json!({
                "id": "t-1",
                "kind": "dependency",
                "on": ["t-9", "t-10"],
                "version": 0,
            })))
            .await;
        assert!(!out.is_error, "wait succeeds: {out:?}");
        let json: serde_json::Value =
            serde_json::from_str(text_of(&out)).expect("the result is the task record");
        assert_eq!(json["waiting"]["kind"], "dependency", "the wait rides the echo: {json}");
        assert_eq!(
            json["waiting"]["on"],
            serde_json::json!(["t-9", "t-10"]),
            "the echo carries the whole blocker list as an array",
        );
    }

    /// An oversized `on` array is refused at the tool before the facade is
    /// called, naming the deduplicated raw count and the limit; sixteen
    /// unique ids plus a duplicate stay within the cap and reach the facade.
    #[tokio::test]
    async fn a_wait_refuses_an_oversized_on_array_before_the_facade() {
        let facade = Arc::new(MockTasksFacade::default());
        let ghosts: Vec<String> = (0..17).map(|n| format!("ghost-{n:02}")).collect();
        let out = Wait { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({
                "id": "t-1",
                "kind": "dependency",
                "on": ghosts,
                "version": 0,
            })))
            .await;
        assert!(out.is_error, "17 raw ids are refused");
        assert_eq!(
            text_of(&out),
            crate::tasks::MoveError::TooManyBlockers { count: 17, max: 16 }.to_string(),
            "the refusal names the deduplicated raw count and the limit",
        );
        assert!(facade.waited.lock().is_empty(), "the refusal never reaches the facade");

        let mut with_duplicate: Vec<String> = (0..16).map(|n| format!("b-{n:02}")).collect();
        with_duplicate.push("b-00".to_owned());
        let accepted = Wait { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({
                "id": "t-1",
                "kind": "dependency",
                "on": with_duplicate,
                "version": 0,
            })))
            .await;
        assert!(
            !accepted.is_error,
            "sixteen unique ids plus a duplicate dedupe within the cap: {accepted:?}",
        );
        assert_eq!(facade.waited.lock().len(), 1, "the accepted wait reaches the facade once");
    }

    /// A non-dependency wait carrying `on` is refused at the tool with the
    /// one sentence naming its kind, before anything reaches the facade.
    #[tokio::test]
    async fn a_non_dependency_wait_refuses_on() {
        for (kind, extra) in [
            (
                "user",
                serde_json::json!({
                    "ask": "clarification",
                    "question": "Which way?",
                    "on": ["t-2"],
                }),
            ),
            ("resource", serde_json::json!({ "on": ["t-2"] })),
            ("orchestrator", serde_json::json!({ "question": "ship it?", "on": ["t-2"] })),
        ] {
            let facade = Arc::new(MockTasksFacade::default());
            let mut payload = serde_json::json!({ "id": "t-1", "kind": kind, "version": 0 });
            for (key, value) in extra.as_object().expect("the kind's own fields") {
                payload[key.as_str()] = value.clone();
            }
            let out = Wait { facade: facade.clone(), slot: orchestrator_slot() }
                .call(input(payload))
                .await;
            assert!(out.is_error, "a {kind} wait names no blockers");
            let expected = match kind {
                "user" => crate::tasks::blockers_need_a_dependency(WaitingKind::User),
                "resource" => crate::tasks::blockers_need_a_dependency(WaitingKind::Resource),
                _ => crate::tasks::blockers_need_a_dependency(WaitingKind::Orchestrator),
            };
            assert_eq!(text_of(&out), expected, "the refusal names the kind ({kind})");
            assert!(facade.waited.lock().is_empty(), "the refusal never reaches the facade");
        }
    }

    /// A session resumed with the pre-array catalogue sends `on` as a string;
    /// the tool names the stale catalogue and the way out rather than
    /// surfacing a bare type error.
    #[tokio::test]
    async fn a_legacy_string_on_is_refused_with_the_stale_catalogue_hint() {
        let facade = Arc::new(MockTasksFacade::default());
        let out = Wait { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({
                "id": "t-1",
                "kind": "dependency",
                "on": "t-9",
                "version": 0,
            })))
            .await;
        assert!(out.is_error, "a string on is refused");
        let said = text_of(&out);
        for clause in [
            "`on` is now an array of one or more task ids",
            "re-issue the call with `on: [\"<id>\"]`",
            "have the user restart the session",
            "catalogue",
        ] {
            assert!(said.contains(clause), "the refusal owes {clause:?}: {said}");
        }
        assert!(facade.waited.lock().is_empty(), "the refusal never reaches the facade");

        // A non-dependency kind with a string `on` keeps its kind-naming
        // refusal rather than falling through to a bare type error.
        for (kind, extra) in [
            ("user", serde_json::json!({ "ask": "clarification", "question": "Which way?" })),
            ("resource", serde_json::json!({})),
            ("orchestrator", serde_json::json!({ "question": "ship it?" })),
        ] {
            let facade = Arc::new(MockTasksFacade::default());
            let mut payload =
                serde_json::json!({ "id": "t-1", "kind": kind, "on": "t-9", "version": 0 });
            for (key, value) in extra.as_object().expect("the kind's own fields") {
                payload[key.as_str()] = value.clone();
            }
            let out = Wait { facade: facade.clone(), slot: orchestrator_slot() }
                .call(input(payload))
                .await;
            assert!(out.is_error, "a {kind} wait with a string on is refused");
            let expected = match kind {
                "user" => crate::tasks::blockers_need_a_dependency(WaitingKind::User),
                "resource" => crate::tasks::blockers_need_a_dependency(WaitingKind::Resource),
                _ => crate::tasks::blockers_need_a_dependency(WaitingKind::Orchestrator),
            };
            assert_eq!(text_of(&out), expected, "the refusal names the kind ({kind})");
            assert!(facade.waited.lock().is_empty(), "the refusal never reaches the facade");
        }

        // A missing or unknown kind falls back to the stale-catalogue hint.
        let facade = Arc::new(MockTasksFacade::default());
        let out = Wait { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "id": "t-1", "on": "t-9", "version": 0 })))
            .await;
        assert!(out.is_error, "a string on with no kind is refused");
        assert!(
            text_of(&out).contains("`on` is now an array of one or more task ids"),
            "the refusal keeps the array hint: {}",
            text_of(&out),
        );
    }

    /// Both task reads say where the derived `blocks` list comes from (the
    /// live rows waiting directly on the row, sorted) and name the spend
    /// stamp: `expired_at` is part of the wait's deadline fields now that
    /// the read emits it, so a caller can tell a spent wait from a live one
    /// without opening one.
    #[test]
    fn the_task_read_descriptions_name_blocks() {
        let facade = MockTasksFacade::new().into_arc();
        let slot = orchestrator_slot();
        let list = List { facade: facade.clone(), slot: slot.clone() };
        let get = Get { facade, slot };
        for (name, description, clause) in [
            (
                "tasks__list",
                list.description(),
                "`blocks` (the ids of the live rows waiting directly on it, sorted) when it \
                 blocks any",
            ),
            (
                "tasks__get",
                get.description(),
                "`blocks` (the ids of the live rows waiting directly on it, sorted, empty when \
                 none)",
            ),
        ] {
            assert!(
                description.contains(clause),
                "{name} does not name the derived blocks list: {description}",
            );
        }
        for (name, description) in
            [("tasks__list", list.description()), ("tasks__get", get.description())]
        {
            for field in ["`due_at`", "`ran_at`", "`expired_at`"] {
                assert!(description.contains(field), "{name} names {field}: {description}");
            }
        }
    }

    /// Every write names the version it read, so an update that names none
    /// is refused before the facade sees it.
    #[tokio::test]
    async fn update_refuses_a_write_that_names_no_version() {
        let facade = Arc::new(MockTasksFacade::default());
        let out = Update { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "id": "t-1", "status": "pending" })))
            .await;
        assert!(out.is_error, "a write names the version it read");
        assert!(
            text_of(&out).contains("names the version"),
            "the refusal states the rule: {:?}",
            text_of(&out),
        );
        assert!(facade.updated.lock().is_empty(), "the facade is never reached");
    }

    /// A delete echoes what went, in the adopted envelope: the record as
    /// it stood, plus the cascade's own count - the row has to say how
    /// much of the tree went with it. The record is compared to
    /// `task_to_json` whole, so an echo trimmed to a couple of fields
    /// cannot read as the record.
    #[tokio::test]
    async fn delete_echoes_the_removed_record_and_the_cascade_count() {
        let facade = Arc::new(MockTasksFacade::default());
        *facade.delete_result.lock() =
            Some(Ok(RemovedTaskTree { task: sample_task(), descendants_removed: 2 }));
        let out = Delete { facade, slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "id": "t-1", "version": 0 })))
            .await;
        assert!(!out.is_error, "delete succeeds: {out:?}");
        assert_eq!(out.blocks.len(), 1, "the envelope stays one text block: {out:?}");
        let json: serde_json::Value =
            serde_json::from_str(text_of(&out)).expect("the result is the adopted envelope");
        assert_eq!(json["status"], "deleted");
        assert_eq!(
            json["removed"],
            task_to_json(&sample_task()),
            "the echo is the whole record, not a hand-picked subset: {json}",
        );
        assert_eq!(json["descendants_removed"], 2);
    }

    /// The count is always there: a leaf delete says zero rather than
    /// leaving the field out, so a reader never has to tell an omitted
    /// count from a cascade that took nothing.
    #[tokio::test]
    async fn a_delete_with_no_children_still_states_the_count() {
        let facade = Arc::new(MockTasksFacade::default());
        *facade.delete_result.lock() =
            Some(Ok(RemovedTaskTree { task: sample_task(), descendants_removed: 0 }));
        let out = Delete { facade, slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "id": "t-1", "version": 0 })))
            .await;
        assert!(!out.is_error, "delete succeeds: {out:?}");
        let json: serde_json::Value =
            serde_json::from_str(text_of(&out)).expect("the result is the adopted envelope");
        assert_eq!(json["descendants_removed"], 0, "a leaf states its count: {json}");
    }

    #[tokio::test]
    async fn update_states_only_the_fields_it_was_given() {
        let facade = Arc::new(MockTasksFacade::default());
        *facade.update_result.lock() = Some(Ok(sample_task()));
        let out = Update { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({
                "id": "t-1",
                "status": "waiting",
                "detail": "why",
                "links_add": [{ "target": "x" }],
                "version": 0
            })))
            .await;
        assert!(!out.is_error, "update succeeds: {out:?}");
        let patch = &facade.updated.lock()[0].2;
        assert_eq!(patch.status, Some(TaskStatus::Waiting));
        assert_eq!(patch.detail.as_deref(), Some("why"), "the detail lands with the link");
        assert_eq!(patch.links_add.len(), 1, "the stated link reaches the facade");
        assert_eq!(patch.links_add[0].target, "x");
        assert_eq!(patch.subject, None, "an unstated field is left alone");
        assert_eq!(patch.owner, None, "an unstated field is left alone");
    }

    /// One call through the catalogue, answered as the text and error flag
    /// the sweep reads.
    async fn call_listed_tool(
        catalogue: &Catalogue,
        name: &str,
        arguments: serde_json::Value,
    ) -> (String, bool) {
        let reply = forge_sdk::host_tools::HostToolProvider::call(catalogue, name, arguments).await;
        let text = match reply.content.first() {
            Some(forge_sdk::host_tools::HostToolContentBlock::Text { text }) => text.clone(),
            _ => String::new(),
        };
        (text, reply.is_error)
    }

    /// A value of the advertised shape, so a property the schema names
    /// parses unless the struct behind it disagrees; array items and objects
    /// are built from their own schema for the same reason.
    fn dummy_value(schema: &serde_json::Value) -> serde_json::Value {
        if let Some(first) = schema["enum"].as_array().and_then(|values| values.first()) {
            return first.clone();
        }
        match schema["type"].as_str() {
            Some("integer" | "number") => serde_json::json!(0),
            Some("boolean") => serde_json::json!(true),
            Some("array") => match schema["items"]["type"].as_str() {
                None => serde_json::json!([]),
                Some("object") => serde_json::json!([dummy_object(&schema["items"])]),
                Some(_) => serde_json::json!([dummy_value(&schema["items"])]),
            },
            Some("object") => dummy_object(schema),
            _ => serde_json::json!("probe"),
        }
    }

    /// An object carrying the schema's required properties, so a nested
    /// value the sweep sends is one the advertised shape accepts.
    fn dummy_object(schema: &serde_json::Value) -> serde_json::Value {
        let mut map = serde_json::Map::new();
        for name in schema["required"].as_array().into_iter().flatten() {
            let Some(name) = name.as_str() else { continue };
            let value = schema["properties"]
                .get(name)
                .map_or_else(|| serde_json::json!("probe"), dummy_value);
            map.insert(name.to_owned(), value);
        }
        serde_json::Value::Object(map)
    }

    /// **Every property a served task schema advertises is one its args
    /// struct parses, and every tool refuses a field it does not
    /// advertise.** The ten-verb refusal test is hand-built, so a verb
    /// added later could ship a schema property its struct drops or retypes,
    /// or an args struct without `deny_unknown_fields`, with every earlier
    /// test green. This reads the catalogue `add_tools` builds, so a verb
    /// that registers is covered without being named here; each violation
    /// names the tool and the property or field it caught.
    ///
    /// The property half sends a value of the advertised shape - every
    /// advertised enum member, not only the first - and any `invalid
    /// arguments` answer is the schema and the struct disagreeing, whether
    /// the key is unknown, its type no longer fits, or a member no variant
    /// accepts. Business refusals word themselves differently and are not
    /// this sweep's question; the control call keys on the same wording, so
    /// a tool that words its parse refusal otherwise fails here rather than
    /// leaving the property loop silently blind. The sweep reads the
    /// declaration the engine receives and returns the names it checked
    /// beside the violations, so an empty or partial read cannot pass as
    /// clean.
    async fn schema_property_violations(catalogue: &Catalogue) -> (Vec<String>, Vec<String>) {
        let mut checked = Vec::new();
        let mut violations = Vec::new();
        for spec in &catalogue.declaration().tools {
            let name = spec.name.clone();
            checked.push(name.clone());
            let schema = &spec.input_schema;
            let properties = schema["properties"]
                .as_object()
                .unwrap_or_else(|| panic!("{name} serves no properties object: {spec:?}"));
            let required: Vec<&str> = schema["required"]
                .as_array()
                .map(|names| names.iter().filter_map(|name| name.as_str()).collect())
                .unwrap_or_default();
            let arguments = |property: &str, value: serde_json::Value| {
                let mut map = serde_json::Map::new();
                for field in &required {
                    let value = properties
                        .get(*field)
                        .map_or_else(|| serde_json::json!("probe"), dummy_value);
                    map.insert((*field).to_owned(), value);
                }
                map.insert(property.to_owned(), value);
                serde_json::Value::Object(map)
            };
            // The control first: an advertised property the struct refused
            // would be caught below, but a struct that refuses nothing
            // accepts it, so only this seeded field shows the refusal
            // exists at all.
            let (text, _) = call_listed_tool(
                catalogue,
                &name,
                arguments("seeded_invented_field", serde_json::json!("x")),
            )
            .await;
            // The control keys on the same wording the property loop does:
            // a tool whose parse refusal is worded differently must not pass
            // here while the loop below sits blind to its drifts.
            if !(text.starts_with("invalid arguments:")
                && text.contains("unknown field `seeded_invented_field`"))
            {
                violations.push(format!("{name} does not refuse an invented field: {text}"));
            }
            for property in properties.keys() {
                // Every advertised member of an enum is sent, not only the
                // first: a member the Rust enum lacks is otherwise invisible.
                let members = match properties[property]["enum"].as_array() {
                    Some(members) => members.clone(),
                    None => vec![dummy_value(&properties[property])],
                };
                for member in members {
                    let (text, _) =
                        call_listed_tool(catalogue, &name, arguments(property, member)).await;
                    if text.starts_with("invalid arguments:") {
                        violations.push(format!(
                            "{name} advertises `{property}` but its args struct refuses it: {text}"
                        ));
                        break;
                    }
                }
            }
        }
        (checked, violations)
    }

    /// **The sweep is shown to reject before its clean answer is
    /// believed.** Five synthetic tools pin its five halves - a property
    /// its struct refuses, a struct that refuses nothing, a schema enum
    /// member no Rust variant backs, a parse refusal worded differently
    /// from the predicate the sweep keys on, and one carrying the predicate
    /// past its start - so a refactor that quietly drops or loosens any
    /// half fails here by name.
    #[tokio::test]
    async fn the_schema_property_sweep_catches_both_drifts() {
        #[derive(Clone, Copy)]
        enum Behavior {
            Deny(&'static str),
            Tolerant,
            SecondMember,
        }

        struct Synthetic {
            name: &'static str,
            schema: serde_json::Value,
            behavior: Behavior,
        }

        impl HostTool for Synthetic {
            fn name(&self) -> &'static str {
                self.name
            }

            fn description(&self) -> &'static str {
                "a synthetic task door for the sweep's negative control"
            }

            fn input_schema(&self) -> Value {
                self.schema.clone()
            }

            fn call(&self, input: Value) -> BoxFuture<'_, HostToolOutput> {
                Box::pin(async move {
                    match self.behavior {
                        // A schema advertising a property its args struct refuses,
                        // a parse refusal worded off the sweep's predicate (a
                        // substring control would pass it while the property loop
                        // sat blind), and one carrying the predicate mid-string
                        // rather than leading (a `contains` loosening would pass it
                        // while the prefix-keyed loop sat blind).
                        Behavior::Deny(prefix) => {
                            #[derive(serde::Deserialize)]
                            #[serde(deny_unknown_fields)]
                            struct Args {}
                            match serde_json::from_value::<Args>(input) {
                                Ok(_) => HostToolOutput::text("accepted"),
                                Err(err) => tool_error(format!("{prefix}{err}")),
                            }
                        }
                        // An args struct that refuses no field.
                        Behavior::Tolerant => {
                            #[derive(serde::Deserialize)]
                            struct Args {
                                #[serde(flatten)]
                                rest: std::collections::BTreeMap<String, serde_json::Value>,
                            }
                            match serde_json::from_value::<Args>(input) {
                                Ok(args) => HostToolOutput::text(format!(
                                    "accepted {} fields",
                                    args.rest.len()
                                )),
                                Err(err) => tool_error(format!("invalid arguments: {err}")),
                            }
                        }
                        // A schema enum whose second member no Rust variant backs:
                        // a first-member-only sweep would stay green here.
                        Behavior::SecondMember => {
                            #[derive(serde::Deserialize)]
                            #[serde(rename_all = "lowercase")]
                            enum Mode {
                                Backed,
                            }
                            #[derive(serde::Deserialize)]
                            #[serde(deny_unknown_fields)]
                            struct Args {
                                #[serde(default)]
                                mode: Option<Mode>,
                            }
                            match serde_json::from_value::<Args>(input) {
                                Ok(args) => {
                                    let _ = args.mode;
                                    HostToolOutput::text("accepted")
                                }
                                Err(err) => tool_error(format!("invalid arguments: {err}")),
                            }
                        }
                    }
                })
            }
        }

        let tool = |name: &'static str, schema: serde_json::Value, behavior: Behavior| Synthetic {
            name,
            schema,
            behavior,
        };
        let empty = serde_json::json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false,
        });
        let server = HostToolSet::new()
            .tool(tool(
                "tasks__phantom_property",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "phantom": { "type": "string", "description": "advertised, never accepted" },
                    },
                    "additionalProperties": false,
                }),
                Behavior::Deny("invalid arguments: "),
            ))
            .tool(tool("tasks__tolerant_fields", empty.clone(), Behavior::Tolerant))
            .tool(tool(
                "tasks__second_member_unbacked",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "mode": { "type": "string", "enum": ["backed", "unbacked"] },
                    },
                    "additionalProperties": false,
                }),
                Behavior::SecondMember,
            ))
            .tool(tool(
                "tasks__other_wording",
                empty.clone(),
                Behavior::Deny("bad arguments: "),
            ))
            .tool(tool(
                "tasks__mid_string_wording",
                empty,
                Behavior::Deny("note: invalid arguments: "),
            ))
            .build();
        let (checked, violations) = schema_property_violations(&server).await;
        assert_eq!(checked.len(), 5, "the sweep read every synthetic tool: {checked:?}");
        // The phantom is optional, so the seeded control call is clean and
        // only the property loop can produce this violation: deleting that
        // loop would leave the sweep blind to the drift, and this fails.
        assert!(
            violations.iter().any(|violation| violation.contains(
                "tasks__phantom_property advertises `phantom` but its args struct refuses it"
            )),
            "the sweep names the advertised-but-refused property: {violations:?}",
        );
        assert!(
            !violations.iter().any(|violation| violation
                .contains("tasks__phantom_property does not refuse an invented field")),
            "the phantom's own control call is clean, so the violation above is the property \
             loop's: {violations:?}",
        );
        assert!(
            violations.iter().any(|violation| violation.contains("tasks__tolerant_fields")
                && violation.contains("does not refuse an invented field")),
            "the sweep names the struct without the refusal: {violations:?}",
        );
        assert!(
            violations.iter().any(|violation| violation.contains(
                "tasks__second_member_unbacked advertises `mode` but its args struct refuses it"
            )),
            "the sweep sends enum members past the first: {violations:?}",
        );
        assert!(
            violations.iter().any(|violation| violation.contains("tasks__other_wording")
                && violation.contains("does not refuse an invented field")),
            "a differently-worded parse refusal fails the control: {violations:?}",
        );
        assert!(
            violations.iter().any(|violation| violation.contains("tasks__mid_string_wording")
                && violation.contains("does not refuse an invented field")),
            "the refusal predicate is anchored to the start: {violations:?}",
        );
    }

    /// **The served task catalogues pass the sweep, and the sweep reads all
    /// of each.** Both kinds `add_tools` builds are swept, so a verb
    /// registered in either arm is covered; the declaration the engine
    /// receives and the builder's own `tool_names` must agree, and the
    /// names the sweep checked must cover the declared tools before the
    /// verdict is believed; the floor keeps an empty or narrowed catalogue
    /// from passing as clean.
    #[tokio::test]
    async fn every_advertised_task_schema_property_parses_into_its_args_struct() {
        for (orchestrator, floor) in [(true, 11), (false, 7)] {
            let catalogue = add_tools(
                HostToolSet::new(),
                MockTasksFacade::new().into_arc(),
                orchestrator_slot(),
                orchestrator,
            )
            .build();
            let advertised: Vec<String> =
                catalogue.declaration().tools.iter().map(|decl| decl.name.clone()).collect();
            let registered: Vec<String> = catalogue.tool_names();
            assert_eq!(
                advertised, registered,
                "the declaration the engine receives carries every name the builder registered \
                 (orchestrator={orchestrator})",
            );
            assert!(
                advertised.len() >= floor,
                "the sweep read {} task tools for orchestrator={orchestrator}, fewer than the \
                 {floor} verbs that exist there",
                advertised.len(),
            );
            let (checked, violations) = schema_property_violations(&catalogue).await;
            assert_eq!(
                checked, advertised,
                "the sweep checked every declared task tool, no subset of it \
                 (orchestrator={orchestrator})",
            );
            assert!(
                violations.is_empty(),
                "a served schema property and its args struct have drifted apart \
                 (orchestrator={orchestrator}): {violations:?}",
            );
        }
    }

    /// **Every movable field parses into the patch it names.** The
    /// reported failure was a call that reached the board as `id` and
    /// `version` alone (2026-12-01), so the parse is pinned one case per
    /// field - fifteen cases for fifteen fields - through the tool into
    /// the write seam: a field dropped on the way to the patch fails its
    /// own case here.
    #[tokio::test]
    async fn update_parses_every_movable_field() {
        type Check = fn(&TaskPatch);
        let cases: Vec<(&'static str, serde_json::Value, Check)> = vec![
            ("subject", serde_json::json!({ "subject": "new row text" }), |patch| {
                assert_eq!(patch.subject.as_deref(), Some("new row text"));
            }),
            ("active_form", serde_json::json!({ "active_form": "moving the row" }), |patch| {
                assert_eq!(patch.active_form.as_deref(), Some("moving the row"));
            }),
            ("detail", serde_json::json!({ "detail": "why it moves" }), |patch| {
                assert_eq!(patch.detail.as_deref(), Some("why it moves"));
            }),
            ("status", serde_json::json!({ "status": "in_progress" }), |patch| {
                assert_eq!(patch.status, Some(TaskStatus::InProgress));
            }),
            ("owner", serde_json::json!({ "owner": "orchestrator" }), |patch| {
                assert_eq!(patch.owner.as_deref(), Some("orchestrator"));
            }),
            ("parent", serde_json::json!({ "parent": "gone-parent" }), |patch| {
                assert_eq!(patch.parent.as_deref(), Some("gone-parent"));
            }),
            ("estimate", serde_json::json!({ "estimate": "2h" }), |patch| {
                assert_eq!(patch.estimate.as_deref(), Some("2h"));
            }),
            ("rank", serde_json::json!({ "rank": 3 }), |patch| {
                assert_eq!(patch.rank, Some(3));
            }),
            ("verify", serde_json::json!({ "verify": "user" }), |patch| {
                assert_eq!(patch.verify, Some(Verify::User));
            }),
            ("parked", serde_json::json!({ "parked": true }), |patch| {
                assert_eq!(patch.parked, Some(true));
            }),
            (
                "links_add",
                serde_json::json!({ "links_add": [{ "kind": "pr", "target": "docs/x.md" }] }),
                |patch| {
                    assert_eq!(patch.links_add.len(), 1);
                    assert_eq!(patch.links_add[0].target, "docs/x.md");
                    assert_eq!(patch.links_add[0].kind, Some(LinkKind::Pr));
                },
            ),
            ("links_remove", serde_json::json!({ "links_remove": ["docs/x.md"] }), |patch| {
                assert_eq!(patch.links_remove, vec!["docs/x.md".to_owned()]);
            }),
            (
                "evidence",
                serde_json::json!({
                    "evidence": { "commit": "df654b7a", "excerpt": "the gate's sample" }
                }),
                |patch| {
                    let evidence = patch.evidence.as_ref().expect("the claim reaches the seam");
                    assert_eq!(evidence.commit.as_deref(), Some("df654b7a"));
                    assert_eq!(evidence.excerpt.as_deref(), Some("the gate's sample"));
                },
            ),
            ("due", serde_json::json!({ "due": "1h" }), |patch| {
                assert_eq!(patch.due.as_deref(), Some("1h"));
            }),
            ("default", serde_json::json!({ "default": "reask" }), |patch| {
                assert_eq!(patch.default, Some(DefaultIfIgnored::Reask));
            }),
        ];

        for (field, fragment, check) in cases {
            let facade = Arc::new(MockTasksFacade::default());
            *facade.update_result.lock() = Some(Ok(sample_task()));
            let mut value = serde_json::json!({ "id": "t-1", "version": 4 });
            let object = value.as_object_mut().expect("an object");
            for (key, part) in fragment.as_object().expect("an object fragment") {
                object.insert(key.clone(), part.clone());
            }
            let out = Update { facade: facade.clone(), slot: orchestrator_slot() }
                .call(input(value))
                .await;
            assert!(!out.is_error, "{field} parses: {out:?}");
            let patch = &facade.updated.lock()[0].2;
            assert_eq!(patch.version, Some(4), "{field} keeps the version it was given");
            check(patch);
        }
    }

    /// **The JSON seam classifies a claimless block as claimless.** Three
    /// shapes a model actually sends - a repo alone, a whitespace-only
    /// commit or path, and a misspelled key serde ignores - carry an
    /// `evidence` object that names no claim. Each must reach the real
    /// gate as the claimless refusal (the object arrived and named
    /// nothing), not as the missing one and not as a parse error. Driven
    /// through `Update::call` and the production facade, so the serde
    /// seam, the trim in `EvidenceDraft::to_evidence` and the gate's own
    /// classification are all exercised.
    #[tokio::test]
    async fn the_json_seam_classifies_claimless_blocks_as_claimless() {
        let (ws, _rx) = crate::workspace::Workspace::testing_stub();
        ws.seed_test_project("myproj", "/tmp/claimless-seam");
        ws.record_connected_session("/tmp/claimless-seam", "orchestrator-uuid", None);
        let slot = orchestrator_slot();
        let facade: Arc<dyn TasksFacade> = ProdTasksFacade::from_arc(&ws);

        for (name, evidence) in [
            ("repo only", serde_json::json!({ "repo": "/tmp/claimless-seam" })),
            ("blank commit", serde_json::json!({ "commit": "   " })),
            ("blank path", serde_json::json!({ "path": "\t " })),
            ("misspelled key", serde_json::json!({ "committ": "abc1234" })),
        ] {
            let row = facade
                .create_task(
                    &slot,
                    task_draft(&format!("claimless seam: {name}"), None, None, None),
                )
                .expect("the row is created");
            let out = Update { facade: facade.clone(), slot: slot.clone() }
                .call(input(serde_json::json!({
                    "id": row.id.as_str(),
                    "version": row.version,
                    "status": "completed",
                    "evidence": evidence,
                })))
                .await;
            assert!(out.is_error, "{name} is refused: {out:?}");
            let said = text_of(&out);
            assert!(
                said.contains("this row's `evidence` object named no claim"),
                "{name} classifies as the claimless refusal: {said}",
            );
            assert!(!said.contains("invalid arguments"), "{name} is not a parse error: {said}");
        }
    }

    fn sample_task() -> Task {
        Task {
            id: TaskId::from("t-1"),
            project_name: "myproj".to_owned(),
            subject: "Merge peers and threads".to_owned(),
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
            created_at: SystemTime::UNIX_EPOCH,
            updated_at: SystemTime::UNIX_EPOCH,
        }
    }

    /// The spelling a caller reads in a result, the spelling it must send
    /// back, and the spelling the description names are the same six. Every
    /// one of those sites writes them out by hand rather than deriving them
    /// from the enum, so nothing else pins them to it.
    #[test]
    fn the_status_spellings_agree_across_the_output_and_both_schemas() {
        for (status, spelling) in [
            (TaskStatus::Pending, "pending"),
            (TaskStatus::InProgress, "in_progress"),
            (TaskStatus::Waiting, "waiting"),
            (TaskStatus::Completed, "completed"),
            (TaskStatus::Failed, "failed"),
            (TaskStatus::Canceled, "canceled"),
        ] {
            assert_eq!(status_str(status), spelling, "a result reads {status:?} as {spelling}");
        }
        for schema in [
            Create { facade: MockTasksFacade::new().into_arc(), slot: orchestrator_slot() }
                .input_schema(),
            Update { facade: MockTasksFacade::new().into_arc(), slot: orchestrator_slot() }
                .input_schema(),
        ] {
            let spelled: Vec<&str> = schema["properties"]["status"]["enum"]
                .as_array()
                .expect("the status property carries an enum")
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect();
            assert_eq!(
                spelled,
                ["pending", "in_progress", "waiting", "completed", "failed", "canceled"],
                "a caller must be able to send back what it read",
            );
        }

        // The description is the site an agent reads BEFORE it writes anything,
        // and the one nothing checks: it named `blocked` for a release after
        // the enum dropped it, so a session following it took a hard
        // `invalid arguments` where the schema would have said the same thing
        // more cheaply.
        let description =
            Update { facade: MockTasksFacade::new().into_arc(), slot: orchestrator_slot() }
                .description()
                .to_owned();
        for spelling in ["pending", "in_progress", "waiting", "completed", "failed", "canceled"] {
            assert!(
                description.contains(spelling),
                "the description does not name {spelling}, which the schema accepts",
            );
        }
        assert!(
            !description.contains("blocked"),
            "the description names a status the enum no longer carries",
        );
    }

    /// Every field the list description promises is in the block the model
    /// reads, spelled the way the description spells it, carrying the value
    /// its own field holds - the optional entries are one shared tuple, so
    /// a crossed pair of sources would otherwise read as correct. An
    /// unclaimed task carries no `owner` key at all (a sentinel would make
    /// the field unreadable), and a claimed one names its owner by label.
    #[test]
    fn a_task_block_carries_the_named_fields() {
        let task = Task {
            active_form: Some("Merging".to_owned()),
            detail: Some("why".to_owned()),
            estimate: Some(Estimate { words: "1d".to_owned(), secs: 86_400 }),
            links: vec![TaskLink {
                kind: LinkKind::Pr,
                label: Some("PR #9".to_owned()),
                target: "https://example.invalid/pull/9".to_owned(),
                state: None,
                last_check: None,
                added_at: SystemTime::UNIX_EPOCH,
            }],
            parent: Some(TaskId::from("epic")),
            owner: Some(SessionSlot::orchestrator("TestOrg", "myproj")),
            ..sample_task()
        };
        let json = task_to_json(&task);
        for key in [
            "id",
            "project",
            "subject",
            "status",
            "active_form",
            "detail",
            "artifact",
            "estimate",
            "parent",
            "owner",
            "created_at",
            "updated_at",
        ] {
            assert!(json.get(key).is_some(), "the task block carries {key}: {json}");
        }
        for (key, value) in [
            ("id", "t-1"),
            ("project", "myproj"),
            ("subject", "Merge peers and threads"),
            ("status", "pending"),
            ("active_form", "Merging"),
            ("detail", "why"),
            ("artifact", "PR #9"),
            ("estimate", "1d"),
            ("parent", "epic"),
            ("owner", "orchestrator"),
        ] {
            assert_eq!(
                json.get(key).and_then(serde_json::Value::as_str),
                Some(value),
                "the block's {key} is the task's own {key}: {json}",
            );
        }
        let unclaimed = task_to_json(&sample_task());
        assert!(
            unclaimed.get("owner").is_none(),
            "an unclaimed task carries no owner key: {unclaimed}",
        );
        let claimed = task_to_json(&Task {
            owner: Some(SessionSlot::thread("TestOrg", "myproj", "steward")),
            ..sample_task()
        });
        assert_eq!(claimed.get("owner").and_then(serde_json::Value::as_str), Some("steward"),);
    }

    /// The description is the site a caller reads as it reaches for the
    /// tool, and the failure this fixes is a caller sending the short form
    /// it was told. Pinned per tool, so a later edit cannot drop the rule
    /// from one of the four verbs that resolve an id.
    #[test]
    fn every_task_tool_description_states_the_id_prefix_rule() {
        let facade = MockTasksFacade::new().into_arc();
        let slot = orchestrator_slot();
        let claim = Claim { facade: facade.clone(), slot: slot.clone() };
        let update = Update { facade: facade.clone(), slot: slot.clone() };
        let wait = Wait { facade: facade.clone(), slot: slot.clone() };
        let delete = Delete { facade: facade.clone(), slot: slot.clone() };
        let create = Create { facade: facade.clone(), slot: slot.clone() };
        let list = List { facade: facade.clone(), slot: slot.clone() };
        for (name, description, schema, also_named) in [
            ("tasks__claim", claim.description(), claim.input_schema(), &[] as &[&str]),
            ("tasks__update", update.description(), update.input_schema(), &[]),
            ("tasks__wait", wait.description(), wait.input_schema(), &["on"]),
            ("tasks__delete", delete.description(), delete.input_schema(), &[]),
        ] {
            for clause in [
                "unique prefix of one",
                // An exact id is a name, not a prefix of a longer one, and
                // no other site says so.
                "an exact id wins over any longer id that starts with it",
                "refused with the matching rows named",
            ] {
                assert!(
                    description.contains(clause),
                    "{name} does not state the rule ({clause}): {description}",
                );
            }
            for property_name in ["id"].into_iter().chain(also_named.iter().copied()) {
                let property =
                    schema["properties"][property_name]["description"].as_str().unwrap_or_else(
                        || panic!("{name} carries no {property_name} property description"),
                    );
                assert!(
                    property.contains("unique prefix"),
                    "{name}'s {property_name} property does not carry the rule: {property}",
                );
            }
        }
        // `parent` is an id a caller states too: the two writes store the
        // row it names, and the list narrows by it.
        for (name, schema) in [
            ("tasks__create", create.input_schema()),
            ("tasks__update", update.input_schema()),
            ("tasks__list", list.input_schema()),
        ] {
            let property = schema["properties"]["parent"]["description"]
                .as_str()
                .unwrap_or_else(|| panic!("{name} carries no parent property description"));
            assert!(
                property.contains("unique prefix"),
                "{name}'s parent property does not carry the rule: {property}",
            );
        }
    }

    /// The delete states the ask gate the way the update does (#2251): a
    /// caller reaching for the verb learns a row waiting on the user - a
    /// look or a question - is not its to take, so the refusal is never
    /// the first word about it. The update's own look clause is the
    /// precedent - each description clause the verb depends on carries a
    /// test that fails when it goes missing.
    #[test]
    fn the_delete_description_states_the_ask_gate() {
        let facade = MockTasksFacade::new().into_arc();
        let slot = orchestrator_slot();
        let delete = Delete { facade, slot };
        let description = delete.description();
        for clause in [
            "A row waiting on the user is not a delete's to take",
            "the board's answer or approve settles it",
            "refused rather than taken as a way around the ask",
        ] {
            assert!(
                description.contains(clause),
                "tasks__delete does not state the rule ({clause}): {description}",
            );
        }
    }

    /// The dependency chain is shipped text (#2415): a dependency wait is
    /// on the task or tasks it names, not on the user, so `verify: user` on the row
    /// or its epic leaves the waiting row movable and deletable and the
    /// chain is cleared by the last blocker's end.
    #[test]
    fn the_wait_and_delete_descriptions_state_the_dependency_chain() {
        let facade = MockTasksFacade::new().into_arc();
        let slot = orchestrator_slot();
        let wait = Wait { facade: facade.clone(), slot: slot.clone() };
        let delete = Delete { facade, slot };
        for clause in [
            "A dependency wait is on the task or tasks it names, not on the user",
            "A blocker parked on the user's look has not ended, so the chain keeps waiting \
             until the user approves it",
            "a row's `verify: user` gates its own completion, not its dependency wait",
            "the row stays movable and deletable",
        ] {
            assert!(
                wait.description().contains(clause),
                "tasks__wait does not state the chain ({clause}): {}",
                wait.description(),
            );
        }
        assert!(
            delete.description().contains("A dependency wait is not such an ask"),
            "tasks__delete does not separate a dependency wait from the user's asks: {}",
            delete.description(),
        );
    }

    /// The re-raise duty is shipped text on both doors: the raise verb names
    /// itself and the direct ask once a user wait's waiting period has passed
    /// or an acknowledgement was forgotten, and the wait verb says every ask
    /// is a board row with its waiting period, re-surfaced with
    /// `tasks__raise` while it runs, asked directly once it passes, and never
    /// a report line alone.
    #[tokio::test]
    async fn the_raise_description_and_wait_description_name_the_re_raise_duty() {
        let facade = MockTasksFacade::new().into_arc();
        let slot = orchestrator_slot();
        let raise = Raise { facade: facade.clone(), slot: slot.clone() };
        let wait = Wait { facade, slot };
        let raise_text = raise.description();
        let wait_text = wait.description();
        assert!(
            format!("{raise_text} {wait_text}").to_lowercase().contains("re-raise"),
            "the doors name the re-raise duty: {raise_text} {wait_text}",
        );
        for clause in [
            "never a report line alone",
            "AskUserQuestion",
            "Once a user wait's waiting period has passed (its `due` has run, parked or not, \
             snoozed or not) and the ask is still unanswered, its default runs: `expire` \
             ends the row canceled, and for an ask `escalate` and `reask` initiate the direct \
             ask; when the drive names an acknowledgement as forgotten, for an ask the direct \
             ask is owed the same way",
            "parked or its snooze is still active",
            "(the row's question and its options)",
            "the seat holding a look shows the proof in the chat as screenshots or measured \
             evidence - never a `documents__hand_off` reviewable card or a \
             `browser_hand_off` - and puts it to the user directly with `AskUserQuestion` \
             (approve or send back) - a thread holding a look does so itself in its own chat, \
             then messages the outcome to its orchestrator, which records the user's approve \
             with `tasks__approve` (a send-back updates the row as before); the orchestrator \
             holding a look shows the proof and asks the user directly itself; never re-ask a \
             question a thread is putting or has put to the user",
            "a thread holding it asks the user directly, records the answer on the row itself \
             with `tasks__answer`",
            "a row whose holding thread is gone - failed or despawned; a sleeping thread is \
             nudged at its next start and is not gone - or an ask on an unowned row - a row \
             with no owner, never a row that was never minted, which `tasks__wait` refuses \
             until taken - after it takes the row with `tasks__update` `owner: \"orchestrator\"`",
            "record it: an ask's answer with `tasks__answer`, an approve with `tasks__approve`, \
             a send-back as the row's existing detail with the user's words composed onto it, \
             re-sent whole (`tasks__get` first) as the row moves back to in_progress with \
             `tasks__update`, then the owner told to resume with `agents__send_message`",
            "A parked user ask stays exempt only until its `due` passes, never past it; a \
             parked look stays exempt past its due and never runs a default; an unparked \
             look's due default still runs (`escalate`/`reask` send the orchestrator a \
             message and spend or re-arm the deadline; `expire` cancels the row) but the \
             look never becomes a due-initiated direct ask and keeps its own approve/send-back \
             path; a snoozed look is not named in the drive's nudge and no thread is nudged \
             for it while its snooze holds; this verb still refuses a parked wait",
        ] {
            assert!(
                raise_text.contains(clause),
                "tasks__raise does not name the re-raise duty ({clause}): {raise_text}",
            );
        }
        for clause in [
            "Every ask on the person other than a thread's four direct cases - non-convergence, \
             a look (a preview the user looks at directly, or the board's \
             `verify: user` look), a fact only the user has, and the brainstorm it owns, \
             which the thread asks directly in its own chat (for a look, showing the proof in \
             the chat as screenshots or measured evidence (not a hand-off) first) - is minted \
             here as a board row waiting on the user, with its waiting period",
            "re-surfaced at each board sweep - at session start, on a drive nudge, and on \
             demand - with `tasks__raise`",
            "once the waiting period has passed (its `due` has passed) and the ask is still \
             unanswered - parked or unparked, snoozed or not - its default runs: `expire` \
             ends the row canceled, and for an ask `escalate` and `reask` initiate the direct \
             ask",
            "the orchestrator records nothing for an ask on a row a thread holds",
            "When the drive names an acknowledgement as forgotten, for an ask the direct ask \
             is owed the same way",
            "a send-back: the row's existing detail with the user's words composed onto it, \
             re-sent whole (`tasks__get` first) as the row moves back to in_progress with \
             `tasks__update`, then the owner told to resume with `agents__send_message`",
            "a row whose holding thread is gone - failed or despawned; a sleeping thread is \
             nudged at its next start and is not gone - or an ask on an unowned row - a row \
             with no owner, never a row that was never minted, which `tasks__wait` refuses \
             until taken - after it takes the row with `tasks__update` `owner: \"orchestrator\"`",
        ] {
            assert!(
                wait_text.contains(clause),
                "tasks__wait does not state the re-raise duty ({clause}): {wait_text}",
            );
        }
        for (name, text) in [("tasks__raise", raise_text), ("tasks__wait", wait_text)] {
            let lower = text.to_lowercase();
            for unqualified in
                ["forgotten, the direct ask is owed", "forgotten the direct ask is owed"]
            {
                assert!(
                    !lower.contains(unqualified),
                    "{name} states the forgotten-acknowledgement clause without 'for an ask' \
                     ({unqualified}): {text}",
                );
            }
        }
    }

    /// The board's row front draws a short title, so the verbs a caller writes
    /// a subject through state the convention **at the field it fills**: one
    /// line, the what, with the why in `detail`. Both doors carry it, since
    /// either can enter a subject and a caller holding one never sees the
    /// other.
    #[test]
    fn the_create_and_update_subjects_are_stated_as_one_short_line() {
        let facade = MockTasksFacade::new().into_arc();
        let slot = orchestrator_slot();
        let create = Create { facade: facade.clone(), slot: slot.clone() };
        let update = Update { facade, slot };
        for (name, schema) in
            [("tasks__create", create.input_schema()), ("tasks__update", update.input_schema())]
        {
            let described = schema["properties"]["subject"]["description"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            for clause in ["one line", "the why goes in `detail`"] {
                assert!(
                    described.contains(clause),
                    "{name}'s subject does not state the convention ({clause}): {described}",
                );
            }
        }
    }

    /// A board row is a pointer, and `tasks__update`'s `detail` replaces the
    /// row's whole detail rather than appending to it: a short note otherwise
    /// wipes the ledger, and a long write is silently tail-cut on the board
    /// while the returned record carries the same cut. `tasks__wait`'s `detail` is the
    /// wait's own field and leaves the row detail alone. Pinned on the
    /// descriptions a caller reads before writing and on the fields it fills.
    #[test]
    fn the_task_texts_state_detail_replaces_and_stays_compact() {
        let facade = MockTasksFacade::new().into_arc();
        let slot = orchestrator_slot();
        let create = Create { facade: facade.clone(), slot: slot.clone() };
        let update = Update { facade: facade.clone(), slot: slot.clone() };
        let get = Get { facade: facade.clone(), slot: slot.clone() };
        let wait = Wait { facade, slot };
        for clause in [
            "`detail` replaces the row's whole detail rather than appending to it",
            "send the full intended text",
            "`tasks__get` first if unsure",
            "check the returned record's detail against what you sent (its length and last line)",
            "target about 2-4 KB and stay under about 5,200 characters",
            "past about 5,500 characters (the measured cut was near 5,650)",
            "Keep a row a pointer",
            "the write still succeeds and bumps the version while the returned record - the \
             row as the write left it - carries the same cut",
            "silently tail-cut on the board",
            "Move long material to a file the row names (a `links` path or the path in `detail`)",
            "`tasks__get` after a large write before believing it",
        ] {
            assert!(
                update.description().contains(clause),
                "tasks__update does not state the detail rule ({clause}): {}",
                update.description(),
            );
        }
        let update_detail = update.input_schema()["properties"]["detail"]["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        for clause in [
            "Replaces the row's whole `detail`",
            "it is not appended",
            "send the full intended text",
            "`tasks__get` first if unsure",
            "check the returned record's detail against what you sent (its length and last line)",
            "the write still succeeds and bumps the version while the returned record - the \
             row as the write left it - carries the same cut",
        ] {
            assert!(
                update_detail.contains(clause),
                "tasks__update's detail property does not state the replace rule \
                 ({clause}): {update_detail}",
            );
        }
        for (name, schema) in
            [("tasks__create", create.input_schema()), ("tasks__update", update.input_schema())]
        {
            let detail = schema["properties"]["detail"]["description"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            for clause in [
                "2-4 KB",
                "under about 5,200 characters",
                "past about 5,500 characters (the measured cut was near 5,650)",
                "Keep the row a pointer",
                "silently tail-cut on the board",
                "move long material to a file the row names (a `links` path or the path in `detail`)",
                "`tasks__get` after a large write",
            ] {
                assert!(
                    detail.contains(clause),
                    "{name}'s detail property does not state the bound ({clause}): {detail}",
                );
            }
        }
        let create_detail = create.input_schema()["properties"]["detail"]["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        assert!(
            create_detail.contains(
                "the create still succeeds while the returned row - the row as the write left it \
                 - carries the same cut",
            ),
            "tasks__create's detail property does not state the silent cut: {create_detail}",
        );
        assert!(
            wait.description().contains(
                "`detail` here is the wait's own field, shown under `waiting.detail` and \
                 separate from the row's `detail`: stating it leaves the row detail alone"
            ),
            "tasks__wait does not separate its detail from the row's: {}",
            wait.description(),
        );
        let wait_detail = wait.input_schema()["properties"]["detail"]["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        assert!(
            wait_detail.contains(
                "The wait's own words, separate from the row's `detail`: setting it leaves the \
                 row detail alone"
            ),
            "tasks__wait's detail property does not separate itself from the row: {wait_detail}",
        );
        for clause in [
            "After a write whose `detail` is past about 5,500 characters (keep rows under about \
             5,200 for margin), `tasks__get` the row and check the returned detail against what \
             you sent (its length and last line) before believing it",
            "silently tail-cut on the board",
            "the write's returned record carries the same cut",
        ] {
            assert!(
                get.description().contains(clause),
                "tasks__get does not state the re-read rule ({clause}): {}",
                get.description(),
            );
        }
    }

    /// The core removes an ended or deleted row from every dependent wait
    /// in the same pass and releases a row whose last blocker went, so the
    /// verb that ends the row moves nobody itself. Pinned on both doors.
    #[test]
    fn the_update_and_delete_descriptions_state_the_waiter_release() {
        let facade = MockTasksFacade::new().into_arc();
        let slot = orchestrator_slot();
        let update = Update { facade: facade.clone(), slot: slot.clone() };
        let delete = Delete { facade, slot };
        for (name, description, remedy) in [
            (
                "tasks__update",
                update.description(),
                "When the row you end is named by another row's dependency wait, the core \
                 removes it from that wait's blocker set in the same pass: a row whose last \
                 blocker went has its wait cleared and returns to pending, and one with \
                 blockers left keeps waiting on the rest",
            ),
            (
                "tasks__delete",
                delete.description(),
                "When the row you delete is named by another row's dependency wait, the core \
                 removes it from that wait's blocker set in the same pass: a row whose last \
                 blocker went has its wait cleared and returns to pending, and one with \
                 blockers left keeps waiting on the rest",
            ),
        ] {
            assert!(
                description.contains(remedy),
                "{name} does not state the waiter release: {description}",
            );
        }
    }

    /// The withdraw door is shipped text (#2340): each verb that reaches a
    /// row waiting on the user states the door - the cancel carrying the
    /// reason, which lands on the row - so a orchestrator reads the way out from
    /// the description it already has in hand, not from a refusal.
    #[test]
    fn the_task_descriptions_state_the_withdraw_door() {
        let facade = MockTasksFacade::new().into_arc();
        let slot = orchestrator_slot();
        let update = Update { facade: facade.clone(), slot: slot.clone() };
        let delete = Delete { facade: facade.clone(), slot: slot.clone() };
        let wait = Wait { facade, slot };
        for (name, description, clauses) in [
            (
                "tasks__update",
                update.description(),
                &[
                    "a cancel of a row waiting on the user is the withdraw door once the ask has",
                    "it needs `detail`, the reason the ask is withdrawn, which lands on the row",
                    "and a cancel stating none - or only what the row already says - is refused",
                ] as &[&str],
            ),
            (
                "tasks__delete",
                delete.description(),
                &[
                    "An ask that has gone moot is withdrawn, not removed",
                    "the reason it goes away, and the row records why",
                ],
            ),
            (
                "tasks__wait",
                wait.description(),
                &[
                    "A wait on the user that has gone moot is withdrawn, not stranded",
                    "row with the reason it goes away (`tasks__update`, `detail`), and the row \
                     records why",
                ],
            ),
        ] {
            for clause in clauses {
                assert!(
                    description.contains(clause),
                    "{name} does not state the door ({clause}): {description}",
                );
            }
        }
    }

    /// The board's Backlog is the `pending` status (#2831): the update is
    /// where an existing row is moved and the create's status property is
    /// where a new one is filed, so both say what pending means and name
    /// ownership as the way to set a row aside. Without it, pending reads as
    /// a parking space the drive then treats as work nobody has taken.
    #[test]
    fn the_task_text_says_pending_is_the_backlog() {
        let facade = MockTasksFacade::new().into_arc();
        let slot = orchestrator_slot();
        let update = Update { facade: facade.clone(), slot: slot.clone() };
        let create = Create { facade, slot };
        let description = update.description();
        for clause in [
            "Pending is the board's Backlog: work kept to look at later, not by itself an \
             assignment and not a promise to start",
            "A pending row that reads ready and unowned is dispatchable; take ownership to set \
             it aside",
        ] {
            assert!(
                description.contains(clause),
                "tasks__update does not state what pending means ({clause}): {description}",
            );
        }
        let status = create.input_schema()["properties"]["status"]["description"]
            .as_str()
            .expect("the status property carries a description")
            .to_owned();
        for clause in [
            "Defaults to pending, the board's Backlog: work kept to look at later, not by \
             itself an assignment",
            "The drive nudges the orchestrator about unowned ready work, so take ownership to set one \
             aside",
        ] {
            assert!(
                status.contains(clause),
                "tasks__create's status property owes the backlog where a row is filed \
                 ({clause}): {status}",
            );
        }
    }

    /// Delete-on-landing is shipped text (#2377): the board is for running
    /// work, so a landed row with no children and no epic above it is
    /// deleted in the same pass rather than left completed. The carve-out
    /// is the board's own: an epic reads `to close` only while it holds
    /// terminal children, so a landed child of an epic - open or already
    /// terminal - is completed and left terminal instead, and a
    /// verify=user child parks in waiting on the user first. The update's
    /// status property is where the caller picks the terminal state, so it
    /// carries all of it.
    #[test]
    fn the_task_descriptions_state_delete_on_landing_and_the_epic_carve_out() {
        let facade = MockTasksFacade::new().into_arc();
        let slot = orchestrator_slot();
        let update = Update { facade: facade.clone(), slot: slot.clone() };
        let delete = Delete { facade, slot };
        for (name, description, clause) in [
            (
                "tasks__update",
                update.description(),
                "The board is for running work: a landed row with no children and no epic \
                 above it is DELETED in the same pass (tasks__delete), never left completed; \
                 a landed row under an epic - open or already terminal - is completed and \
                 left terminal, because the epic reads `to close` only once every child is \
                 terminal (a verify=user child parks in waiting on the user and counts only \
                 once the user approves); and completing the epic's ROOT row closes it and \
                 archives the whole tree",
            ),
            (
                "tasks__delete",
                delete.description(),
                "a landed row - its work merged, delivered or concluded - with no children \
                 and no epic above it is deleted in the same pass, never left completed; a \
                 landed row under an epic - open or already terminal - is completed and left \
                 terminal instead, so the epic can read `to close` (a verify=user row parks \
                 in waiting on the user first)",
            ),
        ] {
            assert!(
                description.contains(clause),
                "{name} does not state the landing rule ({clause}): {description}",
            );
        }
        let status = update.input_schema()["properties"]["status"]["description"]
            .as_str()
            .expect("the status property carries a description")
            .to_owned();
        for clause in [
            "`completed` is not a resting state for a landed row with no children and no \
             epic above it",
            "A landed row under an epic - open or already terminal - stays completed and \
             terminal so the epic can read `to close`; a verify=user row parks in waiting on \
             the user first",
        ] {
            assert!(
                status.contains(clause),
                "the status property owes the rule where the caller picks it ({clause}): \
                 {status}",
            );
        }
    }

    /// An epic child completes when its deliverable is out, not when a
    /// commit lands (#3008): a thread marked its children complete when
    /// their commits landed, before anything was pushed or a PR existed,
    /// and the board read done while nothing had been delivered. Both
    /// shapes ship because the board carries non-PR deliverables, and the
    /// change case names the thread's own checks rather than the orchestrator's
    /// gate. The update description and its status property are the two
    /// sites a caller reads as it picks `completed`, so both carry the
    /// moment. The waiting-completion refusal, the orchestrator-only verify
    /// gate, the deadline fields, the revive and the timer's contract are
    /// stated at the same door.
    #[test]
    fn the_update_description_states_the_delivery_completion_moment() {
        let update =
            Update { facade: MockTasksFacade::new().into_arc(), slot: orchestrator_slot() };
        let description = update.description();
        let schema = update.input_schema();
        let status = schema["properties"]["status"]["description"]
            .as_str()
            .expect("the status property carries a description")
            .to_owned();
        for (site, text) in
            [("the update description", description.to_owned()), ("the status property", status)]
        {
            for clause in [
                "A child of an epic completes when its deliverable is out",
                "for a change, the thread's hand-over is the local head; a verify=user \
                 child is completed by the user's approve, before the merge, and a child \
                 whose cut carries no look gate completes at the cut's merge, or is canceled \
                 with the close's verdict when the cut closes without merging, with the \
                 evidence",
                "for a report or a sweep, concluded means it is handed over",
                "A child the cut abandons or supersedes is canceled by the orchestrator with the \
                 close's verdict, named on the row",
                "Being committed is not the claim",
            ] {
                assert!(
                    text.contains(clause),
                    "{site} does not state when a child completes ({clause}): {text}",
                );
            }
        }
        // The endpoint is session conduct, not status semantics: the tool
        // description carries it, the status argument does not.
        assert!(
            description.contains(
                "The thread lives until the purpose it was spawned for is finished (or the \
                 user ends it, or the cut closes; a refused or abandoned cut releases its \
                 thread even while a PR from it is open) - for a cut, its purpose includes \
                 every PR it produced, the project PR in its own repository that carries the \
                 reviewed head and any PR in another repository it opened or submitted (an \
                 upstream or third-party PR), merged or closed. Completing its row or merging \
                 its project PR is not the purpose finishing, and a live thread with an \
                 unfinished purpose is not a despawn candidate whether or not it holds a row: \
                 the thread itself holds a row it owns on a `tasks__wait` `kind: resource` \
                 wait naming that open PR in `detail`, or stays live without a row. A thread \
                 whose output is not a PR, and that is not a long-running thread, finishes at \
                 hand-over when it has no cut with an open PR. For a long-running thread - a \
                 loop, watcher, steward or long-lived reviewer - the purpose ends only when \
                 the user ends it or says it is no longer wanted. For a cut not yet pushed in \
                 a project with no override, the push itself waits on the user's word, and a \
                 refusal closes the cut; for a PR already in hand under no override, the \
                 user's word gates the merge; a refusal closes the cut."
            ),
            "the update description does not scope the purpose endpoint and its refusal: {description}",
        );
        for stale in [
            "a merged PR, or equally a reviewed local head",
            "lives until the PR that carries the reviewed head merges",
        ] {
            assert!(
                !description.contains(stale),
                "the update description still carries the old merge endpoint ({stale}): {description}",
            );
        }
        for clause in [
            "except a completion on a row whose completion waits on the user",
            "the gate would trade that wait for a look park, so the completion is refused by \
             name",
            "move it off waiting first, then complete it",
        ] {
            assert!(
                description.contains(clause),
                "tasks__update does not state the refusal ({clause}): {description}",
            );
        }
        assert!(
            description.contains(
                "Only the orchestrator mints this gate; a thread asks its orchestrator for it instead"
            ),
            "the update description keeps the gate with the orchestrator: {description}",
        );
        let verify = schema["properties"]["verify"]["description"]
            .as_str()
            .expect("the verify property carries a description")
            .to_owned();
        assert!(
            verify.contains(
                "Can be set here by the orchestrator; a thread asks its orchestrator instead"
            ),
            "the verify property keeps the gate with the orchestrator: {verify}",
        );
        let owner_rule = "the project orchestrator may change the owner of a row waiting on a \
                          user ask - it may take the row over with `owner: \"orchestrator\"` \
                          or reassign it to another owner; an update from any other seat \
                          naming another owner on such a row is refused";
        assert!(
            description.contains(owner_rule),
            "the update description states the user-ask owner rule: {description}",
        );
        let owner = schema["properties"]["owner"]["description"]
            .as_str()
            .expect("the owner property carries a description")
            .to_owned();
        assert!(
            owner.contains(owner_rule),
            "the owner property states the user-ask owner rule: {owner}",
        );
        let due = schema["properties"]["due"]["description"]
            .as_str()
            .expect("the due property carries a description")
            .to_owned();
        assert!(
            due.contains("which must be an unparked wait on the person")
                && due.contains(
                    "a write that leaves the wait parked, or parks it in the same write, takes \
                     no new `due`/`default`"
                )
                && due.contains(
                    "the project orchestrator sends `parked: false` with the new `due`/`default` \
                     in the same write to state a fresh period, then parks again"
                ),
            "the due property says what a deadline rides and the two-write fresh period: {due}",
        );
        let default = schema["properties"]["default"]["description"]
            .as_str()
            .expect("the default property carries a description")
            .to_owned();
        for clause in [
            "runs when `due` passes on a wait on the person, parked or unparked (a parked look \
             never runs one; an unparked look's due default still runs (`escalate`/`reask` \
             send the orchestrator a message and spend or re-arm the deadline; `expire` \
             cancels the row) but the look never becomes a due-initiated direct ask)",
            "tells the orchestrator the wait went unanswered and, for an ask, the direct ask \
             is owed",
            "re-notifies the orchestrator, re-arms the deadline and, for an ask, owes the \
             direct ask the same way",
        ] {
            assert!(
                default.contains(clause),
                "the default property owes {clause:?} where it runs: {default}",
            );
        }
        for clause in [
            "A move back into `waiting` revives the wait the row still holds",
            "its words and question stay",
            "a `due` stated with the move replaces the old deadline",
        ] {
            assert!(
                description.contains(clause),
                "the update description owes {clause:?}: {description}",
            );
        }
        assert!(
            description.contains("A `due` and `default` ride a wait the row keeps"),
            "the update description states the timer's contract: {description}",
        );
        assert!(
            due.contains("a move that takes the row off `waiting` refuses the pair"),
            "the due property states the ending-move case: {due}",
        );
    }

    /// The user-read mint is shipped text (#2377), and the gate belongs to
    /// the row it is minted on (#2423): a row whose deliverable IS the
    /// user's own read or decision states `verify: "user"`, while an
    /// epic's gate governs the epic's own completion and a child never
    /// inherits it. The verify property is where the caller sets it. A
    /// standing row has no deliverable to change state on, so its cadence
    /// pass is what keeps it from reading as abandoned - and the tick has
    /// to be stated at the verb that creates the row.
    #[test]
    fn the_create_description_states_the_user_read_mint_never_inherited() {
        let create =
            Create { facade: MockTasksFacade::new().into_arc(), slot: orchestrator_slot() };
        let description = create.description();
        for clause in [
            "A row whose deliverable IS the user's own read or decision - a report the user \
             asked to read, a verdict the user asked to give - is minted `verify: \"user\"` \
             explicitly: it ends parked on the user, and the board's approve is what completes \
             it",
            "Only the orchestrator mints this gate; a thread asks its orchestrator for it instead",
            "an epic's `verify: \"user\"` governs the epic's own completion, and a child never \
             inherits it",
            "a child that owes no look completes on its own terms",
        ] {
            assert!(
                description.contains(clause),
                "tasks__create does not state the mint ({clause}): {description}",
            );
        }
        for (clause, why) in [
            ("A standing row is ticked inside every pass", "the rule's handle"),
            (
                "a `tasks__update` naming the same status refreshes its alive signal, and the \
                 cadence check counts from that last touch, so ticking postpones the cadence \
                 ask while the seat is live",
                "the tick's mechanism and its effect on the cadence ask",
            ),
            (
                "A row whose work runs continuously should be ticked inside each pass (inside \
                 the 4h stale window)",
                "the continuous row's tick window",
            ),
            (
                "a scheduled row that runs weekly will read stale between passes by design",
                "the weekly row's stale reading is stated, not treated as a fault",
            ),
        ] {
            assert!(
                description.contains(clause),
                "tasks__create drops '{clause}' ({why}): {description}",
            );
        }
        let verify = create.input_schema()["properties"]["verify"]["description"]
            .as_str()
            .expect("the verify property carries a description")
            .to_owned();
        for clause in [
            "The gate is minted on the row; a child never inherits its epic's",
            "anything else owes no look, even under a `user` epic",
            "The gate is the orchestrator's to mint; a thread asks its orchestrator instead",
        ] {
            assert!(
                verify.contains(clause),
                "the verify property owes the mint where the caller sets it ({clause}): {verify}",
            );
        }
    }

    /// The assign-at-spawn path is shipped text (#2416): a orchestrator creating
    /// a row for a thread assigns it at creation and says in the kick not
    /// to claim; claiming is for unassigned rows. Nothing else said so -
    /// a thread met the refusal before it met the rule.
    #[test]
    fn the_create_and_claim_descriptions_state_the_assign_at_spawn_pattern() {
        let facade = MockTasksFacade::new().into_arc();
        let slot = orchestrator_slot();
        let create = Create { facade: facade.clone(), slot: slot.clone() };
        let claim = Claim { facade, slot };
        for clause in [
            "A orchestrator creating a row for a thread assigns it at creation",
            "the kick says not to claim it",
            "refuses the thread's `tasks__claim` while the orchestrator is live",
            "chased as having no live owner once the board marks it stale",
        ] {
            assert!(
                create.description().contains(clause),
                "tasks__create does not state the pattern ({clause}): {}",
                create.description(),
            );
        }
        for clause in [
            "Claiming is for unassigned rows",
            "a row a orchestrator created for you already names you as `owner`",
            "work it without claiming",
        ] {
            assert!(
                claim.description().contains(clause),
                "tasks__claim does not state the pattern ({clause}): {}",
                claim.description(),
            );
        }
    }

    /// **An unreadable board is not an empty list.** The successor reads a
    /// board it cannot see as "nothing in flight" unless the tool refuses.
    #[tokio::test]
    async fn list_reports_an_unavailable_board_as_an_error() {
        let facade = Arc::new(MockTasksFacade::default());
        *facade.list_result.lock() = Some(Err(TasksError::Unavailable));
        let out =
            List { facade, slot: orchestrator_slot() }.call(input(serde_json::json!({}))).await;
        assert!(out.is_error, "an unavailable board must not read as an empty one: {out:?}");
        assert!(
            format!("{out:?}").contains("not an empty board"),
            "the refusal says what it is: {out:?}",
        );
    }

    fn board_row(task: Task) -> crate::board::BoardRow {
        crate::board::BoardRow {
            task,
            worked_secs: 0,
            updated_secs_ago: 0,
            owner_live: true,
            wait_secs: None,
            marks: crate::board::Marks {
                ready: false,
                in_review: false,
                overdue: false,
                stale: false,
                to_close: false,
            },
            rollup: None,
            parent_subject: None,
            blocks: Vec::new(),
            history: Vec::new(),
            history_total: 0,
        }
    }

    /// A row carrying every prose field the compact default is meant to
    /// leave behind, so a compact row that quietly kept one fails.
    fn rich_row() -> crate::board::BoardRow {
        let mut row = board_row(Task {
            active_form: Some("Merging peers and threads".to_owned()),
            detail: Some("the long why a sibling reads in full".to_owned()),
            estimate: Some(Estimate { words: "2h".to_owned(), secs: 7_200 }),
            parent: Some(TaskId::from("epic")),
            owner: Some(SessionSlot::thread("TestOrg", "myproj", "w-1")),
            verify: Some(forge_primitives::tasks::Verify::User),
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::User),
                detail: Some("the words the user answers".to_owned()),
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
            attested: Some(Attestation {
                evidence: "looks good".to_owned(),
                at: SystemTime::UNIX_EPOCH,
            }),
            ..sample_task()
        });
        row.worked_secs = 3_600;
        row.updated_secs_ago = 60;
        row.parent_subject = Some("the epic".to_owned());
        row
    }

    /// A row carrying every field the compact projection promises, so
    /// each one can be asserted by value rather than by the projection's
    /// own output.
    ///
    /// **Its wait's `due_at` is the deadline's own timestamp, and the
    /// compact row keeps it.** A deadline is live state a reader acts on, so
    /// it rides with the wait; the row's own `created_at` and `updated_at`
    /// stay the detail verb's.
    fn populated_row() -> crate::board::BoardRow {
        let mut row = board_row(Task {
            active_form: Some("Merging".to_owned()),
            detail: Some("why".to_owned()),
            estimate: Some(Estimate { words: "2h".to_owned(), secs: 7_200 }),
            parent: Some(TaskId::from("epic")),
            owner: Some(SessionSlot::thread("TestOrg", "myproj", "w-1")),
            verify: Some(forge_primitives::tasks::Verify::User),
            reserved: Some(ReservedBy::User),
            links: vec![TaskLink {
                kind: LinkKind::Pr,
                label: Some("PR #9".to_owned()),
                target: "https://example.invalid/pull/9".to_owned(),
                state: None,
                last_check: None,
                added_at: SystemTime::UNIX_EPOCH,
            }],
            waiting_on: Some(Waiting {
                kind: Some(WaitingKind::Dependency),
                detail: Some("the blocker".to_owned()),
                on: vec![TaskId::from("t-9")],
                verification: false,
                parked: true,
                replan: false,
                question: None,
                since: None,
                raised_at: None,
                due: Some(Deadline {
                    at: SystemTime::UNIX_EPOCH,
                    default: DefaultIfIgnored::Escalate,
                    ran_at: None,
                    period_secs: None,
                }),
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
            }),
            attested: Some(Attestation {
                evidence: "looks good".to_owned(),
                at: SystemTime::UNIX_EPOCH,
            }),
            ..sample_task()
        });
        row.worked_secs = 3_600;
        row.updated_secs_ago = 60;
        row.task.archived_at = Some(SystemTime::UNIX_EPOCH);
        row.marks.in_review = true;
        row.marks.overdue = true;
        row.task.evidence = Some(forge_primitives::tasks::Evidence {
            commit: Some("abc123".to_owned()),
            repo: Some("/tmp/port".to_owned()),
            path: None,
            orchestrator_verified: Some("read the sibling repo; it holds".to_owned()),
            excerpt: None,
            verified_at: Some(SystemTime::UNIX_EPOCH),
            verified_repo: Some("/tmp/port".to_owned()),
            problem: None,
        });
        row.rollup = Some((2, 5));
        row.parent_subject = Some("the epic".to_owned());
        row
    }

    /// The rows array under the dated header line in the FIRST block, and
    /// the closing line as its own second block when the default withheld
    /// finished rows.
    fn listed(out: &HostToolOutput) -> (serde_json::Value, Option<String>) {
        let text = text_of(out);
        let body = text.split_once('\n').expect("a header line then the envelope").1;
        let json = serde_json::from_str(body).expect("the body is the list envelope");
        let tail = out.blocks.get(1).map(block_text).map(str::to_owned);
        (json, tail)
    }

    /// The envelope's `rows`, which is what a card draws.
    fn listed_json(out: &HostToolOutput) -> serde_json::Value {
        listed(out).0["rows"].clone()
    }

    fn row_with(id: &str, status: TaskStatus) -> crate::board::BoardRow {
        let mut row = board_row(Task { id: TaskId::from(id), status, ..sample_task() });
        row.marks.ready = status == TaskStatus::Pending;
        row
    }

    /// The default read is the rows still in play - pending, in_progress
    /// and waiting - and the completed and canceled rows it left out are
    /// counted rather than dropped silently: the count is the only trace
    /// they leave in a first read. A failed row is not one of the three,
    /// so it stays in the read.
    #[tokio::test]
    async fn the_default_withholds_finished_rows_and_names_the_count() {
        let facade = Arc::new(MockTasksFacade::default());
        facade.rows.lock().extend([
            row_with("t-pending", TaskStatus::Pending),
            row_with("t-running", TaskStatus::InProgress),
            row_with("t-waiting", TaskStatus::Waiting),
            row_with("t-failed", TaskStatus::Failed),
            row_with("t-done", TaskStatus::Completed),
            row_with("t-canceled", TaskStatus::Canceled),
        ]);
        let out =
            List { facade, slot: orchestrator_slot() }.call(input(serde_json::json!({}))).await;
        assert!(!out.is_error, "list succeeds: {out:?}");
        assert_eq!(
            out.blocks.len(),
            2,
            "the withheld line is its own block, so the rows stay parseable: {out:?}",
        );
        let (json, tail) = listed(&out);
        let ids: Vec<&str> = json["rows"]
            .as_array()
            .expect("the rows")
            .iter()
            .map(|row| row["id"].as_str().expect("an id"))
            .collect();
        assert_eq!(
            ids,
            ["t-pending", "t-running", "t-waiting", "t-failed"],
            "the default is the rows still in play: {json}",
        );
        let line = tail.expect("the default names what it withheld");
        for clause in [
            "2 finished rows withheld by status: 1 completed, 1 canceled",
            "status: \"completed\"",
            "status: \"canceled\"",
        ] {
            assert!(line.contains(clause), "the withheld line states ({clause}): {line}");
        }
    }

    /// A stated `status` is the caller naming the rows it wants, so it
    /// overrides the terminal exclusion and leaves nothing withheld.
    #[tokio::test]
    async fn a_status_filter_overrides_the_terminal_exclusion() {
        let facade = Arc::new(MockTasksFacade::default());
        facade.rows.lock().extend([
            row_with("t-pending", TaskStatus::Pending),
            row_with("t-done", TaskStatus::Completed),
        ]);
        let out = List { facade, slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "status": "completed" })))
            .await;
        assert!(!out.is_error, "list succeeds: {out:?}");
        assert_eq!(out.blocks.len(), 1, "a stated status withholds nothing: {out:?}");
        let (json, tail) = listed(&out);
        let rows = json["rows"].as_array().expect("the rows");
        assert_eq!(rows[0]["id"], "t-done", "the asked-for status is returned: {json}");
        assert_eq!(rows.len(), 1);
        assert!(tail.is_none(), "nothing was withheld from a stated status: {tail:?}");
    }

    /// The first orientation call has to fit (#3030): by default a row is
    /// the identity and live state a session acts on, and the prose, the
    /// hierarchy pointers and the raw timestamps are what `detail: true`
    /// is for. The compact row is exactly the promised field set, asserted
    /// by value: a fully populated row, so a projection that quietly drops
    /// a promised field fails here rather than in a caller.
    #[tokio::test]
    async fn the_compact_row_carries_exactly_the_promised_fields() {
        let facade = Arc::new(MockTasksFacade::default());
        facade.rows.lock().push(populated_row());
        let out =
            List { facade, slot: orchestrator_slot() }.call(input(serde_json::json!({}))).await;
        assert!(!out.is_error, "list succeeds: {out:?}");
        assert_eq!(out.blocks.len(), 1, "a read that withheld nothing is one block: {out:?}");
        let (json, tail) = listed(&out);
        assert!(tail.is_none(), "nothing was withheld from a pending row: {tail:?}");
        let rows = json["rows"].as_array().expect("the rows");
        let row = &rows[0];
        let mut keys: Vec<&str> =
            row.as_object().expect("a row object").keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "estimate", "evidence", "id", "kind", "marks", "owner", "status", "subject",
                "waiting",
            ],
            "the compact row is exactly the promised set: {row}",
        );
        for (key, value) in [
            ("estimate", serde_json::json!("2h")),
            ("evidence", serde_json::json!("verified")),
            ("id", serde_json::json!("t-1")),
            ("kind", serde_json::json!("finite")),
            ("marks", serde_json::json!(["in_review", "overdue"])),
            ("owner", serde_json::json!("w-1")),
            ("status", serde_json::json!("pending")),
            ("subject", serde_json::json!("Merge peers and threads")),
            (
                "waiting",
                serde_json::json!({
                    "kind": "dependency",
                    "on": ["t-9"],
                    "verification": false,
                    "parked": true,
                    // The one timestamp the compact row keeps: a deadline is
                    // live state a reader acts on (`populated_row`'s doc).
                    "due_at": "1970-01-01T00:00:00Z",
                    "default": "escalate",
                }),
            ),
        ] {
            assert_eq!(row[key], value, "the compact row's {key}: {row}");
        }
        assert!(row.get("detail").is_none(), "the brief is the detail verb's: {row}");
        for omitted in [
            "detail",
            "active_form",
            "attested",
            "parent",
            "parent_subject",
            "updated_ago",
            "worked",
            "artifact",
            "rollup",
            "verify",
            "reserved",
            "links",
            "created_at",
            "updated_at",
        ] {
            assert!(
                row.get(omitted).is_none(),
                "the compact row leaves {omitted} for `detail: true`: {row}",
            );
        }

        // A user-look wait keeps its kind and gate on the compact row too.
        let facade = Arc::new(MockTasksFacade::default());
        facade.rows.lock().push(rich_row());
        let out =
            List { facade, slot: orchestrator_slot() }.call(input(serde_json::json!({}))).await;
        assert!(!out.is_error, "list succeeds: {out:?}");
        let json = listed_json(&out);
        let row = &json[0];
        assert_eq!(row["waiting"]["kind"], "user", "the wait's state stays: {row}");
        assert_eq!(row["waiting"]["verification"], true, "including the look gate: {row}");
        assert!(row["waiting"].get("detail").is_none(), "the wait's words are prose too: {row}");

        // The compact evidence word carries all three states: a failed check
        // (hand-edited store only) and a claim not yet checked each render
        // their own word, not the verified one above.
        let mut failed = row_with("t-evidence-failed", TaskStatus::Pending);
        failed.task.evidence = Some(forge_primitives::tasks::Evidence {
            commit: Some("abc123".to_owned()),
            repo: None,
            path: None,
            orchestrator_verified: None,
            excerpt: None,
            verified_at: None,
            verified_repo: None,
            problem: Some("the check refused the claim".to_owned()),
        });
        let mut unchecked = row_with("t-evidence-unchecked", TaskStatus::Pending);
        unchecked.task.evidence = Some(forge_primitives::tasks::Evidence {
            commit: Some("abc123".to_owned()),
            repo: None,
            path: None,
            orchestrator_verified: None,
            excerpt: None,
            verified_at: None,
            verified_repo: None,
            problem: None,
        });
        let facade = Arc::new(MockTasksFacade::default());
        facade.rows.lock().extend([failed, unchecked]);
        let out =
            List { facade, slot: orchestrator_slot() }.call(input(serde_json::json!({}))).await;
        assert!(!out.is_error, "list succeeds: {out:?}");
        let json = listed_json(&out);
        let rows = json.as_array().expect("the rows");
        for (id, word) in [("t-evidence-failed", "failed"), ("t-evidence-unchecked", "unchecked")] {
            let row = rows
                .iter()
                .find(|row| row["id"] == id)
                .unwrap_or_else(|| panic!("the row {id} is in the list: {json}"));
            assert_eq!(
                row["evidence"], word,
                "the compact row carries the {word} evidence state: {row}",
            );
        }
    }

    /// `detail: true` is the whole record, and its promised values are
    /// asserted literally rather than against the projection itself: an
    /// equality against `board_row_to_json` would pass while that
    /// function dropped a field the description promises.
    #[tokio::test]
    async fn detail_returns_each_rows_whole_record() {
        let facade = Arc::new(MockTasksFacade::default());
        facade.rows.lock().push(rich_row());
        let out = List { facade, slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "detail": true })))
            .await;
        assert!(!out.is_error, "list succeeds: {out:?}");
        let json = listed_json(&out);
        let row = &json[0];
        for (key, value) in [
            ("parent", serde_json::json!("epic")),
            ("parent_subject", serde_json::json!("the epic")),
            ("detail", serde_json::json!("the long why a sibling reads in full")),
            ("active_form", serde_json::json!("Merging peers and threads")),
            (
                "attested",
                serde_json::json!({"evidence": "looks good", "at": "1970-01-01T00:00:00Z"}),
            ),
            ("updated_ago", serde_json::json!("1m")),
            ("created_at", serde_json::json!("1970-01-01T00:00:00Z")),
            ("updated_at", serde_json::json!("1970-01-01T00:00:00Z")),
        ] {
            assert_eq!(row[key], value, "the whole record carries {key}: {row}");
        }
        assert_eq!(
            row["waiting"]["detail"], "the words the user answers",
            "the wait's own words come back: {row}",
        );
    }

    /// Every list answer is an envelope: what it carries, how much there
    /// is, whether it was cut, and the doors that narrow it. A long board
    /// cannot come back whole by accident.
    #[tokio::test]
    async fn the_list_envelope_says_what_it_holds() {
        let facade = Arc::new(MockTasksFacade::default());
        facade
            .rows
            .lock()
            .extend((0..25).map(|n| row_with(&format!("t-{n}"), TaskStatus::Pending)));
        let out = List { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({})))
            .await;
        let (json, _) = listed(&out);
        assert_eq!(json["returned"], 20, "the default limit: {json}");
        assert_eq!(json["total"], 25, "the filters matched 25: {json}");
        assert_eq!(json["truncated"], true);
        assert!(
            json["narrow"].as_str().is_some_and(|said| said.contains("tasks__get")),
            "the envelope says where the whole row lives: {json}",
        );

        let out = List { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "limit": 5 })))
            .await;
        let (json, _) = listed(&out);
        assert_eq!(json["returned"], 5, "a stated limit is honoured: {json}");
        assert_eq!(json["total"], 25);

        let out = List { facade, slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "limit": 500 })))
            .await;
        let (json, _) = listed(&out);
        assert_eq!(json["returned"], 25, "the clamp is above the board, so all 25 ride");
        assert_eq!(json["truncated"], false);
    }

    /// The detail verb reads one row whole: the brief, the facts, the
    /// evidence and the history, which the compact list leaves behind.
    #[tokio::test]
    async fn the_detail_verb_returns_one_row_whole() {
        let facade = Arc::new(MockTasksFacade::default());
        facade.rows.lock().push(populated_row());
        let out = Get { facade, slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "id": "t-1" })))
            .await;
        assert!(!out.is_error, "get succeeds: {out:?}");
        let json: serde_json::Value = serde_json::from_str(text_of(&out)).expect("the row is json");
        assert_eq!(json["id"], "t-1");
        assert_eq!(json["detail"], "why", "the brief is the detail verb's");
        assert_eq!(json["evidence"]["verified_at"], "1970-01-01T00:00:00Z");
        assert_eq!(json["evidence"]["repo"], "/tmp/port", "the claim's scope is on the row");
        assert_eq!(
            json["evidence"]["verified_repo"], "/tmp/port",
            "and the repository the check ran against",
        );
        assert_eq!(
            json["evidence"]["orchestrator_verified"], "read the sibling repo; it holds",
            "the detail carries the orchestrator's verification under its own key",
        );
        assert_eq!(json["history"], serde_json::json!([]));
        assert_eq!(json["history_total"], 0);
        assert_eq!(json["marks"], serde_json::json!(["in_review", "overdue"]));
        // `tasks__get` promises the links and the archive state: the
        // evidence's door and the row's shelf are read from the same answer.
        assert_eq!(json["links"][0]["target"], "https://example.invalid/pull/9");
        assert_eq!(json["links"][0]["kind"], "pr");
        assert_eq!(json["archived_at"], "1970-01-01T00:00:00Z");
    }

    /// A block stored before the write seams dropped blank words reads as
    /// no quote at all - the read boundary normalizes rather than
    /// forwarding a legacy blank.
    #[tokio::test]
    async fn the_detail_read_normalizes_a_stored_blank_quote() {
        let facade = Arc::new(MockTasksFacade::default());
        let mut row = populated_row();
        if let Some(evidence) = row.task.evidence.as_mut() {
            evidence.orchestrator_verified = Some("  \t ".to_owned());
        }
        facade.rows.lock().push(row);
        let out = Get { facade, slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "id": "t-1" })))
            .await;
        assert!(!out.is_error, "get succeeds: {out:?}");
        let json: serde_json::Value = serde_json::from_str(text_of(&out)).expect("the row is json");
        assert_eq!(
            json["evidence"]["orchestrator_verified"],
            serde_json::Value::Null,
            "a blank stored quote reads as no quote",
        );
    }

    /// `tasks__get` and `detail: true` always carry `blocks` as an array; a
    /// compact list row carries it only when the row blocks something.
    #[tokio::test]
    async fn a_get_echoes_blocks_and_a_compact_list_omits_an_empty_one() {
        let facade = Arc::new(MockTasksFacade::default());
        let mut blocking = board_row(sample_task());
        blocking.blocks = vec![TaskId::from("t-2"), TaskId::from("t-3")];
        let idle = board_row(Task { id: TaskId::from("t-2"), ..sample_task() });
        facade.rows.lock().extend([blocking, idle]);

        let out = Get { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "id": "t-1" })))
            .await;
        assert!(!out.is_error, "get succeeds: {out:?}");
        let json: serde_json::Value = serde_json::from_str(text_of(&out)).expect("the row is json");
        assert_eq!(
            json["blocks"],
            serde_json::json!(["t-2", "t-3"]),
            "tasks__get echoes the ids of the rows waiting on it",
        );

        let out = List { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({})))
            .await;
        let json = listed_json(&out);
        assert_eq!(
            json[0]["blocks"],
            serde_json::json!(["t-2", "t-3"]),
            "a compact row that blocks rows carries the ids",
        );
        assert!(
            json[1].get("blocks").is_none(),
            "a compact row that blocks nobody omits the key: {}",
            json[1],
        );

        let out = List { facade, slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "detail": true })))
            .await;
        let json = listed_json(&out);
        assert_eq!(
            json[1]["blocks"],
            serde_json::json!([]),
            "detail: true carries blocks always, empty included",
        );
    }

    /// A wait carrying everything the write side can set, so a read that
    /// drops one fails on that field rather than on a fixture.
    fn dependency_wait() -> Waiting {
        Waiting {
            kind: Some(WaitingKind::Dependency),
            detail: None,
            question: None,
            on: vec![TaskId::from("t-9")],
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

    /// The wait a deadline's default actually runs on: an ask on the person.
    /// A dependency wait has no answer to withhold, so the drive never
    /// escalates it.
    fn user_wait() -> Waiting {
        Waiting {
            kind: Some(WaitingKind::User),
            detail: None,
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
        }
    }

    fn row_waiting_on(wait: Waiting) -> crate::board::BoardRow {
        board_row(Task { status: TaskStatus::Waiting, waiting_on: Some(wait), ..sample_task() })
    }

    /// **A wait's deadline travels flat with the wait.** The write side
    /// takes a duration plus a named default; the read hands back the
    /// resolved instant as `due_at`, the same RFC 3339 shape `created_at`
    /// carries, with the default beside it - and `ran_at` once a default's
    /// run is recorded, because `escalate` leaves the wait live past its due
    /// and without it a consumer cannot tell "will escalate" from "already
    /// escalated".
    #[tokio::test]
    async fn a_wait_carries_its_due_at_and_named_default() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let facade = Arc::new(MockTasksFacade::default());
        facade.rows.lock().push(row_waiting_on(Waiting {
            due: Some(Deadline {
                at,
                default: DefaultIfIgnored::Escalate,
                ran_at: None,
                period_secs: None,
            }),
            ..dependency_wait()
        }));

        // Both reads carry it: the whole-row verb and the compact board row.
        let out = Get { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "id": "t-1" })))
            .await;
        assert!(!out.is_error, "get succeeds: {out:?}");
        let whole: serde_json::Value =
            serde_json::from_str(text_of(&out)).expect("the row is json");
        assert_eq!(
            whole["waiting"]["due_at"], "2023-11-14T22:13:20Z",
            "the deadline's instant is on the wait: {whole}",
        );
        assert_eq!(
            whole["waiting"]["default"], "escalate",
            "and the named default recorded for it: {whole}",
        );
        assert!(
            whole["waiting"].get("ran_at").is_none(),
            "a default that has not run reads as no `ran_at`: {whole}",
        );

        let out =
            List { facade, slot: orchestrator_slot() }.call(input(serde_json::json!({}))).await;
        let listed = listed_json(&out);
        assert_eq!(
            listed[0]["waiting"]["due_at"], "2023-11-14T22:13:20Z",
            "the compact board row carries it too: {listed}",
        );
        assert_eq!(listed[0]["waiting"]["default"], "escalate", "with its default: {listed}");
    }

    /// **A spent wait reads spent in its production shape.** `expire_ask`
    /// ends the row canceled and stamps `expired_at` on the wait it keeps,
    /// and it runs no default (`ran_at` stays empty), so the read must
    /// carry the spend or the expired ask serializes like a live one.
    /// Driven through the real expiry and the get verb, not a hand-built
    /// wait.
    #[tokio::test]
    async fn a_spent_wait_carries_its_expired_at() {
        let (ws, _rx) = crate::Workspace::testing_stub();
        ws.seed_test_project("myproj", "/tmp/w-spent-read");
        let facade = ProdTasksFacade::from_arc(&ws);
        let orchestrator = orchestrator_slot();
        let row = facade
            .create_task(
                &orchestrator,
                task_draft("the spent ask", Some("orchestrator"), None, None),
            )
            .expect("the row is created");
        facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(clarification_ask("Which vault?", None, None)),
                row.version,
            )
            .expect("the ask lands");
        let expired_at = SystemTime::now();
        ws.expire_ask("myproj", &row.id, expired_at, "the ask expired").expect("the ask expires");
        let out = Get { facade, slot: orchestrator }
            .call(input(serde_json::json!({ "id": row.id.as_str() })))
            .await;
        assert!(!out.is_error, "get succeeds: {out:?}");
        let whole: serde_json::Value =
            serde_json::from_str(text_of(&out)).expect("the row is json");
        assert_eq!(whole["status"], "canceled", "the expiry ended the row: {whole}");
        assert_eq!(
            whole["waiting"]["expired_at"],
            fmt_rfc3339(expired_at),
            "the spend is on the wait the expiry kept: {whole}",
        );
        assert!(
            whole["waiting"].get("ran_at").is_none(),
            "expire_ask runs no default, so no run is recorded: {whole}",
        );
    }

    /// **A create's look park echoes the wait it minted.** A row created
    /// completed with verify:user parks on the user's look, and the create
    /// verb's record must show that wait: the mock's create returns none,
    /// so the echo is driven through the production facade.
    #[tokio::test]
    async fn a_create_echo_carries_the_look_park() {
        let (ws, _rx) = crate::Workspace::testing_stub();
        ws.seed_test_project("myproj", "/tmp/w-create-look");
        let facade = ProdTasksFacade::from_arc(&ws);
        let out = Create { facade, slot: orchestrator_slot() }
            .call(input(serde_json::json!({
                "subject": "the looked-at row",
                "status": "completed",
                "verify": "user",
                "evidence": { "orchestrator_verified": "the orchestrator completed it for the look" },
            })))
            .await;
        assert!(!out.is_error, "create succeeds: {out:?}");
        let json: serde_json::Value =
            serde_json::from_str(text_of(&out)).expect("the record is json");
        assert_eq!(json["status"], "waiting", "the gate parks it: {json}");
        assert_eq!(json["waiting"]["kind"], "user", "as a wait on the person: {json}");
        assert_eq!(json["waiting"]["verification"], true, "on the user's look: {json}");
    }

    /// **Both board reads build the wait one way.** The compact list row
    /// and the whole record share `waiting_json`; only the words differ,
    /// because the List description reserves the detail prose for
    /// `detail: true` and tasks__get. A field the whole read gains - the
    /// spend stamp included - is a field the list row gains too.
    #[test]
    fn the_compact_and_whole_waits_are_one_shape() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let row = row_waiting_on(Waiting {
            detail: Some("the words".to_owned()),
            question: Some("Which way?".to_owned()),
            due: Some(Deadline {
                at,
                default: DefaultIfIgnored::Expire,
                ran_at: Some(at),
                period_secs: None,
            }),
            expired_at: Some(at),
            // A 2023 instant: lapsed at the read's own clock, so the
            // compact row's `active` is the liveness answer there too.
            snoozed: Some(Snooze {
                until: SnoozeUntil::At(at),
                since: SystemTime::UNIX_EPOCH + Duration::from_secs(1_699_999_000),
            }),
            ..user_wait()
        });
        let whole = board_row_to_json(&row);
        let compact = board_row_compact(&row);
        assert_eq!(
            whole["waiting"]["detail"], "the words",
            "the whole record carries the wait's words: {whole}",
        );
        assert!(
            compact["waiting"].get("detail").is_none(),
            "the list row leaves the words for detail:true: {compact}",
        );
        for field in [
            "kind",
            "on",
            "verification",
            "parked",
            "question",
            "due_at",
            "default",
            "ran_at",
            "expired_at",
        ] {
            assert_eq!(
                compact["waiting"][field], whole["waiting"][field],
                "the compact wait carries {field} exactly as the whole record does: {compact}",
            );
        }
        assert_eq!(
            compact["waiting"]["snoozed"]["active"], false,
            "the compact row's lapsed snooze reads quiet: {compact}",
        );
    }

    /// **The person's snooze is on the echo, as live state.** A deferred ask
    /// reads quiet: the wait carries the snooze's `until` - an RFC3339
    /// instant or `"activity"` - the `since` it was set at, and `active`,
    /// whether the deferral still holds at the read's clock, so a reader can
    /// tell a quiet ask from an active one. An unsnoozed wait carries no
    /// `snoozed` key at all.
    #[test]
    fn waiting_json_echoes_the_persons_snooze() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let updated_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_699_999_500);
        let active = waiting_json(
            &Waiting {
                snoozed: Some(Snooze {
                    until: SnoozeUntil::At(now + Duration::from_secs(3_600)),
                    since: now - Duration::from_secs(1_000),
                }),
                ..user_wait()
            },
            false,
            updated_at,
            now,
        );
        assert_eq!(
            active["snoozed"]["until"]["at"], "2023-11-14T23:13:20Z",
            "the snooze's until rides the echo as an RFC3339 instant: {active}",
        );
        assert_eq!(
            active["snoozed"]["since"], "2023-11-14T21:56:40Z",
            "and the stamp it was set at: {active}",
        );
        assert_eq!(
            active["snoozed"]["active"], true,
            "the deferral still holds at the read's clock: {active}",
        );

        let lapsed = waiting_json(
            &Waiting {
                snoozed: Some(Snooze {
                    until: SnoozeUntil::At(now - Duration::from_secs(60)),
                    since: now - Duration::from_secs(1_000),
                }),
                ..user_wait()
            },
            false,
            updated_at,
            now,
        );
        assert_eq!(
            lapsed["snoozed"]["until"]["at"], "2023-11-14T22:12:20Z",
            "a lapsed snooze still carries its instant: {lapsed}",
        );
        assert_eq!(
            lapsed["snoozed"]["active"], false,
            "but the deferral no longer holds: {lapsed}",
        );

        let activity = waiting_json(
            &Waiting {
                snoozed: Some(Snooze { until: SnoozeUntil::Activity, since: updated_at }),
                ..user_wait()
            },
            false,
            updated_at,
            now,
        );
        assert_eq!(
            activity["snoozed"]["until"], "activity",
            "an activity snooze names what ends it: {activity}",
        );
        assert_eq!(
            activity["snoozed"]["active"], true,
            "the row has not moved since it was set: {activity}",
        );

        let awake = waiting_json(&Waiting { snoozed: None, ..user_wait() }, false, updated_at, now);
        assert!(
            awake.get("snoozed").is_none(),
            "an unsnoozed wait carries no snoozed key: {awake}",
        );
    }

    /// **A re-raise reads back on the echo.** The wait carries `raised_at` as
    /// an RFC3339 instant when set, and no key at all when never raised.
    #[test]
    fn the_wait_echo_carries_the_raised_stamp_when_set() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let updated_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_699_999_500);
        let stamped =
            waiting_json(&Waiting { raised_at: Some(now), ..user_wait() }, false, updated_at, now);
        assert_eq!(
            stamped["raised_at"], "2023-11-14T22:13:20Z",
            "the raise stamp rides the echo as an RFC3339 instant: {stamped}",
        );
        let unstamped =
            waiting_json(&Waiting { raised_at: None, ..user_wait() }, false, updated_at, now);
        assert!(
            unstamped.get("raised_at").is_none(),
            "a wait never raised carries no raised_at key: {unstamped}",
        );

        // The row echo carries it under `waiting`, and omits it when unraised.
        let echoed = task_to_json(&Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting { raised_at: Some(now), ..user_wait() }),
            ..sample_task()
        });
        assert_eq!(
            echoed["waiting"]["raised_at"], "2023-11-14T22:13:20Z",
            "the row echo carries the raise stamp under waiting: {echoed}",
        );
        let once = task_to_json(&Task {
            status: TaskStatus::Waiting,
            waiting_on: Some(Waiting { raised_at: None, ..user_wait() }),
            ..sample_task()
        });
        assert!(
            once["waiting"].get("raised_at").is_none(),
            "a never-raised wait omits raised_at on the row echo: {once}",
        );
    }

    /// **`task_to_json` hands the snooze check the row's stamp and the
    /// read's clock, in that order.** The echo's `active` is the comparison
    /// between them: swapped, a lapsed deferral on an old row reads as live.
    /// The pair is chosen at two sites - here, and `board_row_compact`,
    /// which reads at `SystemTime::now()` - and
    /// `the_compact_and_whole_waits_are_one_shape` pins the compact side.
    #[test]
    fn task_to_json_reports_the_live_snooze() {
        let task = Task {
            status: TaskStatus::Waiting,
            updated_at: SystemTime::UNIX_EPOCH,
            waiting_on: Some(Waiting {
                snoozed: Some(Snooze {
                    // A 2023 instant, so it has passed at the read's own
                    // clock; the row's stamp sits before it, so the swapped
                    // pair would read it as still holding.
                    until: SnoozeUntil::At(
                        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
                    ),
                    since: SystemTime::UNIX_EPOCH,
                }),
                ..user_wait()
            }),
            ..sample_task()
        };
        let json = task_to_json(&task);
        assert_eq!(
            json["waiting"]["snoozed"]["active"], false,
            "a deferral whose until has passed is not live: {json}",
        );
    }

    /// **A deadline that has run says so.** `escalate` keeps the wait live
    /// past its due; the read carries `ran_at` so a consumer can tell the
    /// default already fired from one still ahead. Both reads carry all
    /// three deadline fields, so a restructure cannot swap one for another.
    #[tokio::test]
    async fn a_wait_whose_default_ran_carries_ran_at() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let ran = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_007_200);
        let facade = Arc::new(MockTasksFacade::default());
        facade.rows.lock().push(row_waiting_on(Waiting {
            due: Some(Deadline {
                at,
                default: DefaultIfIgnored::Escalate,
                ran_at: Some(ran),
                period_secs: None,
            }),
            ..user_wait()
        }));

        let out = Get { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "id": "t-1" })))
            .await;
        assert!(!out.is_error, "get succeeds: {out:?}");
        let whole: serde_json::Value =
            serde_json::from_str(text_of(&out)).expect("the row is json");
        assert_eq!(
            whole["waiting"]["due_at"], "2023-11-14T22:13:20Z",
            "the deadline is on the whole row: {whole}",
        );
        assert_eq!(whole["waiting"]["default"], "escalate", "and the default beside it: {whole}");
        assert_eq!(
            whole["waiting"]["ran_at"], "2023-11-15T00:13:20Z",
            "the default's own run is on the wait: {whole}",
        );

        let out =
            List { facade, slot: orchestrator_slot() }.call(input(serde_json::json!({}))).await;
        let listed = listed_json(&out);
        assert_eq!(
            listed[0]["waiting"]["due_at"], "2023-11-14T22:13:20Z",
            "the compact row carries the deadline: {listed}",
        );
        assert_eq!(
            listed[0]["waiting"]["default"], "escalate",
            "and the default beside it: {listed}",
        );
        assert_eq!(
            listed[0]["waiting"]["ran_at"], "2023-11-15T00:13:20Z",
            "and the recorded run: {listed}",
        );
    }

    /// **What the write side takes, the read side gives back.** A deadline
    /// written through the real facade - a duration and a named default -
    /// reads back as `due_at` at about now plus that duration, with the
    /// default beside it. The two shapes cannot drift without this failing.
    #[tokio::test]
    async fn a_wait_written_through_the_facade_reads_its_due_at_and_default() {
        let (ws, _rx) = crate::Workspace::testing_stub();
        ws.seed_test_project("myproj", "/tmp/w-9038e3a9");
        let facade = ProdTasksFacade::from_arc(&ws);
        let orchestrator = orchestrator_slot();
        let row = facade
            .create_task(
                &orchestrator,
                task_draft("a row with a deadline", Some("orchestrator"), None, None),
            )
            .expect("the row is created");
        let before = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("the clock is past the epoch")
            .as_secs()
            .cast_signed();
        facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                None,
                None,
                &[],
                Some(clarification_ask(
                    "which vault?",
                    Some("2h"),
                    Some(DefaultIfIgnored::Escalate),
                )),
                row.version,
            )
            .expect("the wait lands");
        let after = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("the clock is past the epoch")
            .as_secs()
            .cast_signed();

        let out = Get { facade, slot: orchestrator }
            .call(input(serde_json::json!({ "id": row.id.as_str() })))
            .await;
        assert!(!out.is_error, "get succeeds: {out:?}");
        let whole: serde_json::Value =
            serde_json::from_str(text_of(&out)).expect("the row is json");
        assert_eq!(whole["waiting"]["default"], "escalate", "the default reads back: {whole}");
        assert!(whole["waiting"].get("ran_at").is_none(), "it has not run: {whole}");
        let due_at = whole["waiting"]["due_at"].as_str().expect("due_at is a time");
        let due =
            time::OffsetDateTime::parse(due_at, &time::format_description::well_known::Rfc3339)
                .expect("due_at is RFC 3339");
        let at = due.unix_timestamp();
        assert!(
            (before + 7_200..=after + 7_200).contains(&at),
            "due_at is now plus the stated two hours ({due_at}, between {} and {})",
            before + 7_200,
            after + 7_200,
        );
    }

    /// **A timed wait restated through the door is the same wait.** Every
    /// restate mints a fresh instant from the same words, so the identity is
    /// the period and default: the second `tasks__wait` keeps the row's
    /// start, the orchestrator's park and the deadline the first one set, while a
    /// different default is a new ask. The chase's own park keeps its marker
    /// and start across a restate the same way.
    #[tokio::test]
    async fn a_timed_wait_restated_through_the_door_keeps_its_start_markers_and_deadline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (ws, _rx) = crate::Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("myproj", "/tmp/w-restate-2d7b");
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("open db");
        ws.install_db_for_test(db);
        let facade = ProdTasksFacade::from_arc(&ws);
        let orchestrator = orchestrator_slot();
        let draft = |subject: &str, status: Option<TaskStatus>, estimate: Option<&str>| {
            task_draft(subject, Some("orchestrator"), status, estimate)
        };
        let row = facade
            .create_task(&orchestrator, draft("a timed ask", None, None))
            .expect("the row is created");
        let ask =
            || clarification_ask("sign this off", Some("30m"), Some(DefaultIfIgnored::Escalate));
        let first = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                Some("sign this off".to_owned()),
                None,
                &[],
                Some(ask()),
                row.version,
            )
            .expect("the wait lands");
        let started = first.waiting_on.as_ref().and_then(|wait| wait.since).expect("stamped");
        let held = first.waiting_on.as_ref().and_then(|wait| wait.due).expect("the deadline lands");
        assert_eq!(held.period_secs, Some(1_800), "the door records the stated period");

        // The orchestrator parks the wait through tasks__update; the owner then
        // restates the same words through tasks__wait.
        let parked = facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch {
                    parked: Some(true),
                    version: Some(first.version),
                    ..TaskPatch::default()
                },
            )
            .expect("the orchestrator parks the wait");
        let restated = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                Some("sign this off".to_owned()),
                None,
                &[],
                Some(ask()),
                parked.version,
            )
            .expect("the restate lands");
        let wait = restated.waiting_on.as_ref().expect("a wait holds");
        assert_eq!(wait.since, Some(started), "the start is kept");
        assert!(wait.parked, "the orchestrator's park is kept");
        assert_eq!(wait.due, Some(held), "and the deadline it held, not a fresh instant");

        // A different default is a different deadline: a new wait.
        let changed = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                Some("sign this off".to_owned()),
                None,
                &[],
                Some(AskDraft { default: Some(DefaultIfIgnored::Expire), ..ask() }),
                restated.version,
            )
            .expect("the re-timed wait lands");
        let wait = changed.waiting_on.as_ref().expect("a wait holds");
        assert!(!wait.parked, "the park belongs to the deadline it was given");
        assert_eq!(
            wait.due.as_ref().map(|due| due.default),
            Some(DefaultIfIgnored::Expire),
            "and the stated default is the wait's",
        );
        let changed_started = wait.since.expect("stamped");

        // The update door's stated deadline is the same producer: a
        // deadline set through tasks__update, restated in the same words
        // through tasks__wait, is the same deadline and the same wait.
        let timed = facade
            .update_task(
                &orchestrator,
                &row.id,
                TaskPatch {
                    due: Some("45m".to_owned()),
                    default: Some(DefaultIfIgnored::Reask),
                    version: Some(changed.version),
                    ..TaskPatch::default()
                },
            )
            .expect("the orchestrator sets a deadline");
        let update_due = timed.waiting_on.as_ref().and_then(|wait| wait.due).expect("it lands");
        assert_eq!(update_due.period_secs, Some(2_700), "the update door records the period");
        let restated = facade
            .wait_task(
                &orchestrator,
                &row.id,
                WaitingKind::User,
                Some("sign this off".to_owned()),
                None,
                &[],
                Some(clarification_ask(
                    "sign this off",
                    Some("45m"),
                    Some(DefaultIfIgnored::Reask),
                )),
                timed.version,
            )
            .expect("the same-words restate lands");
        let wait = restated.waiting_on.as_ref().expect("a wait holds");
        assert_eq!(wait.due, Some(update_due), "the update door's deadline is kept");
        assert_eq!(wait.since, Some(changed_started), "and the wait keeps its start");

        // The implicit default is a producer too: an ask raised with no
        // stated deadline is minted 24h/Escalate, and a restate that states
        // those same words is the same wait, not a new one.
        let untimed = facade
            .create_task(&orchestrator, draft("an untimed ask", None, None))
            .expect("the row is created");
        let minted = facade
            .wait_task(
                &orchestrator,
                &untimed.id,
                WaitingKind::User,
                Some("sign this off".to_owned()),
                None,
                &[],
                Some(AskDraft { due: None, default: None, ..ask() }),
                untimed.version,
            )
            .expect("the wait lands");
        let minted_wait = minted.waiting_on.as_ref().expect("a wait holds");
        let minted_due = minted_wait.due.expect("the default is minted");
        assert_eq!(minted_due.period_secs, Some(86_400), "the implicit default carries its period");
        let minted_started = minted_wait.since.expect("stamped");
        let restated = facade
            .wait_task(
                &orchestrator,
                &untimed.id,
                WaitingKind::User,
                Some("sign this off".to_owned()),
                None,
                &[],
                Some(clarification_ask(
                    "sign this off",
                    Some("1d"),
                    Some(DefaultIfIgnored::Escalate),
                )),
                minted.version,
            )
            .expect("the stated same deadline is the same wait");
        let wait = restated.waiting_on.as_ref().expect("a wait holds");
        assert_eq!(
            wait.since,
            Some(minted_started),
            "the minted default and the stated day are one deadline",
        );
        assert_eq!(wait.due, Some(minted_due), "which the wait keeps");

        // The chase's own park restates through the door the same way: an
        // overrun row is parked by the sweep, and the owner's restate keeps
        // the chase's marker and the park's start.
        let overrun = facade
            .create_task(
                &orchestrator,
                draft("an overrun", Some(TaskStatus::InProgress), Some("1m")),
            )
            .expect("the overrun row is created");
        let sweep_at = std::time::SystemTime::now() + Duration::from_secs(90);
        ws.set_test_wall_clock(Some(sweep_at));
        ws.chase_sweep(&NoDelivery, sweep_at);
        let parked_row = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == overrun.id)
            .expect("the overrun row is there");
        let chase_wait = parked_row.waiting_on.clone().expect("the chase parked it");
        assert!(chase_wait.replan, "the chase's own park");
        let chase_started = chase_wait.since.expect("the park is stamped");
        let restated = facade
            .wait_task(
                &orchestrator,
                &overrun.id,
                WaitingKind::Resource,
                chase_wait.detail.clone(),
                None,
                &[],
                None,
                parked_row.version,
            )
            .expect("the owner restates the chase's wait");
        let wait = restated.waiting_on.as_ref().expect("a wait holds");
        assert!(wait.replan, "the chase's marker survives the door's restate");
        assert_eq!(wait.since, Some(chase_started), "and the park keeps its start");

        // A record stored before the period existed still decodes and
        // lists: the field is additive, and its absence reads as no period.
        let mut legacy = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is there");
        legacy.id = forge_primitives::tasks::TaskId::from("t-legacy");
        let mut json = serde_json::to_value(&legacy).expect("the row serializes");
        if let Some(due) = json
            .get_mut("waiting_on")
            .and_then(|wait| wait.get_mut("due"))
            .and_then(serde_json::Value::as_object_mut)
        {
            due.remove("period_secs");
        }
        let decoded: forge_primitives::tasks::Task =
            serde_json::from_value(json).expect("a due without a period decodes");
        assert_eq!(
            decoded.waiting_on.as_ref().and_then(|wait| wait.due).and_then(|due| due.period_secs),
            None,
            "the absent field reads as no period",
        );
        ws.push_task(decoded);
        let stored = {
            let guard = ws.db.lock();
            crate::store::tasks::list(guard.as_ref().expect("db")).expect("the store lists")
        };
        let listed = stored
            .iter()
            .find(|task| task.id == forge_primitives::tasks::TaskId::from("t-legacy"))
            .expect("the legacy row lists");
        assert!(
            listed.waiting_on.as_ref().and_then(|wait| wait.due).is_some(),
            "with its deadline intact",
        );
    }

    /// **The marker contract is in the text a caller reads**, not only in
    /// the record: the tasks__wait description and the tasks__update
    /// `parked` field both state that an identical restate keeps the
    /// markers and a changed wait clears them.
    #[test]
    fn the_restate_contract_is_in_the_tool_text() {
        let wait = Wait { facade: MockTasksFacade::new().into_arc(), slot: orchestrator_slot() };
        let text = wait.description();
        assert!(
            text.contains("Re-stating the same wait"),
            "the wait description states the rule: {text}",
        );
        assert!(text.contains("carry none of them"), "with the changed-wait half: {text}");
        assert!(
            text.contains("only on a row that has not ended"),
            "the wait description scopes the rule to an open row: {text}",
        );
        assert!(
            text.contains("a restate on a row that has ended starts a fresh ask"),
            "and says what a terminal restate is: {text}",
        );
        let schema =
            Update { facade: MockTasksFacade::new().into_arc(), slot: orchestrator_slot() }
                .input_schema();
        let parked = schema
            .pointer("/properties/parked/description")
            .and_then(serde_json::Value::as_str)
            .expect("the parked field is described");
        assert!(
            parked.contains("Re-stating the same wait on a row that has not ended keeps it"),
            "the parked field says it from the orchestrator's side: {parked}",
        );
        assert!(parked.contains("clears it"), "with the changed-wait half: {parked}");
        assert!(
            parked.contains("a restate on a row that has ended starts a fresh ask"),
            "and names the terminal case: {parked}",
        );
        for clause in [
            "the drive leaves a parked user ask alone until its `due` passes and runs its \
             default past it, while a parked look stays exempt past its due and never runs a \
             default; an unparked look's due default still runs (`escalate`/`reask` send the \
             orchestrator a message and spend or re-arm the deadline; `expire` cancels the \
             row) but the look never becomes a due-initiated direct ask and keeps its own \
             approve/send-back path; a snoozed look is not named in the drive's nudge and no \
             thread is nudged for it while its snooze holds",
            "a fresh period is stated with `parked: false` and the new `due`/`default` in the \
             same write, then the wait is parked again",
        ] {
            assert!(parked.contains(clause), "the parked field owes {clause:?}: {parked}");
        }
    }

    /// **A orchestrator's ask with all its fields reaches the store at HEAD.** The
    /// 2026-11-29 report read as fields never reaching the server. Driven
    /// through the tool and the production facade, the decision, its
    /// question and its options land as the row's request, and the
    /// clarification case proves the stated kind. That establishes the
    /// server takes the fields; it does not establish why that seat lost
    /// them.
    #[tokio::test]
    async fn an_orchestrators_ask_with_its_question_lands_through_the_tool_and_the_facade() {
        let (ws, _rx) = crate::Workspace::testing_stub();
        ws.seed_test_project("myproj", "/tmp/w-ask-seam");
        let facade = ProdTasksFacade::from_arc(&ws);
        let orchestrator = orchestrator_slot();
        let row = facade
            .create_task(
                &orchestrator,
                task_draft("the release decision", Some("orchestrator"), None, None),
            )
            .expect("the row is created");
        let out = Wait { facade: facade.clone(), slot: orchestrator.clone() }
            .call(input(serde_json::json!({
                "id": row.id.as_str(),
                "kind": "user",
                "ask": "decision",
                "question": "Release now?",
                "options": ["release", "hold"],
                "version": row.version,
            })))
            .await;
        assert!(!out.is_error, "the orchestrator's ask lands: {out:?}");
        let stored = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        let request = stored.request.expect("the ask rides the row");
        assert_eq!(request.kind, AskKind::Decision, "the stated ask kind lands");
        assert_eq!(request.question, "Release now?", "the question lands");
        assert_eq!(
            request.options,
            ["release".to_owned(), "hold".to_owned()],
            "and the enumerated options",
        );
        assert_eq!(
            stored.waiting_on.and_then(|wait| wait.kind),
            Some(WaitingKind::User),
            "the row waits on the person",
        );

        // **The ask's KIND is proven, not assumed.** `decision` is
        // `AskKind::default`, so a dropped or renamed `ask` field would
        // still read as a decision: a clarification with no options is
        // the case that can only pass when the stated kind lands.
        let second = facade
            .create_task(
                &orchestrator,
                task_draft("the vault question", Some("orchestrator"), None, None),
            )
            .expect("the second row is created");
        let out = Wait { facade, slot: orchestrator }
            .call(input(serde_json::json!({
                "id": second.id.as_str(),
                "kind": "user",
                "ask": "clarification",
                "question": "Which vault?",
                "version": second.version,
            })))
            .await;
        assert!(!out.is_error, "the clarification lands: {out:?}");
        let stored = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == second.id)
            .expect("the second row is stored");
        let request = stored.request.expect("the ask rides the second row");
        assert_eq!(request.kind, AskKind::Clarification, "the stated kind lands, not the default");
        assert_eq!(request.question, "Which vault?", "with its question");
        assert!(request.options.is_empty(), "a clarification carries no options");
    }

    /// **A teaching ask carries its class end to end.** The class is the
    /// policy-note key the board checks and draws; driven through the wait
    /// tool and the production facade, the stored request keeps it.
    #[tokio::test]
    async fn a_teaching_ask_carries_its_class_through_the_tool_and_the_facade() {
        let (ws, _rx) = crate::Workspace::testing_stub();
        ws.seed_test_project("myproj", "/tmp/w-teaching-seam");
        let facade = ProdTasksFacade::from_arc(&ws);
        let orchestrator = orchestrator_slot();
        let row = facade
            .create_task(&orchestrator, task_draft("the lesson", Some("orchestrator"), None, None))
            .expect("the row is created");
        let out = Wait { facade: facade.clone(), slot: orchestrator.clone() }
            .call(input(serde_json::json!({
                "id": row.id.as_str(),
                "kind": "user",
                "ask": "teaching",
                "question": "Which lesson?",
                "class": "the-class",
                "version": row.version,
            })))
            .await;
        assert!(!out.is_error, "the teaching lands: {out:?}");
        let stored = ws
            .tasks_for_project("myproj")
            .into_iter()
            .find(|task| task.id == row.id)
            .expect("the row is stored");
        let request = stored.request.expect("the ask rides the row");
        assert_eq!(request.kind, AskKind::Teaching, "the stated kind lands");
        assert_eq!(request.class.as_deref(), Some("the-class"), "with its class");
    }

    /// **A wait with no deadline carries none of the fields.**
    /// `due_at` and `default` are absent together - the store cannot hold a
    /// deadline without one, there is no approve default - with `ran_at`
    /// separate, present only once a default's run is recorded.
    #[tokio::test]
    async fn a_wait_without_a_deadline_carries_no_default() {
        let facade = Arc::new(MockTasksFacade::default());
        facade.rows.lock().push(row_waiting_on(dependency_wait()));

        let out = Get { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "id": "t-1" })))
            .await;
        assert!(!out.is_error, "get succeeds: {out:?}");
        let whole: serde_json::Value =
            serde_json::from_str(text_of(&out)).expect("the row is json");
        // **The wait itself first**, so a dropped waiting object cannot make
        // the absence checks below pass vacuously.
        assert_eq!(whole["waiting"]["kind"], "dependency", "the wait is on the row: {whole}");
        assert!(whole["waiting"].get("due_at").is_none(), "no deadline, no due_at: {whole}");
        assert!(whole["waiting"].get("default").is_none(), "and no default: {whole}");
        assert!(whole["waiting"].get("ran_at").is_none(), "and nothing ran: {whole}");
        assert!(whole["waiting"].get("expired_at").is_none(), "and nothing spent it: {whole}");

        let out =
            List { facade, slot: orchestrator_slot() }.call(input(serde_json::json!({}))).await;
        let listed = listed_json(&out);
        assert_eq!(
            listed[0]["waiting"]["kind"], "dependency",
            "the compact wait is there: {listed}"
        );
        assert!(listed[0]["waiting"].get("due_at").is_none(), "the compact row too: {listed}");
        assert!(listed[0]["waiting"].get("default").is_none(), "and no default: {listed}");
        assert!(listed[0]["waiting"].get("ran_at").is_none(), "and nothing ran: {listed}");
    }

    /// The answer verb threads the user's choice and note to the core; both
    /// the orchestrator and the holding thread reach the facade, which
    /// enforces the holder rule.
    #[tokio::test]
    async fn answer_threads_the_choice_and_the_note() {
        let facade = Arc::new(MockTasksFacade::default());
        let out = Answer { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({
                "id": "t-1",
                "choice": "flag it",
                "note": "until the bench is green",
                "version": 0,
            })))
            .await;
        assert!(!out.is_error, "answer succeeds: {out:?}");
        let calls = facade.answered.lock();
        assert_eq!(calls[0].1, TaskId::from("t-1"));
        assert_eq!(calls[0].2.as_deref(), Some("flag it"), "the choice is the value the tool sent");
        assert_eq!(calls[0].5.as_deref(), Some("until the bench is green"));
    }

    /// The answer door carries one value per kind: text for a
    /// clarification and a teaching (with its lesson), a disposition for
    /// an exception, and the tool refuses when two are sent at once.
    #[tokio::test]
    async fn answer_threads_the_value_the_ask_kind_needs() {
        let facade = Arc::new(MockTasksFacade::default());
        let answer = Answer { facade: facade.clone(), slot: orchestrator_slot() };
        let out = answer
            .call(input(serde_json::json!({
                "id": "t-1",
                "text": "Granite",
                "version": 0,
            })))
            .await;
        assert!(!out.is_error, "a clarification's text succeeds: {out:?}");
        assert_eq!(facade.answered.lock()[0].3.as_deref(), Some("Granite"), "the text rides it");

        let out = answer
            .call(input(serde_json::json!({
                "id": "t-2",
                "disposition": "retry",
                "version": 0,
            })))
            .await;
        assert!(!out.is_error, "an exception's disposition succeeds: {out:?}");
        assert_eq!(facade.answered.lock()[1].4.as_deref(), Some("retry"));

        let out = answer
            .call(input(serde_json::json!({
                "id": "t-3",
                "text": "report the flake",
                "lesson": "never retry a flake twice",
                "version": 0,
            })))
            .await;
        assert!(!out.is_error, "a teaching's lesson succeeds: {out:?}");
        assert_eq!(facade.answered.lock()[2].3.as_deref(), Some("report the flake"));
        assert_eq!(facade.answered.lock()[2].5.as_deref(), Some("never retry a flake twice"));

        let out = answer
            .call(input(serde_json::json!({
                "id": "t-4",
                "choice": "this",
                "text": "that",
                "version": 0,
            })))
            .await;
        assert!(out.is_error, "two values at once is refused");
        assert!(text_of(&out).contains("exactly one"), "{:?}", text_of(&out));
    }

    /// The policy door lists the project's notes and writes one; a write
    /// states both halves.
    #[tokio::test]
    async fn policy_lists_and_writes_with_both_halves() {
        let facade = Arc::new(MockTasksFacade::default());
        let policy = Policy { facade: facade.clone(), slot: orchestrator_slot() };
        let out = policy.call(input(serde_json::json!({}))).await;
        assert!(!out.is_error, "a bare call lists: {out:?}");
        assert!(text_of(&out).contains("\"notes\""), "the answer is the set: {:?}", text_of(&out));

        let out = policy
            .call(input(serde_json::json!({
                "class": "ci-flake",
                "text": "never retry a flake twice",
            })))
            .await;
        assert!(!out.is_error, "the orchestrator writes a note: {out:?}");
        assert!(text_of(&out).contains("ci-flake"));

        let out = policy.call(input(serde_json::json!({ "class": "ci-flake" }))).await;
        assert!(out.is_error, "half a write is refused");
        assert!(text_of(&out).contains("both"), "{:?}", text_of(&out));
    }

    /// `tasks__answer` is offered to both session kinds: a thread's call
    /// reaches the facade, which enforces the holder rule, and the
    /// description names the holder door.
    #[tokio::test]
    async fn a_thread_is_offered_the_answer_door_and_reaches_the_facade() {
        let facade = Arc::new(MockTasksFacade::default());
        let thread = SessionSlot::thread("TestOrg", "myproj", "w-1");
        let answer = Answer { facade: facade.clone(), slot: thread };
        let out = answer
            .call(input(serde_json::json!({ "id": "t-1", "choice": "flag it", "version": 0 })))
            .await;
        assert!(!out.is_error, "a thread's answer call reaches the facade: {out:?}");
        let calls = facade.answered.lock();
        assert_eq!(calls.len(), 1, "the facade records the thread's answer: {calls:?}");
        assert_eq!(calls[0].1, TaskId::from("t-1"), "the row it named reaches the facade");
        for clause in [
            "the orchestrator may record any ask in its project",
            "the workflow leaves a live thread's row to the holding thread",
            "records any answer to an ask here whenever the user gives it",
            "asks the person directly on a needed-now ask its orchestrator minted on its row and \
             told it to ask",
            "asks the person directly once the waiting period passes unanswered with a default \
             that initiates the direct ask (`escalate` or `reask`) - or the drive names the \
             acknowledgement as forgotten - and messages its orchestrator the outcome with \
             `agents__send_message`",
            "an `expire` default ends the row canceled",
            "The orchestrator takes a row whose holding thread is gone - failed or despawned; a \
             sleeping thread is nudged at its next start and is not gone - or an ask on an \
             unowned row - a row with no owner, never a row that was never minted, which \
             `tasks__wait` refuses until taken - with `tasks__update` `owner: \
             \"orchestrator\"` before it asks and records it",
            "a thread records only an ask on a row it holds",
        ] {
            assert!(
                answer.description().contains(clause),
                "tasks__answer does not state the holder door ({clause}): {}",
                answer.description(),
            );
        }
    }

    #[tokio::test]
    async fn a_thread_is_not_offered_the_raise_door() {
        let facade = Arc::new(MockTasksFacade::default());
        let thread = SessionSlot::thread("TestOrg", "myproj", "w-1");
        let out = Raise { facade: facade.clone(), slot: thread }
            .call(input(serde_json::json!({ "id": "t-1", "version": 0 })))
            .await;
        assert!(out.is_error, "a thread is not offered the orchestrator's re-raise door");
        assert!(facade.raised.lock().is_empty(), "and the facade is never reached");
    }

    /// The compact default, the terminal exclusion, the detail opt-in and
    /// the empty-result causes are shipped text a session reads as it
    /// reaches for the tool, so every lever is named where the caller meets
    /// it.
    #[test]
    fn the_list_description_states_the_compact_default_and_the_detail_opt_in() {
        let tool = List { facade: MockTasksFacade::new().into_arc(), slot: orchestrator_slot() };
        for clause in [
            "The default read carries pending, in_progress, waiting and failed rows",
            "a completed or canceled row is history and is left out",
            "the read ends with a line counting what was withheld by status",
            "A `status` filter overrides that default",
            "`detail: true`",
            "`returned`",
            "`truncated`",
            "The default limit is 20",
        ] {
            assert!(
                tool.description().contains(clause),
                "the list description states ({clause}): {}",
                tool.description(),
            );
        }
        for clause in [
            "An empty `rows` means your project has no tasks in flight",
            "or that your project could not be resolved",
            "A board this run could not load is an error naming that",
        ] {
            assert!(
                tool.description().contains(clause),
                "the list description owes {clause:?}: {}",
                tool.description(),
            );
        }
        assert!(
            !tool.description().contains("could not read its stored tasks"),
            "the unread board is an error now, not an empty-result cause: {}",
            tool.description(),
        );
        let detail = tool.input_schema()["properties"]["detail"]["description"]
            .as_str()
            .expect("the opt-in carries a description")
            .to_owned();
        assert!(detail.contains("whole record"), "the opt-in says what it returns: {detail}");
        assert!(detail.contains("the parent and its subject"), "and names the pointers: {detail}");
    }

    /// The list opens with the date, so a session reading it never does
    /// date arithmetic against bare timestamps.
    #[tokio::test]
    async fn the_list_opens_with_a_dated_line() {
        let facade = Arc::new(MockTasksFacade::default());
        let out =
            List { facade, slot: orchestrator_slot() }.call(input(serde_json::json!({}))).await;
        assert!(!out.is_error, "list succeeds: {out:?}");
        let text = text_of(&out);
        let first = text.lines().next().expect("a first line");
        assert!(first.starts_with("now "), "the list opens with the date: {first}");
        assert!(first.contains('T'), "in RFC3339: {first}");
    }

    #[tokio::test]
    async fn ready_narrows_to_rows_nothing_holds() {
        let facade = Arc::new(MockTasksFacade::default());
        let out = List { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({ "ready": true })))
            .await;
        assert!(!out.is_error, "list succeeds: {out:?}");
        assert_eq!(facade.listed.lock()[0].3, Some(true), "and the filter was threaded");
    }

    #[test]
    fn tool_names_are_the_task_family() {
        // Assert the base tool names only. These are host-native tools
        // declared under their bare names, and the auto-approve predicate
        // matches the declared host-tool names exactly.
        let facade = MockTasksFacade::new().into_arc();
        let slot = orchestrator_slot();
        let create = Create { facade: facade.clone(), slot: slot.clone() };
        let update = Update { facade: facade.clone(), slot: slot.clone() };
        let list = List { facade: facade.clone(), slot: slot.clone() };
        let delete = Delete { facade: facade.clone(), slot: slot.clone() };
        let claim = Claim { facade: facade.clone(), slot: slot.clone() };
        let wait = Wait { facade: facade.clone(), slot: slot.clone() };
        let raise = Raise { facade: facade.clone(), slot: slot.clone() };
        let policy = Policy { facade, slot };
        assert_eq!(create.name(), "tasks__create");
        assert_eq!(update.name(), "tasks__update");
        assert_eq!(list.name(), "tasks__list");
        assert_eq!(delete.name(), "tasks__delete");
        assert_eq!(claim.name(), "tasks__claim");
        assert_eq!(policy.name(), "tasks__policy");
        assert_eq!(wait.name(), "tasks__wait");
        assert_eq!(raise.name(), "tasks__raise");
    }

    #[tokio::test]
    async fn claim_threads_the_stated_id_and_echoes_the_row() {
        let facade = Arc::new(MockTasksFacade::default());
        let mut task = sample_task();
        task.status = TaskStatus::InProgress;
        task.owner = Some(SessionSlot::thread("TestOrg", "myproj", "w-1"));
        *facade.claim_result.lock() = Some(Ok(task));
        let slot = SessionSlot::thread("TestOrg", "myproj", "w-1");
        let out = Claim { facade: facade.clone(), slot }
            .call(input(serde_json::json!({
                "id": "t-1",
                "version": 0
            })))
            .await;
        assert!(!out.is_error, "claim succeeds: {out:?}");
        let calls = facade.claimed.lock();
        assert_eq!(calls[0].1, "t-1", "the stated id reaches the facade");
        let json: serde_json::Value =
            serde_json::from_str(text_of(&out)).expect("the result is the claimed record");
        assert_eq!(json["status"], "in_progress");
        assert_eq!(json["owner"], "w-1");
    }

    #[tokio::test]
    async fn a_claim_with_no_id_is_refused_without_touching_the_facade() {
        let facade = Arc::new(MockTasksFacade::default());
        let out = Claim { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({})))
            .await;
        assert!(out.is_error, "a claim names the row it wants");
        assert!(facade.claimed.lock().is_empty(), "invalid input never reaches the facade");
    }

    #[tokio::test]
    async fn wait_threads_kind_detail_and_blocker() {
        let facade = Arc::new(MockTasksFacade::default());
        let out = Wait { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({
                "id": "t-1",
                "kind": "dependency",
                "detail": "the board read has to land first",
                "on": ["t-9"],
                "version": 0,
            })))
            .await;
        assert!(!out.is_error, "wait succeeds: {out:?}");
        let calls = facade.waited.lock();
        assert_eq!(calls[0].2, WaitingKind::Dependency);
        assert_eq!(calls[0].3.as_deref(), Some("the board read has to land first"));
        assert_eq!(calls[0].4, vec![TaskId::from("t-9")]);
    }

    /// The orchestrator answers from the tool read: a orchestrator wait's question rides
    /// the row `tasks__get` and the list return, not only the store.
    #[test]
    fn a_orchestrator_waits_question_crosses_in_the_tool_read() {
        let row = board_row(Task {
            waiting_on: Some(Waiting {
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
            }),
            ..sample_task()
        });
        let detail = board_row_to_json(&row);
        assert_eq!(detail["waiting"]["kind"], "orchestrator", "{detail}");
        assert_eq!(detail["waiting"]["question"], "ship the additive shape?", "{detail}");
        let compact = board_row_compact(&row);
        assert_eq!(compact["waiting"]["question"], "ship the additive shape?", "{compact}");
    }

    #[tokio::test]
    async fn a_dependency_wait_without_on_is_refused() {
        for payload in [
            serde_json::json!({ "id": "t-1", "kind": "dependency", "version": 0 }),
            serde_json::json!({ "id": "t-1", "kind": "dependency", "on": [], "version": 0 }),
        ] {
            let facade = Arc::new(MockTasksFacade::default());
            let out = Wait { facade: facade.clone(), slot: orchestrator_slot() }
                .call(input(payload))
                .await;
            assert!(out.is_error, "a dependency wait names at least one blocker");
            let said = text_of(&out);
            for clause in [
                "a dependency wait needs `on`, one or more task ids it waits on",
                "If you stated it, this call arrived without it",
                "keeps the catalogue it was spawned with",
                "dropped before forge reads it",
            ] {
                assert!(said.contains(clause), "the refusal owes {clause:?}: {said}");
            }
            assert!(facade.waited.lock().is_empty(), "invalid input never reaches the facade");
        }
    }

    /// The wait description and its schema are shipped text a caller reads
    /// as it reaches for the verb: the orchestrator wait and its kinds, the
    /// multi-blocker dependency rules and the array `on`, the attention
    /// rule and the channel a user ask routes through, the zero-waits rules
    /// and the orchestrator-only decision mint, and the deadline fields.
    #[test]
    fn the_wait_description_states_the_orchestrator_wait() {
        let wait = Wait { facade: MockTasksFacade::new().into_arc(), slot: orchestrator_slot() };
        let description = wait.description();
        for clause in [
            "blocked on its orchestrator's answer parks the row with `kind: orchestrator`",
            "a thread handing over a change with no look gate holds the row with `kind: \
             orchestrator` and no question, and the orchestrator completes it at the cut's \
             merge or cancels it with the close's verdict",
            "the thread instructions carry the rest",
            "A thread waiting on an open PR from its cut can hold a row it owns with `kind: \
             resource`, naming the PR's repository and number or link in `detail`; the thread \
             moves the row off waiting once the PR merges or closes, when the orchestrator \
             messages it that the PR merged or closed or on its next turn.",
            "an open PR from a cut, waited on until the PR merges or closes",
        ] {
            assert!(
                description.contains(clause),
                "tasks__wait does not state the orchestrator wait ({clause}): {description}",
            );
        }
        for clause in [
            "dependency (one or more other tasks: put their ids in the `on` array; the row waits \
             for all of them and the last to end or be deleted clears the wait and returns the \
             row to pending)",
            "A dependency wait names one to 16 tasks in `on`",
            "every blocker must end or be deleted before the row is released",
            "when one blocker ends or is deleted while others remain, the wait shrinks to what \
             remains and keeps its start and the orchestrator's `parked` deferral, while a \
             legacy wait stored with `on` on another kind also keeps the chase's re-plan marker \
             and any deadline it held (a dependency wait itself takes no deadline)",
            "when the last blocker ends or is deleted, the wait clears and the row returns to \
             pending",
            "A blocker that already ended, the row itself, and a cycle through dependency edges \
             are refused",
            "a non-empty `on` is refused on any other wait kind",
            "A dependency wait is on the task or tasks it names, not on the user",
            "blocker set (in any order)",
            "A wait whose blocker set, words, ask or deadline changed is a new wait",
            "The row and every `on` blocker are named by a full id or any unique prefix of one",
            "Refused for a row you do not hold (except the orchestrator's `kind: user` ask on \
             an owned row), or one that is not there, and for a dependency wait naming no \
             blocker or more than 16 blockers, a blocker that already ended, the row itself, or \
             a cycle",
        ] {
            assert!(
                description.contains(clause),
                "tasks__wait does not state multi-blocker waits ({clause}): {description}",
            );
        }
        for clause in [
            "Route a decision to the person when they asked for a hold",
            "something is still genuinely ambiguous after the decision model, peer opinions and \
             the team's own review",
            "when the person should look at the work when they come back",
            "a clarification for a fact only they have",
            "an exception for a disposition on a fault",
            "a teaching when a class keeps recurring and a lesson settles it",
        ] {
            assert!(
                description.contains(clause),
                "the wait description owes {clause:?}: {description}",
            );
        }
        let detail_text = wait.input_schema()["properties"]["detail"]["description"]
            .as_str()
            .expect("the detail property carries a description")
            .to_owned();
        for clause in [
            "why it needs the user specifically, what is already decided, what is open, the \
             recommendation in one word when one exists, what their answer changes, and the \
             links to read",
            "a bare question with no why is its own failure",
            "A wait is a flag, not a stop",
            "unless the user asked for a stop",
        ] {
            assert!(detail_text.contains(clause), "the detail line owes {clause:?}: {detail_text}");
        }
        for clause in [
            "Every ask on the person other than a thread's four direct cases - non-convergence, \
             a look (a preview the user looks at directly, or the board's \
             `verify: user` look), a fact only the user has, and the brainstorm it owns, \
             which the thread asks directly in its own chat (for a look, showing the proof in \
             the chat as screenshots or measured evidence (not a hand-off) first) - is minted \
             here as a board row waiting on the user, with its waiting period: its `due` (24h \
             escalate by default), which stays on the wait when parked",
            "**Urgency picks the channel**: a thread's four direct cases are asked directly in \
             its own chat, not minted here; every other user ask is minted by the orchestrator \
             here with `tasks__wait` first, even for an ask needed now (the answer changes \
             what this turn does and nothing else can run). A needed-now ask is \
             asked directly at once by the seat holding the row - the orchestrator on its row, \
             which records the answer with `tasks__answer`; on a thread's row the orchestrator \
             tells the holding thread to ask, and the thread asks directly, records the answer \
             itself with `tasks__answer`, and messages its orchestrator the outcome with \
             `agents__send_message` - while an ask that is not immediate waits out its waiting \
             period, and once the period passes its default runs: `escalate` and `reask` mean \
             the seat holding the row asks directly, and `expire` ends it canceled",
            "A direct ask parks the whole session: crons, peer messages and thread reports \
             queue behind it, so use a direct ask on your own schedule only when the answer \
             changes what this turn does and nothing else can run",
            "When a recommendation exists and other work can proceed, put the ask on the board \
             with its waiting period, proceed on the recommendation, and report both",
            "a clarification for a fact only they have",
            "an exception for a disposition on a fault",
            "a teaching when a class keeps recurring and a lesson settles it",
        ] {
            assert!(
                description.contains(clause),
                "tasks__wait does not state the channel ({clause}): {description}",
            );
        }
        for clause in [
            "A user wait that the orchestrator has not parked (`parked: true`, its recorded \
             deferral) and the person has not snoozed (`snooze`, their own deferral until it \
             passes) carries its recommendation in one word in `detail` when one exists",
            "once the wait's waiting period has passed (its `due` has run, parked or not, \
             snoozed or not) and the ask is still unanswered, its default runs - `expire` \
             ends the row canceled, and for an ask `escalate` and `reask` make the direct ask \
             owed - and when the drive names an acknowledgement as forgotten, for an ask the \
             direct ask is owed the same way",
            "A look, the `verify: user` gate's wait, carries no recommendation; the seat \
             holding a look shows the proof in the chat as screenshots or measured evidence \
             - never a `documents__hand_off` reviewable card or a `browser_hand_off` - and \
             puts it to the user directly with `AskUserQuestion` (approve or send back). A \
             thread holding a look does so itself in its own chat, then messages the outcome \
             to its orchestrator, which records the user's approve with `tasks__approve` (a \
             send-back updates the row as before); the orchestrator holding a look shows the \
             proof and asks the user directly itself. The orchestrator never re-asks a \
             question a thread is putting or has put to the user.",
            "A blocked row is never a parking spot",
            "put it in waiting here and take up ready work",
            "a thread holds exactly one row it is actively acting on",
            "messages its orchestrator about the wait in the same turn",
            "a waiting state is never a resting state",
        ] {
            assert!(
                description.contains(clause),
                "tasks__wait does not carry the zero-waits rule ({clause}): {description}",
            );
        }
        assert!(
            description.contains(
                "A parked user ask stays exempt only until its `due` passes, never past it; a \
                 parked look stays exempt past its due and never runs a default; an unparked \
                 look's due default still runs (`escalate`/`reask` send the orchestrator a \
                 message and spend or re-arm the deadline; `expire` cancels the row) but the \
                 look never becomes a due-initiated direct ask and keeps its own \
                 approve/send-back path; a snoozed look is not named in the drive's nudge and \
                 no thread is nudged for it while its snooze holds"
            ),
            "the wait description states the look's parked exemption, unparked default and \
             snoozed rule",
        );
        for clause in [
            "Put a row you hold into waiting and state what it waits on",
            "the orchestrator may put a `kind: user` ask on any owned row in its project, a \
             thread's row included; a thread never waits another seat's row",
            "Only the orchestrator raises a user ask",
            "a thread that believes the call is the person's hands it to its orchestrator",
            "a thread that believes the call is the person's hands it to its orchestrator, \
             which mints it on the board row with `tasks__wait` - a thread's own row included; \
             a thread's four direct cases are asked directly in its own chat, not minted as \
             board asks. The holding thread records any answer to an ask whenever the user \
             gives it; it asks directly on a needed-now ask its orchestrator minted on its row \
             and told it to ask, and once the waiting period passes unanswered with a default \
             that initiates the direct ask (`escalate` or `reask`) - or the drive names the \
             acknowledgement as forgotten - it puts the question to the user directly and \
             records the answer with `tasks__answer`, while an `expire` default ends the row \
             canceled; a look stays the orchestrator's to attest: the seat holding the look \
             shows the proof in the chat as screenshots or measured evidence - never a \
             `documents__hand_off` reviewable card or a `browser_hand_off` - and asks the user \
             directly with `AskUserQuestion` (approve or send back), a thread holding a look \
             messaging the outcome to its orchestrator, which records the approve with \
             `tasks__approve`",
            "a thread's four direct cases are asked directly in its own chat, not minted as \
             board asks",
            "it asks directly on a needed-now ask its orchestrator minted on its row and told \
             it to ask",
            "The row must be yours - the orchestrator may put a user ask (`kind: user`) on \
             any owned row in its project, a thread's row included, and the row stays its \
             owner's",
        ] {
            assert!(
                description.contains(clause),
                "tasks__wait does not keep the ask with the orchestrator ({clause}): {description}",
            );
        }
        let schema = wait.input_schema();
        let on = &schema["properties"]["on"];
        assert_eq!(on["type"], "array", "on is an array: {on}");
        assert_eq!(on["minItems"], 1, "with at least one id: {on}");
        assert_eq!(on["maxItems"], 16, "and at most sixteen: {on}");
        assert_eq!(on["items"]["type"], "string", "of task id strings: {on}");
        let on_description = on["description"].as_str().unwrap_or_default();
        for clause in [
            "the task ids it waits on, one to 16",
            "each a full id or any unique prefix of one",
            "The row waits for all of them; when the last ends or is deleted the wait clears \
             and the row returns to pending",
            "Refused on any other kind",
        ] {
            assert!(
                on_description.contains(clause),
                "the on schema owes {clause:?}: {on_description}",
            );
        }
        assert_eq!(
            schema["properties"]["kind"]["enum"],
            serde_json::json!(["user", "dependency", "resource", "orchestrator"]),
            "the schema names the orchestrator kind",
        );
        let kind = schema["properties"]["kind"]["description"]
            .as_str()
            .expect("the kind property carries a description");
        assert!(
            kind.contains("`dependency` one or more other tasks (their ids in `on`)"),
            "the kind schema describes a dependency as one or more other tasks: {kind}",
        );
        assert!(
            kind.contains("or a hand-over wait held to the cut's merge or close"),
            "the kind property does not state the hand-over wait: {kind}",
        );
        assert!(
            kind.contains("an open PR from a cut, waited on until the PR merges or closes"),
            "the kind property does not state the resource PR wait: {kind}",
        );
        let question = schema["properties"]["question"]["description"]
            .as_str()
            .expect("the question property carries a description");
        for clause in [
            "Required for `kind: orchestrator` except a hand-over wait, which carries no question",
            "refused for a dependency or resource",
        ] {
            assert!(
                question.contains(clause),
                "the question property does not state the orchestrator rule ({clause}): {question}",
            );
        }
        let detail = schema["properties"]["detail"]["description"]
            .as_str()
            .expect("the detail property carries a description");
        assert!(
            detail.contains(
                "a hand-over wait (no question) carries the hand-over words - the local head, \
                 branch and repo"
            ),
            "the detail property does not state the hand-over words: {detail}",
        );
        assert!(
            detail.contains(
                "A resource wait names what is being waited on - for an open PR from a cut, the \
                 PR's repository and number or link."
            ),
            "the detail property does not state what a resource wait names: {detail}",
        );
        assert!(
            ORCHESTRATOR_WAIT_TIMER_REFUSAL
                .contains("for a hand-over wait, held to the cut's merge or close"),
            "the timer refusal names the hand-over carve-out: {ORCHESTRATOR_WAIT_TIMER_REFUSAL}",
        );
        let due = schema["properties"]["due"]["description"]
            .as_str()
            .expect("the due property carries a description")
            .to_owned();
        assert!(
            due.contains("a wait on the person")
                && due.contains("A dependency, resource or orchestrator wait refuses it"),
            "the due property says what a deadline rides: {due}",
        );
        let default = schema["properties"]["default"]["description"]
            .as_str()
            .expect("the default property carries a description")
            .to_owned();
        for clause in [
            "runs when `due` passes on a wait on the person, parked or unparked (a parked look \
             never runs one; an unparked look's due default still runs (`escalate`/`reask` \
             send the orchestrator a message and spend or re-arm the deadline; `expire` \
             cancels the row) but the look never becomes a due-initiated direct ask)",
            "tells the orchestrator the wait went unanswered and, for an ask, the direct ask \
             is owed",
            "re-notifies the orchestrator, re-arms the deadline and, for an ask, owes the \
             direct ask the same way",
        ] {
            assert!(
                default.contains(clause),
                "the default property owes {clause:?} where it runs: {default}",
            );
        }
        assert!(
            description.contains("every other wait refuses the pair"),
            "the description separates the kinds the drive times: {description}",
        );
        for retired in [
            "use a direct ask only when the answer changes what this turn does and nothing else \
             can run",
            "every ask on the person is first minted with `tasks__wait` as a board row waiting \
             on the user the moment it arises",
            "until it is answered, withdrawn, parked or snoozed",
        ] {
            assert!(
                !description.contains(retired),
                "tasks__wait still carries the retired wording {retired:?}: {description}",
            );
        }
    }

    /// A orchestrator wait threads its question to the facade as data, trimmed, and
    /// builds no ask draft: the ask on the person has its own kind.
    #[tokio::test]
    async fn wait_threads_a_orchestrator_question_to_the_facade() {
        let facade = Arc::new(MockTasksFacade::default());
        let out =
            Wait { facade: facade.clone(), slot: SessionSlot::thread("TestOrg", "myproj", "w-1") }
                .call(input(serde_json::json!({
                    "id": "t-1",
                    "kind": "orchestrator",
                    "question": "ship it?",
                    "version": 0,
                })))
                .await;
        assert!(!out.is_error, "the orchestrator wait is accepted: {out:?}");
        let calls = facade.waited.lock();
        assert_eq!(calls[0].2, WaitingKind::Orchestrator);
        assert_eq!(calls[0].3, None, "a orchestrator wait carries no detail");
        assert_eq!(calls[0].6.as_deref(), Some("ship it?"), "the question threads as data");
        assert!(calls[0].5.is_none(), "a orchestrator wait is not an ask draft");
    }

    /// A orchestrator wait is the orchestrator's to answer: each timer field it never
    /// carries is refused on its own, before anything reaches the facade -
    /// one field alone must be enough to trip the rule.
    #[tokio::test]
    async fn a_orchestrator_wait_refuses_the_timer_fields() {
        for extra in [
            serde_json::json!({"ask": "decision"}),
            serde_json::json!({"due": "30m"}),
            serde_json::json!({"default": "escalate"}),
        ] {
            let facade = Arc::new(MockTasksFacade::default());
            let mut payload = serde_json::json!({
                "id": "t-1",
                "kind": "orchestrator",
                "question": "ship it?",
                "version": 0,
            });
            for (key, value) in extra.as_object().expect("an extra field") {
                payload[key.as_str()] = value.clone();
            }
            let out = Wait {
                facade: facade.clone(),
                slot: SessionSlot::thread("TestOrg", "myproj", "w-1"),
            }
            .call(input(payload.clone()))
            .await;
            assert!(out.is_error, "a orchestrator wait carries no timer ({extra})");
            assert_eq!(
                text_of(&out),
                ORCHESTRATOR_WAIT_TIMER_REFUSAL,
                "the refusal is the one sentence both write doors state ({extra})",
            );
            assert!(
                facade.waited.lock().is_empty(),
                "the refusal never reaches the facade ({extra})",
            );
        }
    }

    /// A orchestrator wait's question is the whole ask: the ask-shaped fields
    /// it never carries, and a detail beside the question, are refused on
    /// their own rather than silently dropped.
    #[tokio::test]
    async fn a_orchestrator_wait_refuses_the_ask_fields() {
        for extra in [
            serde_json::json!({"options": ["yes", "no"]}),
            serde_json::json!({"class": "some-class"}),
            serde_json::json!({"detail": "the why nobody draws"}),
        ] {
            let facade = Arc::new(MockTasksFacade::default());
            let mut payload = serde_json::json!({
                "id": "t-1",
                "kind": "orchestrator",
                "question": "ship it?",
                "version": 0,
            });
            for (key, value) in extra.as_object().expect("an extra field") {
                payload[key.as_str()] = value.clone();
            }
            let out = Wait {
                facade: facade.clone(),
                slot: SessionSlot::thread("TestOrg", "myproj", "w-1"),
            }
            .call(input(payload.clone()))
            .await;
            assert!(out.is_error, "a orchestrator wait carries no ask-shaped field ({extra})");
            assert!(
                text_of(&out).contains("its `question` is the whole ask"),
                "the refusal names the rule it holds ({extra}): {}",
                text_of(&out),
            );
            assert!(
                facade.waited.lock().is_empty(),
                "the refusal never reaches the facade ({extra})",
            );
        }
    }

    /// **A questionless orchestrator wait is the hand-over shape.** It lands
    /// with no question, and `detail` carries the hand-over words - the local
    /// head, branch and repo.
    #[tokio::test]
    async fn a_hand_over_wait_lands_with_its_detail() {
        let facade = Arc::new(MockTasksFacade::default());
        let out =
            Wait { facade: facade.clone(), slot: SessionSlot::thread("TestOrg", "myproj", "w-1") }
                .call(input(serde_json::json!({
                    "id": "t-1",
                    "kind": "orchestrator",
                    "detail": "held to the cut's merge or close",
                    "version": 0,
                })))
                .await;
        assert!(!out.is_error, "the hand-over wait is accepted: {out:?}");
        {
            let calls = facade.waited.lock();
            assert_eq!(calls.len(), 1, "the hand-over wait reached the facade");
            assert_eq!(calls[0].2, WaitingKind::Orchestrator);
            assert_eq!(
                calls[0].3.as_deref(),
                Some("held to the cut's merge or close"),
                "the detail rides the hand-over wait",
            );
            assert_eq!(calls[0].6, None, "the hand-over wait carries no question");
        }
    }

    /// The schema says a question is refused for a dependency or resource
    /// wait, and the tool holds that for each: the row is not folded into a
    /// user ask behind the caller's back.
    #[tokio::test]
    async fn a_dependency_wait_refuses_a_question() {
        for (kind, extra) in [
            ("dependency", serde_json::json!({"on": ["t-2"]})),
            ("resource", serde_json::json!({})),
        ] {
            let facade = Arc::new(MockTasksFacade::default());
            let mut payload = serde_json::json!({
                "id": "t-1",
                "kind": kind,
                "question": "which shape?",
                "version": 0,
            });
            for (key, value) in extra.as_object().expect("an extra field") {
                payload[key.as_str()] = value.clone();
            }
            let out = Wait { facade: facade.clone(), slot: orchestrator_slot() }
                .call(input(payload))
                .await;
            assert!(out.is_error, "a {kind} wait carries no question");
            assert!(
                text_of(&out).contains("belongs to a orchestrator wait or an ask on the person"),
                "the refusal names the rule it holds ({kind}): {}",
                text_of(&out),
            );
            assert!(
                facade.waited.lock().is_empty(),
                "the refusal never reaches the facade ({kind})",
            );
        }
    }

    /// **The drive times only a wait on the person.** A dependency or
    /// resource wait carrying a timer is refused by name before anything
    /// reaches the facade, so no wait is created carrying a deadline
    /// nothing would consult - either half of the pair alone is enough
    /// to trip the rule.
    #[tokio::test]
    async fn a_dependency_or_resource_wait_refuses_the_timer_fields() {
        for (kind, extra, refusal) in [
            ("dependency", serde_json::json!({"on": ["t-2"]}), DEPENDENCY_WAIT_TIMER_REFUSAL),
            ("resource", serde_json::json!({}), RESOURCE_WAIT_TIMER_REFUSAL),
        ] {
            for timer in [
                serde_json::json!({"due": "6d"}),
                serde_json::json!({"default": "escalate"}),
                serde_json::json!({"due": "6d", "default": "escalate"}),
            ] {
                let facade = Arc::new(MockTasksFacade::default());
                let mut payload = serde_json::json!({
                    "id": "t-1",
                    "kind": kind,
                    "version": 0,
                });
                for (key, value) in extra.as_object().expect("the kind's own fields") {
                    payload[key.as_str()] = value.clone();
                }
                for (key, value) in timer.as_object().expect("a timer field") {
                    payload[key.as_str()] = value.clone();
                }
                let out = Wait { facade: facade.clone(), slot: orchestrator_slot() }
                    .call(input(payload))
                    .await;
                assert!(out.is_error, "a {kind} wait carries no timer ({timer})");
                assert_eq!(
                    text_of(&out),
                    refusal,
                    "the refusal names what ends the wait, not a timer ({kind}, {timer})",
                );
                assert!(
                    facade.waited.lock().is_empty(),
                    "the refusal creates no wait at all, let alone one with a deadline \
                     ({kind}, {timer})",
                );
            }
        }
    }

    /// **A wait on the person takes both timer fields.** They ride its
    /// ask, so the pair reaches the facade intact rather than being
    /// refused with the kinds the drive never times.
    #[tokio::test]
    async fn a_user_wait_threads_the_timer_pair() {
        let facade = Arc::new(MockTasksFacade::default());
        let out = Wait { facade: facade.clone(), slot: orchestrator_slot() }
            .call(input(serde_json::json!({
                "id": "t-1",
                "kind": "user",
                "ask": "decision",
                "question": "Which way?",
                "options": ["this", "that"],
                "due": "2h",
                "default": "reask",
                "version": 0,
            })))
            .await;
        assert!(!out.is_error, "a wait on the person takes the timer pair: {out:?}");
        let calls = facade.waited.lock();
        let ask = calls[0].5.as_ref().expect("the ask rides the wait");
        assert_eq!(ask.due.as_deref(), Some("2h"), "the deadline reaches the facade");
        assert_eq!(
            ask.default,
            Some(forge_primitives::tasks::DefaultIfIgnored::Reask),
            "with its named default",
        );
    }
}
