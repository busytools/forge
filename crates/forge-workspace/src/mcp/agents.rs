//! The `agents__*` family - one address space for every forge session.
//!
//! A target is a slot: `(org, project, label)`, with `orchestrator` reserved
//! for a project's own agent. Four verbs reach any slot from any
//! session; the rest act on the caller's own project and are orchestrator-only.

pub mod facade;
pub mod target;

use std::sync::Arc;

use forge_sdk::mcp::tool::{Tool, ToolInput, ToolOutput};

use crate::SessionSlot;
use crate::mcp::agents::facade::AgentDispatcher;
use crate::mcp::agents::target::{AgentTarget, TargetError};
use crate::mcp::threads::facade::{
    DespawnOutcome, ThreadCapSource, ThreadDespawnError, ThreadFacade, ThreadSpawnError,
    ThreadUpdateError,
};
use crate::peers::{MessageId, PeerStatus, WrappedKind, WrappedPrompt};
use crate::protocol::SessionChoice;

/// Attach the four any-caller verbs to an existing
/// [`McpServerBuilder`](forge_sdk::mcp::server::McpServerBuilder).
pub(crate) fn add_shared_tools(
    builder: forge_sdk::mcp::server::McpServerBuilder,
    dispatcher: Arc<AgentDispatcher>,
    slot: SessionSlot,
) -> forge_sdk::mcp::server::McpServerBuilder {
    let whoami = Whoami { dispatcher: dispatcher.clone(), slot: slot.clone() };
    let list = List { dispatcher: dispatcher.clone(), slot: slot.clone() };
    let handoff = Handoff { dispatcher: dispatcher.clone(), slot: slot.clone() };
    let send = SendMessage { dispatcher, slot };
    builder.tool(whoami).tool(list).tool(send).tool(handoff)
}

fn tool_error(text: String) -> ToolOutput {
    ToolOutput::error(text)
}

fn json_output(body: &serde_json::Value) -> ToolOutput {
    match serde_json::to_string_pretty(body) {
        Ok(json) => ToolOutput::text(json),
        Err(err) => tool_error(format!("response serialization failed: {err}")),
    }
}

/// The slot an agent is addressed by, which is the shape every row and
/// every response carries.
fn slot_json(slot: &SessionSlot) -> serde_json::Value {
    serde_json::json!({
        "org": slot.org(),
        "project": slot.project(),
        "label": slot.label(),
    })
}

/// A snapshot row: the address to pass back to `agents__send_message`,
/// then whatever the engine that produced the snapshot knows about the
/// seat.
fn row(slot: &SessionSlot, detail: &impl serde::Serialize) -> Result<serde_json::Value, String> {
    let mut body =
        serde_json::to_value(detail).map_err(|err| format!("snapshot serialization: {err}"))?;
    if let Some(obj) = body.as_object_mut() {
        obj.insert("slot".to_owned(), slot_json(slot));
    }
    Ok(body)
}

/// LLM-facing explanation of a target that did not resolve. Names the
/// reachable set, because a target that refuses is usually a typo.
fn target_error_message(err: &TargetError, known: &[PeerStatus]) -> String {
    match err {
        TargetError::Malformed { component } => format!(
            "the target's {component} is empty. Address an agent as (org, project, label), \
             where label names a thread and may be omitted for a project's own agent."
        ),
        TargetError::UnknownProject { org, project } => format!(
            "no project '{project}' is configured under org '{org}'. Call agents__list with \
             `all_projects: true` to see every configured project. Configured: {}.",
            known.iter().map(|p| format!("{}/{}", p.org, p.name)).collect::<Vec<_>>().join(", "),
        ),
    }
}

#[derive(serde::Deserialize)]
struct TargetArgs {
    #[serde(default)]
    org: Option<String>,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    label: Option<String>,
}

/// The name and org an envelope carries for the session that sent it,
/// derived from that session's own slot: the project for a project's own
/// agent, `project/label` for a thread, with the org beside it.
///
/// Derived rather than delegated to an engine, because one identity has to
/// hold on every path - the two engines answered this differently, the
/// in-project one by label and the cross-project one by project, so a
/// single thread rendered as two senders depending on which path carried
/// its message. The label is what keeps a thread distinguishable from its
/// own orchestrator at all: without it a thread messaging another project carried
/// the bare project name, which is exactly what its orchestrator sends.
fn sender_identity(slot: &SessionSlot) -> (String, String) {
    (crate::peers::seat_name(slot), slot.org().to_owned())
}

impl TargetArgs {
    /// The seat this call names. Optional in the parsed struct rather than
    /// required, so a missing half is a message naming what to pass rather
    /// than a serde error.
    fn resolve(&self, known: &[PeerStatus]) -> Result<AgentTarget, String> {
        let (Some(org), Some(project)) = (self.org.as_deref(), self.project.as_deref()) else {
            return Err(
                "a message needs a target: pass `org` and `project`, and `label` to reach a \
                 thread rather than the project's own agent. Call agents__list with \
                 `all_projects: true` to see who you can reach."
                    .to_owned(),
            );
        };
        AgentTarget::parse(known, org, project, self.label.as_deref())
            .map_err(|err| target_error_message(&err, known))
    }
}

/// `agents__handoff` - hand this seat over to a fresh session, from the
/// session itself.
pub(crate) struct Handoff {
    pub(crate) dispatcher: Arc<AgentDispatcher>,
    pub(crate) slot: SessionSlot,
}

#[derive(serde::Deserialize)]
struct HandoffArgs {
    #[serde(default)]
    brief: Option<String>,
}

#[async_trait::async_trait]
impl Tool for Handoff {
    fn name(&self) -> &'static str {
        "agents__handoff"
    }

    fn description(&self) -> &'static str {
        "Complete a running handoff by handing this seat to a fresh session that continues the \
         work. **This is the exit, never the entry**: a handoff starts at `/handoff` or at the \
         automatic trigger (fill or compaction), and this call is the handoff skill's last act. \
         \
         forge writes the ground truth itself - the seat, the working directory, the branch and \
         HEAD at the swap, the role, how much of the tree is uncommitted, and the transcript \
         path; the live state (the board, the threads, the crons and the files) is queried, not \
         printed - and the note you pass becomes the judgment half of the brief, delivered as \
         the new session's first turn and drawn as its handoff procedure row. \
         The chat opens fresh with that row: the previous conversation goes with the seat that \
         left. The swap happens after the current turn ends, never in the middle of it, on the \
         same order `/new` uses. \
         \
         Pass the note the skill has you write: the continuation the next session needs, in \
         whatever shape reads best."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "brief": {
                    "type": "string",
                    "description": "The handoff note the skill has you write: the continuation the next session needs, in whatever shape reads best.",
                },
            },
            "additionalProperties": false,
        })
    }

    async fn call(&self, input: ToolInput) -> ToolOutput {
        let args: HandoffArgs = match serde_json::from_value(input.value) {
            Ok(args) => args,
            Err(err) => return tool_error(format!("invalid arguments: {err}")),
        };
        // **A cold call gets the explanation, not a schema error.** The
        // likeliest cold call carries no arguments at all, so `brief` is
        // optional here and a missing note lands on the same refusal that
        // names the two doors.
        let note = args.brief.unwrap_or_default().trim().to_owned();
        if note.is_empty() {
            return tool_error(
                "agents__handoff completes a running handoff and carries its note; a handoff \
                 starts at /handoff or at the automatic trigger (fill or compaction)"
                    .to_owned(),
            );
        }
        match self.dispatcher.peers().handoff(&self.slot, note) {
            Ok(()) => json_output(&serde_json::json!({
                "status": "handoff note accepted",
                "runs": "after this turn ends",
            })),
            Err(err) => tool_error(err.to_string()),
        }
    }
}

/// `agents__whoami` - the caller's own slot and identity. No args.
pub(crate) struct Whoami {
    pub(crate) dispatcher: Arc<AgentDispatcher>,
    pub(crate) slot: SessionSlot,
}

#[async_trait::async_trait]
impl Tool for Whoami {
    fn name(&self) -> &'static str {
        "agents__whoami"
    }

    fn description(&self) -> &'static str {
        "Returns your own forge identity: the slot you are addressed by \
         (org, project, label) and what forge knows about it - project \
         path, current status, and when the session was spawned. Useful \
         when an inbound envelope says 'from agent X' and you want to \
         confirm whether X is you, when you need to tell another agent \
         which slot to answer, or when you need your own org and project \
         names to address someone else. Identity is stable for the \
         session, so most callers need this only once. Takes no \
         arguments."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false,
        })
    }

    async fn call(&self, _input: ToolInput) -> ToolOutput {
        let Some(identity) = self.dispatcher.peers().whoami(&self.slot) else {
            return tool_error(format!(
                "no identity resolved for caller {} (this is a forge bug; the caller slot \
                 should always resolve to a forge.toml project)",
                self.slot.display(),
            ));
        };
        match row(&self.slot, &identity) {
            Ok(body) => json_output(&body),
            Err(err) => tool_error(err),
        }
    }
}

/// `agents__list` - the seats you can address, the caller's own project
/// by default and every project on an explicit ask. No target args.
pub(crate) struct List {
    pub(crate) dispatcher: Arc<AgentDispatcher>,
    pub(crate) slot: SessionSlot,
}

#[derive(serde::Deserialize)]
struct ListArgs {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    all_projects: bool,
}

#[async_trait::async_trait]
impl Tool for List {
    fn name(&self) -> &'static str {
        "agents__list"
    }

    fn description(&self) -> &'static str {
        "List the agents you can reach, one row per seat, each addressed \
         by its slot (org, project, label). By default this lists YOUR \
         project's own agent and its threads - the set a session acts \
         with. Pass `all_projects: true` to list every configured \
         project, or `project` to name one. A project's own agent has \
         label 'orchestrator'; its threads each sit under their own label. \
         \
         A project's own agent is reachable whether or not it is \
         currently running: a sleeping project's agent is spawned by the \
         first message it receives, which is true of another \
         project's agent - your own is already up if you are reading \
         this. A thread row must be live for the message to land. \
         \
         Rows differ in what they carry - a project's agent reports its \
         path and liveness; a thread reports its charter, status, \
         activity, spawned_at, session_id and spawned_by (the spawner's \
         slot), plus `diagnostic` (the reason when it failed) and \
         `heal_attempt`/`heal_next_at` when a heal is scheduled. `status` \
         is the spawn \
         outcome, not the live activity: a connected thread reads Running \
         even while idle; a death after connect moves it to Restarting \
         while a heal has attempts left and to Failed when it does not, \
         and a failed resume moves it to Failed once no attempt remains; \
         `activity` is the live field - what forge last observed, not proof \
         of life: Running (a turn in flight, a prompt queued for the CLI, or background \
         work live), Idle (nothing working) or Attention (a working seat \
         blocked on a human) while the session is up, and Spawning, Restarting, Failed, \
         Sleeping or AuthRequired when it is not. `agents__list` derives it, \
         and the \
         `agents__spawn` reply's `worker` row carries the same field. \
         `spawned_at` is the spawn \
         time, so it tells a respawn from the original spawn, and \
         `session_id` is the id of the session the thread runs, or last \
         ran, under, which a resume of a thread with a prior session \
         keeps. Every row carries the slot to pass back to \
         agents__send_message. \
         \
         CROSS-PROJECT RULE (mutations only): whenever the user asks you \
         to CHANGE state in a project other than your own - edit files, \
         run a command, file an issue, push a branch, anything with side \
         effects - call this tool FIRST, with `all_projects: true` when \
         the target is another project, since your own is all the \
         default lists. If the target project appears here, do NOT cd \
         into it and mutate its files directly. Hand the \
         work off with agents__send_message, which delivers it to that \
         project's own agent. Each agent owns its own repo; stay in \
         your lane and let the other project's agent execute the change. \
         \
         Reading another project's files for context is fine - sometimes \
         scanning the source yourself gives a sharper answer than asking \
         the other agent. The constraint is only on writes / state \
         changes. \
         \
         An empty array means your project has no own agent or live \
         threads, or that your project could not be resolved, or that \
         this run could not read the roster. \
         \
         Takes no arguments for your own project; pass `project` to name \
         one project, or `all_projects: true` for every configured \
         project. They are mutually exclusive."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "project": {
                    "type": "string",
                    "description": "Optional. Project name to list instead of your own. Case-sensitive. Omit it, and omit `all_projects`, to list your own project.",
                },
                "all_projects": {
                    "type": "boolean",
                    "description": "Optional. Set true to list every configured project instead of your own. Off by default: your own project's agent and threads are the set a session acts with, and every project at once is more than a first read fits.",
                },
            },
            "additionalProperties": false,
        })
    }

    async fn call(&self, input: ToolInput) -> ToolOutput {
        let args: ListArgs = match serde_json::from_value(input.value) {
            Ok(a) => a,
            Err(err) => return tool_error(format!("invalid arguments: {err}")),
        };
        if args.all_projects && args.project.is_some() {
            return tool_error(
                "pass either `project` or `all_projects`, not both: `project` names one \
                 project and `all_projects` lists every configured project, while the default \
                 already lists your own"
                    .to_owned(),
            );
        }
        // The default is the caller's own project. A new session's first
        // orientation call is this one, and listing every project at once
        // is what overflowed that read (#3030); the full list is an
        // explicit ask.
        let filter: Option<&str> = if args.all_projects {
            None
        } else {
            Some(args.project.as_deref().unwrap_or(self.slot.project()))
        };

        let mut rows = Vec::new();
        for project in self.dispatcher.peers().list_peers() {
            if filter.is_some_and(|name| name != project.name) {
                continue;
            }
            let slot = SessionSlot::orchestrator(&project.org, &project.name);
            match row(&slot, &project) {
                Ok(row) => rows.push(row),
                Err(err) => return tool_error(err),
            }
        }
        for thread in self.dispatcher.threads().list_all_threads() {
            if filter.is_some_and(|name| name != thread.slot.project()) {
                continue;
            }
            match row(&thread.slot, &thread) {
                Ok(row) => rows.push(row),
                Err(err) => return tool_error(err),
            }
        }
        json_output(&serde_json::Value::Array(rows))
    }
}

/// `agents__send_message` - one verb for every send, to any seat.
///
/// There is no reply verb: a reply is another message to the seat that
/// sent you one, so every send is addressed the same way.
pub(crate) struct SendMessage {
    pub(crate) dispatcher: Arc<AgentDispatcher>,
    pub(crate) slot: SessionSlot,
}

#[derive(serde::Deserialize)]
struct SendMessageArgs {
    #[serde(flatten)]
    target: TargetArgs,
    message: String,
}

#[async_trait::async_trait]
impl Tool for SendMessage {
    fn name(&self) -> &'static str {
        "agents__send_message"
    }

    fn description(&self) -> &'static str {
        "Send a message to another forge agent - its own agent, or a \
         named thread - and return immediately. The target is a slot: \
         `org` and `project` name it, and `label` names the seat inside \
         that project. Omit `label` to reach the project's own agent; \
         set it to a thread's label to reach that thread. Run \
         agents__list with `all_projects: true` for a label in any \
         project, or `project` for one; a thread is addressed by its \
         slot. \
         \
         Every message is the same kind of thing, including a reply: to \
         answer an agent that sent you one, address it by its own slot \
         the way you would address anyone else. The target sees the \
         message as a new user turn and may message you back, or simply \
         continue its own work. \
         \
         Use this instead of mutating another project's files directly \
         whenever the user asks you to notify or hand off work to another \
         project - e.g. \"let the gateway backend know the rewriter \
         cleanup landed\", \"ask forge to pick this up next \
         session\". Reading another project's files for your own context \
         is still allowed; only state changes and hand-offs go through \
         this tool. \
         \
         A work package handed to another project lands on that \
         project's board: the orchestrator that accepts it builds the epic and \
         its phase rows at acceptance, unprompted, before dispatching any \
         of it. Expect that of a package you send, and do the same for \
         one you accept. \
         \
         A request addressed to another project's own agent is delivered \
         to that project's agent, spawning it first if it was sleeping, \
         so expect extra latency on the first message to a sleeping \
         project. A request addressed to a thread reaches it only while \
         that thread is live; if the label is gone the call fails \
         immediately and names the label. \
         \
         A `sent` status means the queue ACCEPTED the message, not that \
         the target read it - a target that is alive but wedged still \
         returns sent, so confirm real work happened by an answer or an \
         observable artifact rather than by the ack. For a thread (in \
         your project or another) and for your own project's agent, a \
         message that reached no session is an error naming what \
         happened, never a `sent`, and a target mid-turn is not \
         interrupted: the message is held and delivered the moment its \
         turn ends, so it arrives as a turn of its own rather than an \
         aside inside the work in flight. A message to another project's \
         own agent goes through the peer path, which reports `sent` once \
         the dispatch was issued and does not hold a mid-turn arrival. \
         \
         A message the target has not read yet can also die with its \
         session: a forge restart or a resume onto a new session id \
         drops it, and nothing errors. \
         \
         Keep a message short: a long message - a findings list or a spec - \
         can arrive silently truncated mid-sentence while the send still \
         reports `sent`. For a long payload, write the full text to a \
         uniquely named file on a path the recipient can read that outlives \
         your worktree - for example `/tmp/<task>-<name>-<timestamp>.md` \
         - and send its path with the key items inline, asking the recipient \
         to confirm what arrived. \
         \
         When the message you are about to send asserts that work is \
         done, reviewed, or verified, or hands over a pick where two or \
         more options you have enumerated survive your own reasoning and \
         nothing outside you decides between them (a routing call with \
         several plausible owners and no evidence separating them is \
         exactly that case), and the `systemone__*` tools are in your \
         list, make one call on the claim or the pick first: put the \
         claim and its evidence in `state` for a claim check, or the \
         options you have already enumerated in `criteria` for a choice. \
         A decisive answer is permission to send it plainly."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "org": {
                    "type": "string",
                    "description": "Org the target project belongs to. Case-sensitive; call agents__list with `all_projects: true` to see every configured org and project.",
                },
                "project": {
                    "type": "string",
                    "description": "Project name of the target. Case-sensitive. Your own project's name addresses a seat in your own project; another project appears in agents__list only with `all_projects: true`.",
                },
                "label": {
                    "type": "string",
                    "description": "Optional. Which seat inside the project: a thread's label, or 'orchestrator' for the project's own agent. Omit for the project's own agent. Case-sensitive; if several threads share a label, the latest-spawned receives the message.",
                },
                "message": {
                    "type": "string",
                    "description": "The message body. Rendered as a new user turn in the target's chat, so write it as you would address the target directly. Keep it short: a long message can arrive silently truncated while the send reports `sent` - write the full text to a uniquely named file on a path the recipient can read that outlives your worktree (for example `/tmp/<task>-<name>-<timestamp>.md`) and send the path with the key items inline, asking the recipient to confirm what arrived.",
                },
            },
            "required": ["org", "project", "message"],
            "additionalProperties": false,
        })
    }

    async fn call(&self, input: ToolInput) -> ToolOutput {
        let args: SendMessageArgs = match serde_json::from_value(input.value) {
            Ok(a) => a,
            Err(err) => return tool_error(format!("invalid arguments: {err}")),
        };
        let known = self.dispatcher.peers().list_peers();
        let target = match args.target.resolve(&known) {
            Ok(target) => target,
            Err(message) => return tool_error(message),
        };

        let id = MessageId::mint();
        let (sender_name, sender_org) = sender_identity(&self.slot);
        let wrapped = WrappedPrompt {
            id: id.clone(),
            kind: WrappedKind::Message,
            sender_name,
            sender_org,
            body: args.message,
        };
        match self.dispatcher.deliver(&self.slot, &target, wrapped).await {
            Ok(()) => json_output(&serde_json::json!({
                "status": "sent",
                "id": id.as_str(),
                "to": slot_json(&SessionSlot::new(
                    target.org(),
                    target.project(),
                    target.label(),
                )),
            })),
            Err(message) => tool_error(message),
        }
    }
}

/// Attach the four orchestrator-only verbs to an existing
/// [`McpServerBuilder`](forge_sdk::mcp::server::McpServerBuilder).
/// Each acts on the caller's own project, so a thread has no project to
/// act on and is not offered the surface.
pub(crate) fn add_orchestrator_tools(
    builder: forge_sdk::mcp::server::McpServerBuilder,
    facade: Arc<dyn ThreadFacade>,
    slot: SessionSlot,
) -> forge_sdk::mcp::server::McpServerBuilder {
    let spawn = Spawn { facade: facade.clone(), slot: slot.clone() };
    let capacity = Capacity { facade: facade.clone(), slot: slot.clone() };
    let despawn = Despawn { facade: facade.clone(), slot: slot.clone() };
    let update = Update { facade, slot };
    builder.tool(spawn).tool(capacity).tool(despawn).tool(update)
}

fn format_spawn_error(err: &ThreadSpawnError) -> String {
    err.message()
}

fn format_despawn_error(err: &ThreadDespawnError) -> String {
    match err {
        ThreadDespawnError::NotOrchestratorCaller => {
            "agents__despawn is orchestrator-only; this session is a thread. Only the project orchestrator may despawn threads.".to_owned()
        }
        ThreadDespawnError::EmptyLabel => "label must be non-empty after trim".to_owned(),
        ThreadDespawnError::UnknownCallerProject => {
            "could not resolve caller to a known project (forge bug)".to_owned()
        }
        ThreadDespawnError::UnknownLabel { label, project_key } => format!(
            "no live thread with label '{label}' in project '{project_key}'. Call agents__list for your project's live threads."
        ),
        ThreadDespawnError::DispatchFailed { message } => {
            format!("thread despawn failed: {message}")
        }
    }
}

fn format_update_error(err: &ThreadUpdateError) -> String {
    match err {
        ThreadUpdateError::UnknownCallerProject => {
            "could not resolve caller to a known project (forge bug)".to_owned()
        }
        ThreadUpdateError::NoSuchThread { label, project_key } => format!(
            "no dynamic thread '{label}' in project '{project_key}'. agents__update revises a \
             thread created by agents__spawn, so if you meant to create one, spawn it first."
        ),
        ThreadUpdateError::StoreFailed { message } => format!("thread update failed: {message}"),
    }
}

/// `agents__spawn` - orchestrator-only. Allocates a new session in the caller's
/// project, threading `charter` through the new session's system-prompt
/// addendum, then returns the assigned `session_id` and `tag`
/// (`forge:thread:<label>`).
pub(crate) struct Spawn {
    pub(crate) facade: Arc<dyn ThreadFacade>,
    pub(crate) slot: SessionSlot,
}

fn default_true() -> bool {
    true
}

#[derive(serde::Deserialize)]
struct SpawnArgs {
    label: String,
    charter: String,
    #[serde(default)]
    kick: Option<String>,
    #[serde(default)]
    resume_kick: Option<String>,
    /// A thread keeps `AskUserQuestion` unless the caller says otherwise:
    /// the user talks to threads directly for their own work, so the
    /// denied-by-default surface is the exception now.
    #[serde(default = "default_true")]
    interactive: bool,
    #[serde(default)]
    resume_session: bool,
    #[serde(default)]
    mcp_families: Option<Vec<String>>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    engine: Option<String>,
}

/// Validate and canonicalise a spawn or update `mcp_families` argument:
/// names in wire order, de-duplicated; an empty list resolves to `None`
/// (every family) for a spawn.
fn canonical_spawn_families(names: Option<&[String]>) -> Result<Option<Vec<String>>, String> {
    match names {
        Some(names) => crate::mcp::canonical_mcp_families(names),
        None => Ok(None),
    }
}

#[async_trait::async_trait]
impl Tool for Spawn {
    fn name(&self) -> &'static str {
        "agents__spawn"
    }

    fn description(&self) -> &'static str {
        "Open a new thread session inside YOUR project (orchestrator-only). \
         The thread is a full forge session - its own engine subprocess, \
         own chat view, own permissions - addressable from your session \
         by its label, via agents__send_message with your own \
         org and project. `charter` is the thread's mission, threaded \
         into the new session's system prompt, and defines what that \
         thread is. NAME THE STAGE SKILL AND THE SLICES IN THE CHARTER. \
         The charter must name the stage skill the thread invokes before \
         its work - `forge-thread` for a cut's whole chain, `forge-build` \
         for a build-only thread, `forge-review` for a review-only thread \
         (the long-lived reviewer) - and, for a thread that builds, the \
         expected file-disjoint build slices, or the named reason the build \
         cannot be split. A live-mutation thread has no cut: its charter \
         names the operation, its target, the evidence it hands back and the \
         approval the change needs, instead of a stage skill. It must also \
         require the \
         thread's report to carry its dispatch list: one line per \
         subagent with its `subagent_type` and what it did, and the reason \
         for any slice that stayed inline. A charter that names none \
         of these leaves the thread's shape to the always-on block, which is \
         not the shape you meant. INTAKE FIRST: classify the ask with \
         `forge-router`, run `forge-orchestrate` for the intake and write \
         the brief - the ask in one paragraph, \
         the acceptance criteria, the scope boundary, the non-goals and the \
         project's constraints; the brief carries no design decisions and \
         no code, because the orchestrator does not decide the design. NAME \
         THE WHOLE CHAIN, SKILL PER STAGE: the charter names `forge-thread` \
         as the cut's stage skill and repeats the chain it runs: a feature \
         or behaviour change \
         runs `forge-brainstorming` (grill the user: concrete options, \
         recommendations, edge cases, UX) -> `forge-spec` (numbered \
         acceptance criteria, the check that proves each, non-goals) -> \
         `forge-writing-plans` -> `forge-plan-audit` -> the user approves the thread's implementation plan IN THE THREAD \
         -> `forge-build` (TDD where a test earns its place, file-disjoint subagents, targeted checks, \
         GPG commits) -> `forge-review` (fresh adversarial lenses + judge) \
         -> the reviewed head handed back. A bugfix runs the same chain: \
         the reproduction is the brainstorm input and the failing test is \
         the spec's first criterion; a report or research cut names its \
         researcher or sweep up front (`forge-source-researcher` for \
         source research, a sweep skill such as `forge-board-sweep` for a \
         sweep), with the deliverable and its acceptance stated first; a \
         live-mutation thread's charter names the operation, target, \
         evidence and approval. A cut's charter that omits a stage its track runs \
         is invalid - the thread's hand-over names the skills it ran, one \
         line per stage, and names any stage it skipped, and a skipped stage \
         is a finding, not a shortcut. When a decision was made in your chat, \
         carry that record as the brainstorm input and still require the \
         spec, the plan and the user's approval before any code. On a cut's own work, \
         your only acts are intake, the brief, dispatch, \
         answering and unblocking, the anchor at the reviewed head, merge \
         preparation and putting deferred items to the user - `forge-anchor` for the \
         anchor and `forge-land` for the land: the thread owns the design \
         and the code, and you never code, \
         never decide the design, never test. A reviewable spec, plan, report or \
         design a THREAD writes lives under the project documents directory the \
         system prompt names: the THREAD writes it at its absolute path under \
         that directory as `<kind>/YYYY-MM-DD-<slug>.html` and hands it off \
         itself with `documents__hand_off` `reviewable: true` using the path \
         relative to that directory (the hand-off resolves cwd first, then the \
         project documents directory) and `reason`: what the person should do \
         with it; a document under a configured `document_roots` \
         entry is equally accepted; where a project wants an extra root, add it \
         to the project's `document_roots` through the settings tools; you \
         present a thread's document only when the thread \
         genuinely cannot reach the documents directory - 'the file is in my \
         worktree' is not that case. \
         PROVIDE `kick` TO START THE \
         THREAD \
         IMMEDIATELY: \
         the kick is delivered as the thread's first user-turn the moment \
         it connects, so it begins working at once. WITHOUT a kick the \
         thread sits idle until you send it an agents__send_message - a \
         'begin now' line in the charter does NOT run on its own, so pass \
         `kick` for any ad-hoc spawn you want to start now. Returns the \
         thread's \
         session_id and tag (`forge:thread:<label>`), whether the session \
         was resumed or started fresh, the thread's own row (the same \
         shape agents__list draws for it), and the worktree it landed in \
         when the project is a git repo. A spawned thread is \
         DURABLE: it survives forge restarts and is automatically \
         re-spawned, resuming where it left off. A thread that was \
         working when forge stopped - a turn in flight, a prompt queued for the CLI, \
         or background work (subagents or background bash) - is told to \
         continue; one that was idle is resumed parked, with nothing \
         delivered, so a job you did not want restarted does not restart \
         itself. It \
         comes back this way until you explicitly despawn it with \
         agents__despawn (or close its row in the Projects pane). A thread whose worktree has gone is not re-spawned \
         automatically - its resume would have nowhere to start - so it \
         stops being offered until the worktree is back; passing \
         `resume_session` recreates that worktree and brings it back. \
         A spawn without `resume_session` after a despawn that kept `worktree-<label>` (the \
         `branch_cleanup_warning` `agents__despawn` returned names the old \
         tip when it kept commits reachable from no other ref; when it names \
         none, read it from \
         `git reflog show worktree-<label>`) recreates the worktree and RESETS that branch to the base the \
         engine cuts from (`origin/<current-branch>` when it resolves, else \
         local HEAD), dropping the thread's unlanded commits from \
         the ref. Spawn without a `kick` (the thread waits), then before the \
         new session commits check `git -C <worktree> log --oneline -1` - \
         `<worktree>` is the path the spawn returns - against the old tip, and \
         restore with `git -C <worktree> reset --hard <old-tip>` while the \
         branch sits at that base tip; never run it over the new \
         session's own commits. Then send the kick naming the old tip so the \
         thread knows which commit it continues from. \
         DESPAWNED A THREAD WHOSE CONTEXT YOU STILL WANT? Re-spawn \
         the same label with `resume_session` set and restate its `cwd` \
         and `engine` - `agents__list` does not show a thread's `cwd` or \
         `engine`, so take both from the handoff note the session that handed \
         you this work wrote, if any, otherwise from the spawn request that \
         created the thread: \
         it resumes the label's most recent prior session instead of starting \
         fresh. When the \
         label has no prior session a fresh one starts and the response \
         says which session it landed on. A row naming a session with no \
         transcript on disk (the thread died before connecting or never ran a \
         turn) cannot be resumed: the call fails and tells you to spawn \
         without `resume_session`; that starts a fresh session under the \
         label - restate its `cwd` and `engine` from the handoff note the \
         session that handed you this work wrote, if any, otherwise from the \
         spawn request that created the thread. \
         PASS `resume_kick` FOR A LONG-LIVED THREAD whose restart \
         needs specific steps - re-read a file, catch up a queue, check \
         what was mid-run - rather than that generic continue; it \
         replaces the restart note for a thread that was working when \
         forge stopped. \
         Omit it and the generic note is what a working thread gets; \
         a thread that was idle resumes with neither on an automatic \
         restart. `interactive` \
         defaults to true; a thread talks to the user for its own work. \
         Pass false only for a thread that never talks to the user - a \
         pure sweep or measurement - and say why. A thread with \
         `interactive: false` has no `AskUserQuestion`; a thread with it \
         keeps the direct channel. Give the thread the \
         whole cut to land. A work cut - one feature, one issue, one fix \
         - lands whole: one branch, one review, one look, one merge. \
         Never slice it into pieces that land one after another, and \
         never show or merge an intermediate step on the way. The look \
         is the one that cut is owed: a feature waits for the user's own \
         look before merge; a fix merges after the review loop as usual. \
         So spawn one per distinct piece of work, and despawn only once the \
         purpose you spawned it for is finished (or the user ends it, or the \
         cut closes; a refused or abandoned cut releases its thread even while \
         a PR from it is open): for a cut, its purpose includes every PR it \
         produced - the project PR in its own repository that carries the \
         reviewed head and any PR in another repository it opened or submitted \
         (an upstream or third-party PR) - merged or closed. Completing its row \
         or merging its project PR is not the purpose finishing, and a live \
         thread with an unfinished purpose is not a despawn candidate whether \
         or not it holds a row: the thread itself holds a row it owns on a \
         `tasks__wait` `kind: resource` wait naming that open PR in `detail`, \
         or stays live without a row. The thread lives until that purpose is \
         finished, or the cut closes; for a cut not yet pushed in a project \
         with no override, the push itself waits on the user's word, and a \
         refusal closes the cut; for a PR already in hand under no override, \
         the user's word gates the merge; a refusal closes the cut. For a \
         long-running thread - a loop, watcher, steward or long-lived reviewer \
         - the purpose ends only when the user ends it or says it is no longer \
         wanted. A thread whose output is not a PR - a written report, an \
         answered question or a finished sweep - and that is not a \
         long-running thread, with no cut that has an open PR, has no merge to \
         wait for and has finished its purpose at hand-over. \
         A forgotten thread keeps \
         coming back on every restart. At most one live thread per \
         label - if one already exists, this errors and you should \
         message it with agents__send_message instead of spawning \
         again. A git thread's worktree is shared across every project of \
         one repository, not scoped to your project: one label maps to one \
         `worktree-<label>` branch and one directory, so another project's \
         thread under the same repository holding that label (even one that \
         has crashed - its row is closed before its tree is reused), or a \
         directory that is a declared project's own checkout, refuses this \
         spawn. The label 'orchestrator' is reserved (it addresses a project's \
         own agent) and rejected here. Use agents__list to see your \
         project's current thread pool. `mcp_families` selects which \
         MCP families this thread gets: the families the argument lists \
         are granted, and `review` is always on in addition (the \
         agents__* verbs are always on and cannot be listed). \
         Omit it, or pass an empty list, and the \
         thread gets every family on a fresh spawn. Pass a list and it gets \
         those plus `review`; each withheld family is named in the thread's own prompt \
         so it knows what it does not have - a thread without systemone \
         is told to route decisions to you. The choice is stored on the \
         thread and survives restarts; revise it with agents__update. On \
         a resume or re-spawn that states no `mcp_families`, the \
         thread's stored selection applies; stating one then revises \
         it. `cwd` - WHICH TREE THE THREAD RUNS IN. A thread's git \
         worktree is created in the repository `cwd` names. Omit `cwd` \
         for a thread whose work belongs to YOUR project: it runs in \
         your project's own repo, which is the default and the right \
         choice for almost every spawn. Pass `cwd` when the thread's \
         work belongs to a DIFFERENT repository - a port repo, a \
         sibling checkout, another tree your project does not own - \
         and pass that repo's root: an absolute or `~`-prefixed path; \
         a subdirectory resolves to its repo root. A port thread \
         spawned without `cwd` lands in your project's worktree and \
         edits the wrong tree, so when the thread's branch belongs in \
         another repo, `cwd` is required. A path inside a project \
         declared in forge.toml is refused when it is your own or \
         another project's: another project is driven by its own \
         agent, so message it instead; for your own project, omit \
         `cwd`. The resolved root is recorded on the \
         thread's row, so a resume of a thread whose row still exists \
         lands back in it; a despawn deletes that row, so state the \
         tree again when the spawn named one. While the row exists \
         a DIFFERENT tree on a `resume_session` is refused - move a \
         thread between trees by despawning and spawning fresh. PICK \
         THE ENGINE FOR THIS ONE \
         THREAD WITH `engine`: `cli` runs the `claude` CLI, and `forge` \
         runs the certified `claude-headless` port (it must be \
         installed on PATH). The built-in engine is `forge`. A stated \
         value beats the project's `engine` in forge.toml, which beats \
         its org's, and omitting the argument falls through to them on a \
         fresh spawn; a resume of a thread whose \
         row records an engine takes that instead. The choice is stored \
         on the thread, so its \
         restart and heal, and a `resume_session` while its row still \
         exists, come back on the same engine even if the project's key \
         changes meanwhile; a resume that states one revises it. A despawn \
         deletes that row, so a spawn after a despawn states the engine \
         again or takes the project's key. A machine with no \
         `claude-headless` fails a spawn on the port - the omitted \
         default included - with an error naming what chose it, never \
         falling back to `claude`. This tool errors if \
         called \
         from a thread session; only the project orchestrator may spawn."
    }

    fn input_schema(&self) -> serde_json::Value {
        let families: Vec<&str> =
            crate::mcp::McpFamily::ALL.iter().map(|family| family.as_str()).collect();
        let engines: Vec<&str> =
            forge_agent::client::Engine::ALL.iter().map(|engine| engine.as_stored()).collect();
        serde_json::json!({
            "type": "object",
            "properties": {
                "label": {
                    "type": "string",
                    "description": "Identifier you will use to address this thread later, as the `label` of an agents__send_message target. Non-empty after trim. At most one live thread per label - reusing a label with a live thread is rejected.",
                },
                "charter": {
                    "type": "string",
                    "description": "The thread's mission, threaded into the new session's system prompt. This is what defines the thread, so say what it is responsible for and how it should work. It must name the stage skill the thread invokes before its work (`forge-thread` for a cut's whole chain, `forge-build` for a build-only thread, and `forge-review` for a review-only thread, which is the long-lived reviewer) - a live-mutation thread has no cut, so its charter names the operation, its target, the evidence to hand back and the approval the change needs instead - for a thread that builds, the expected file-disjoint build slices or the named reason the build cannot be split, and the requirement that the thread's report carry its dispatch list: one line per subagent with its `subagent_type` and what it did, and the reason for any slice that stayed inline. INTAKE FIRST: classify the ask with \
                    `forge-router`, run `forge-orchestrate` for the intake and write \
                    the brief - the ask in one paragraph, \
                    the acceptance criteria, the scope boundary, the non-goals and the \
                    project's constraints; the brief carries no design decisions and \
                    no code, because the orchestrator does not decide the design. NAME \
                    THE WHOLE CHAIN, SKILL PER STAGE: the charter names `forge-thread` \
                    as the cut's stage skill and repeats the chain it runs: a feature \
                    or behaviour change \
                    runs `forge-brainstorming` (grill the user: concrete options, \
                    recommendations, edge cases, UX) -> `forge-spec` (numbered \
                    acceptance criteria, the check that proves each, non-goals) -> \
                    `forge-writing-plans` -> `forge-plan-audit` -> the user approves the thread's implementation plan IN THE THREAD \
                    -> `forge-build` (TDD where a test earns its place, file-disjoint subagents, targeted checks, \
                    GPG commits) -> `forge-review` (fresh adversarial lenses + judge) \
                    -> the reviewed head handed back. A bugfix runs the same chain: \
                    the reproduction is the brainstorm input and the failing test is \
                    the spec's first criterion; a report or research cut names its \
                    researcher or sweep up front (`forge-source-researcher` for \
                    source research, a sweep skill such as `forge-board-sweep` for a \
                    sweep), with the deliverable and its acceptance stated first; a \
                    live-mutation thread's charter names the operation, target, \
                    evidence and approval. A cut's charter that omits a stage its track runs \
                    is invalid - the thread's hand-over names the skills it ran, one \
                    line per stage, and names any stage it skipped, and a skipped stage \
                    is a finding, not a shortcut. When a decision was made in your chat, \
                    carry that record as the brainstorm input and still require the \
                    spec, the plan and the user's approval before any code. On a cut's own work, \
                    your only acts are intake, the brief, dispatch, \
                    answering and unblocking, the anchor at the reviewed head, merge \
                    preparation and putting deferred items to the user - `forge-anchor` for the \
                    anchor and `forge-land` for the land: the thread owns the design \
         and the code, and you never code, \
                    never decide the design, never test. A reviewable spec, plan, report \
                    or design a THREAD writes lives under the project documents directory \
                    the system prompt names: the THREAD writes it at its absolute path \
                    under that directory as `<kind>/YYYY-MM-DD-<slug>.html` and hands it \
                    off itself with `documents__hand_off` `reviewable: true` using the path \
                    relative to that directory (the hand-off resolves cwd first, then the \
                    project documents directory) and `reason`: what the person should do \
                    with it; a document under a configured `document_roots` entry \
                    is equally accepted; where a project wants an extra root, add it to the \
                    project's `document_roots` through the settings tools; you present a \
                    thread's document only when the thread genuinely cannot \
                    reach the documents directory - 'the file is in my worktree' is not that \
                    case. \
                    Non-empty after trim.",
                },
                "kick": {
                    "type": "string",
                    "description": "Optional first-turn message delivered to the thread the moment it connects, so it STARTS WORKING IMMEDIATELY (equivalent to sending an agents__send_message right after spawn). STRONGLY RECOMMENDED for ad-hoc spawns: WITHOUT a kick the thread sits idle until you send it an agents__send_message - a 'begin now' line in the charter does NOT run on its own. Omit only when you intend to drive the thread yourself with a later agents__send_message.",
                },
                "resume_kick": {
                    "type": "string",
                    "description": "Optional re-orient message delivered when this thread is RESUMED while it was working - a forge restart, or a heal after a death that found it with a turn in flight, a prompt queued for the CLI, or background work - in place of the generic 'continue where you left off' note. A thread that was idle resumes with nothing delivered. An explicit `/resume` or `/new` of a seat whose task has exited delivers the stored kick, whatever the row's recorded turn state. For a LONG-LIVED thread whose restart needs specific steps - re-read a file, catch up a queue, check whether something was mid-run before re-running it - rather than a generic continue. Stored at spawn rather than delivered now - kept on the thread's durable row and re-delivered on every interrupted respawn, and it never expires, so write it evergreen: a dated or one-time instruction ('do X, then we are done') becomes a delivery loop. The first turn of a fresh spawn is `kick`. Non-empty after trim when provided - to keep the generic restart note, OMIT the argument rather than passing an empty string, which is rejected.",
                },
                "interactive": {
                    "type": "boolean",
                    "description": "Optional. Defaults to true. A thread talks to the user for its own work; pass false only for a thread that never talks to the user - a pure sweep or measurement - and say why. A thread with `interactive: false` has no `AskUserQuestion`; a thread with it keeps the direct channel. This is fixed at spawn - changing it means despawning the thread and spawning it again.",
                },
                "resume_session": {
                    "type": "boolean",
                    "description": "Set true to RESUME this label's most recent prior session instead of starting fresh, so the old conversation arrives as history and the thread continues where it left off. The natural move after despawning a thread whose context you still want: re-spawn the same label with this set and restate its `cwd` and `engine`; `agents__list` does not show a thread's `cwd` or `engine`, so take both from the handoff note the session that handed you this work wrote, if any, otherwise from the spawn request that created the thread. The session is resolved from what the label is registered under, or from its own transcripts by thread tag once that is gone; if the label has no prior session at all (no row and no tagged transcript), a fresh one starts and the response says which happened. A row that names a session with no transcript on disk (a spawn that failed before connecting, or a thread that never ran a turn) cannot be resumed: the call fails and says to spawn without `resume_session` - restate its `cwd` and `engine` from the handoff note the session that handed you this work wrote, if any, otherwise from the spawn request that created the thread. A live thread on the same label is still rejected; despawn or close it first. A git thread's worktree is recreated if despawn removed it, so the resumed session lands back in its run directory when the row still exists, when the resume states the same tree again with `cwd`, or when the thread was spawned without `cwd` and so always ran in the caller's project; only a thread spawned with a `cwd` starts fresh after a despawn that does not restate it, in the caller's project where its old conversation is not found.",
                },
                "mcp_families": {
                    "type": "array",
                    "items": { "type": "string", "enum": families },
                    "description": "The MCP families this thread gets: the families the argument lists are granted. Omit or pass an empty list for every family on a fresh spawn; a resume adopts the stored selection. `agents__*` is always on and cannot be listed. `review` is always on for every thread and cannot be withheld; listing it is accepted but redundant. Each withheld family is named in the thread's own prompt. What each gives the thread: `review` - read and answer reviews filed on its branch or under a document it handed off; always on, so an orchestrator never withholds it. `cron` - schedule and manage durable work of its own; give it to any thread that needs a recurring or deferred task. `tasks` - claim, file and update rows on the project board; give it to any thread whose work is on the board. `gotify` - subscribe to and read Gotify notifications; give it to any thread that acts on them. `slack` - read Slack, subscribe, and post through held approval; give it to any thread that works in Slack. `systemone` - put a yes/no, a choice or a score to the decision model; give it to any thread that weighs decisions itself. `voice` - speak one utterance aloud to the person listening to this seat; give it to any thread whose replies someone should hear. `vault` - read and change credentials in the Vaultwarden vault, every call held for approval; give it to any thread that needs its own credentials.",
                },
                "cwd": {
                    "type": "string",
                    "description": "Optional. The repository tree the thread runs in. Omit it for a thread whose work belongs to YOUR project - it runs in your project's own repo, the default. Pass it when the thread's work belongs to a DIFFERENT repository (a port repo, a sibling checkout): pass that repo's root, absolute or `~`-prefixed; a bare relative path is refused and a subdirectory resolves to its repo root. A port thread spawned without `cwd` runs in your project's tree and edits the wrong repo. A path inside a project declared in forge.toml is refused when it is your own or another project's: another project is driven by its own agent, so message it instead; for your own project, omit `cwd`. Recorded on the thread's row, so a resume of a thread whose row still exists lands back in the same tree; while the row exists a DIFFERENT tree on a `resume_session` is refused - move a thread between trees by despawning and spawning fresh. A despawn deletes the row and a fresh spawn over an existing row does not adopt the row's recorded tree: state `cwd` again whenever a new spawn of a thread whose spawn named one runs (after a despawn, or on the fresh-spawn recovery after a failed spawn); `agents__list` does not show a thread's `cwd` or `engine`, so take both from the handoff note the session that handed you this work wrote, if any, otherwise from the spawn request that created the thread.",
                },
                "engine": {
                    "type": "string",
                    "enum": engines,
                    "description": "Optional engine for THIS thread only. `cli` is the `claude` CLI; `forge` is the certified `claude-headless` port, which must be installed on PATH and is the built-in when nothing names one. Omit it and, on a fresh spawn, the project's `engine` in forge.toml applies, else its org's, else the built-in `forge`; a resume of a thread whose row records an engine takes that instead. A stated value outranks all of them, and it is recorded on the thread: its restart and heal, and a `resume_session` while its row still exists, come back on the same engine even if the project's key changes meanwhile. A resume that states one revises it; a despawn deletes the row, so a spawn after a despawn states the engine again or takes the project's key. A fresh spawn over an existing row does not adopt its recorded engine either: state it again on the fresh-spawn recovery after a failed spawn - `agents__list` does not show a thread's `cwd` or `engine`, so take both from the handoff note the session that handed you this work wrote, if any, otherwise from the spawn request that created the thread. A machine without `claude-headless` fails a spawn that names `forge` with an error naming this argument, never falling back to `claude`; the omitted default needs the port too, and fails naming the built-in.",
                },
            },
            "required": ["label", "charter"],
            "additionalProperties": false,
        })
    }

    async fn call(&self, input: ToolInput) -> ToolOutput {
        let args: SpawnArgs = match serde_json::from_value(input.value) {
            Ok(a) => a,
            Err(err) => return tool_error(format!("invalid arguments: {err}")),
        };

        // An empty one is `Some`, so it would beat the restart-note
        // fallback and dispatch a blank first turn on every resume - the
        // same contract agents__update holds this arg to.
        if args.resume_kick.as_ref().is_some_and(|text| text.trim_end().is_empty()) {
            return tool_error("resume_kick must be non-empty after trim when provided".to_owned());
        }
        let mcp_families = match canonical_spawn_families(args.mcp_families.as_deref()) {
            Ok(families) => families,
            Err(message) => return tool_error(message),
        };
        // A value outside the two engines is refused here, by name: a
        // typo must never quietly fall through to the project's key, which
        // is the one thing the argument exists to override.
        let engine = match args.engine.as_deref() {
            None => None,
            Some(value) => match forge_agent::client::Engine::from_stored(value) {
                Some(engine) => Some(engine),
                None => {
                    return tool_error(format!(
                        "engine must be one of {}; got '{value}'. Omit it to leave the choice \
                         to the thread's record on a resume, or to the project's `engine` key \
                         (else its org's) on a fresh spawn.",
                        forge_agent::client::Engine::ACCEPTED,
                    ));
                }
            },
        };
        let label = args.label.clone();
        match self
            .facade
            .spawn_thread(
                &self.slot,
                args.label,
                args.charter,
                args.kick,
                args.resume_kick,
                args.interactive,
                args.resume_session,
                mcp_families,
                args.cwd,
                engine,
            )
            .await
        {
            Ok(reply) => {
                let resumed = reply.session_choice == SessionChoice::Resumed;
                let mut body = serde_json::json!({
                    "session_id": reply.session_id,
                    "tag": reply.tag,
                    "resumed": resumed,
                    "session_choice": reply.session_choice,
                });
                if let Some(families) = &reply.mcp_families {
                    body["mcp_families"] = serde_json::json!(families);
                }
                if let Some(worktree) = &reply.worktree {
                    body["worktree"] = serde_json::Value::String(worktree.clone());
                }
                // The row `agents__list` draws for this thread, so a caller
                // reads the spawn's own record rather than making a second
                // call to learn the same fields. A row the registry has not
                // landed yet is simply absent.
                //
                // Matched by the session id the reply carries, not by the
                // label alone: a Failed row is deliberately kept under its
                // label so a re-spawn can recover, so a label lookup lands
                // on the PREVIOUS occupant in exactly the failure-then-recover
                // flow an orchestrator is most likely reading - stale status and a
                // dead session id beside the fresh one above it.
                if let Some(status) =
                    self.facade.list_threads(&self.slot).into_iter().find(|thread| {
                        thread.label == label && thread.session_id == reply.session_id
                    })
                    && let Ok(thread) = row(&status.slot, &status)
                {
                    body["worker"] = thread;
                }
                if let Some(account) = &reply.rate_limited_account {
                    body["notice"] = serde_json::Value::String(format!(
                        "assigned account '{account}' is currently rate-limited or bailed. The thread spawns anyway but may hit a 429 right away; free up an account or wait for a reset."
                    ));
                }
                if let Some(warning) = &reply.durability_warning {
                    body["durability_warning"] = serde_json::Value::String(warning.clone());
                }
                json_output(&body)
            }
            Err(err) => tool_error(format_spawn_error(&err)),
        }
    }
}

/// `agents__despawn` - orchestrator-only. Closes a thread by label and cleans
/// up its git worktree. A clean worktree is removed; a dirty one
/// (uncommitted/untracked or unpushed commits) blocks the despawn
/// unless `force`.
pub(crate) struct Despawn {
    pub(crate) facade: Arc<dyn ThreadFacade>,
    pub(crate) slot: SessionSlot,
}

#[derive(serde::Deserialize)]
struct DespawnArgs {
    label: String,
    #[serde(default)]
    force: Option<bool>,
}

#[async_trait::async_trait]
impl Tool for Despawn {
    fn name(&self) -> &'static str {
        "agents__despawn"
    }

    fn description(&self) -> &'static str {
        "Despawn (close + clean up) a thread in YOUR project by label \
         (orchestrator-only). Kills the thread's engine subprocess, removes it \
         from agents__list, AND cleans up its git worktree. A CLEAN \
         worktree is removed as \
         part of the despawn; a DIRTY one (uncommitted/untracked changes \
         or unpushed commits) BLOCKS the despawn and returns a reason - \
         clean it up (commit what is in flight, push only a reviewed SHA \
         under the project's push policy, or reset) and retry, or pass \
         force=true. An abandoned cut that ends before its push takes the \
         force teardown: the worktree is removed and its unique commits \
         are kept and named in the branch_cleanup_warning, so nothing \
         reaches origin. force=true tears down and discards the \
         worktree's uncommitted/untracked changes. force does NOT \
         override a worktree shared with another project: because a \
         repository's threads share one `<main>/.claude/worktrees/<label>` \
         and one branch, a directory that is another project's checkout or \
         another project's thread's tree refuses the despawn outright, \
         whatever that thread's state. Never prune a thread's worktree by \
         hand to reclaim disk - reclaim is the despawn's, and a tree \
         removed mid-cut loses its branch. Nothing is \
         ever silently discarded. The worktree-<label> branch claude \
         created for the thread is deleted alongside the worktree, but \
         only when every commit on it is reachable from some other ref - \
         another branch, a tag, a remote-tracking ref, or a worktree's \
         HEAD, so a branch \
         you already pushed still counts as reapable. One carrying \
         commits that exist nowhere else is left alone and named in a \
         branch_cleanup_warning. \
         A later fresh spawn of that label recreates the worktree and resets \
         `worktree-<label>` to the base the engine cuts from \
         (`origin/<current-branch>` when it resolves, else local HEAD), so the \
         kept-branch reset and check \
         in `agents__spawn` apply: spawn without a `kick`, \
         check `git -C <worktree> log --oneline -1` against the old tip - the \
         tip this warning named when it kept commits reachable from no other \
         ref, else read it from \
         `git reflog show worktree-<label>`, restore the branch with `git -C <worktree> reset \
         --hard <old-tip>` while it sits at that base tip (never over \
         the new session's own commits), and name the old tip in the kick \
         you send after. \
         Returns {status:\"despawned\"} (with an \
         optional worktree_cleanup_warning when the worktree removal \
         itself failed, and an optional branch_cleanup_warning when the \
         branch was kept) or {status:\"blocked\", reason}. This is how you \
         PERMANENTLY remove a durable thread: a spawned thread otherwise \
         survives forge restarts and re-spawns automatically, so despawn \
         is what makes it stop coming back. The despawn deletes the \
         thread's crons and its Gotify and Slack subscriptions, so they \
         stop firing and do not reload; a forge restart keeps them. \
         Closing a live thread's row in the Projects pane deletes them too \
         and removes the thread; closing a failed thread's row keeps them \
         and keeps the row. Despawn only once the purpose you spawned it for is \
         finished (or the user ends it, or the cut closes; a refused or \
         abandoned cut releases its thread even while a PR from it is open): \
         for a cut, its purpose includes every PR it produced - the project PR \
         in its own repository and any PR in another repository it opened or \
         submitted (an upstream or third-party PR) - merged or closed, and the \
         thread lives until that purpose is finished or the cut closes; for a \
         cut not yet pushed in a project with no override, the push itself \
         waits on the user's word, and a refusal closes the cut; for a PR \
         already in hand under no override, the user's word gates the merge; a \
         refusal closes the cut. Completing its row or merging its project PR \
         is not the purpose finishing, and a live thread with an unfinished \
         purpose is not a despawn candidate whether or not it holds a row: the \
         thread itself holds a row it owns on a `tasks__wait` `kind: resource` \
         wait naming that open PR in `detail`, or stays live without a row. For \
         a long-running thread - a loop, watcher, steward or long-lived \
         reviewer - the purpose ends only when the user ends it or says it is \
         no longer wanted. A thread whose output is not a PR - a written \
         report, an answered question - and that is not a long-running thread \
         is done when it hands over if it has no cut with an open PR; a PR its \
         cut opened that is still open keeps it live until it merges or closes. \
         Errors \
         if called from \
         a thread session; only the project orchestrator may despawn."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "label": {
                    "type": "string",
                    "description": "Thread label from agents__list to close. Non-empty after trim.",
                },
                "force": {
                    "type": "boolean",
                    "description": "Tear down and discard the worktree even if it has uncommitted/untracked changes or unpushed commits. Default false: a dirty worktree blocks the despawn with a reason instead, so work is never silently discarded.",
                },
            },
            "required": ["label"],
            "additionalProperties": false,
        })
    }

    async fn call(&self, input: ToolInput) -> ToolOutput {
        let args: DespawnArgs = match serde_json::from_value(input.value) {
            Ok(a) => a,
            Err(err) => return tool_error(format!("invalid arguments: {err}")),
        };

        match self.facade.despawn_thread(&self.slot, &args.label, args.force.unwrap_or(false)).await
        {
            Ok(DespawnOutcome::Despawned { worktree_cleanup_warning, branch_cleanup_warning }) => {
                let mut body = serde_json::json!({ "status": "despawned" });
                if let Some(warning) = worktree_cleanup_warning
                    && let Some(map) = body.as_object_mut()
                {
                    map.insert(
                        "worktree_cleanup_warning".to_owned(),
                        serde_json::Value::String(warning),
                    );
                }
                if let Some(warning) = branch_cleanup_warning
                    && let Some(map) = body.as_object_mut()
                {
                    map.insert(
                        "branch_cleanup_warning".to_owned(),
                        serde_json::Value::String(warning),
                    );
                }
                json_output(&body)
            }
            Ok(DespawnOutcome::Blocked { reason }) => {
                json_output(&serde_json::json!({ "status": "blocked", "reason": reason }))
            }
            Err(err) => tool_error(format_despawn_error(&err)),
        }
    }
}

/// `agents__capacity` - orchestrator-only aggregate read of the caller's
/// project thread capacity. One JSON object rather than the per-thread
/// snapshots `agents__list` returns.
pub(crate) struct Capacity {
    pub(crate) facade: Arc<dyn ThreadFacade>,
    pub(crate) slot: SessionSlot,
}

#[async_trait::async_trait]
impl Tool for Capacity {
    fn name(&self) -> &'static str {
        "agents__capacity"
    }

    fn description(&self) -> &'static str {
        "Report the thread capacity of YOUR project (orchestrator-only): the \
         configured cap, how many slots are taken, and how many are free. \
         A thread between heal attempts still holds its slot until its heal \
         gives up. Use it before spawning to see whether a spawn would \
         hit the limit. The cap is the project's max_threads in \
         forge.toml when set, else forge's default; cap_source names \
         which. Takes no arguments."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false,
        })
    }

    async fn call(&self, _input: ToolInput) -> ToolOutput {
        let Some(capacity) = self.facade.capacity(&self.slot) else {
            return tool_error(
                "could not resolve caller to a known project (forge bug)".to_owned(),
            );
        };
        json_output(&serde_json::json!({
            "project": capacity.project,
            "cap": capacity.cap,
            "live": capacity.live,
            "available": capacity.cap.saturating_sub(capacity.live),
            "cap_source": match capacity.cap_source {
                ThreadCapSource::ProjectMaxThreads => "max_threads",
                ThreadCapSource::Default => "default",
            },
        }))
    }
}

/// `agents__update` - orchestrator-only. Revises the stored `charter`, `kick`
/// and `resume_kick` of an EXISTING thread, keyed by
/// `(project_key, label)` exactly as `agents__spawn` persisted it.
///
/// Refuses when no row exists. A row is what makes a thread re-spawn on
/// the next orchestrator connect, so creating one here would mean revising a
/// definition silently produces a thread.
pub(crate) struct Update {
    pub(crate) facade: Arc<dyn ThreadFacade>,
    pub(crate) slot: SessionSlot,
}

#[derive(serde::Deserialize)]
struct UpdateArgs {
    label: String,
    #[serde(default)]
    charter: Option<String>,
    #[serde(default)]
    kick: Option<String>,
    #[serde(default)]
    resume_kick: Option<String>,
    #[serde(default)]
    mcp_families: Option<Vec<String>>,
}

#[async_trait::async_trait]
impl Tool for Update {
    fn name(&self) -> &'static str {
        "agents__update"
    }

    fn description(&self) -> &'static str {
        "Revise a thread's stored instructions without despawning it \
         (orchestrator-only). Replaces any of `charter`, `kick`, `resume_kick` and \
         `mcp_families` on that thread's persisted record; a field you omit \
         keeps its current value, and at least one must be supplied. TAKES \
         EFFECT ON THE THREAD'S NEXT RESPAWN, NOT IMMEDIATELY - a session's \
         system prompt and tool list are fixed when the session spawns, so \
         a running thread keeps what it started with; use \
         agents__send_message to redirect it now. agents__list shows the \
         running session's spawn-time copy, not this stored record, so a \
         charter it prints can be older than what was stored; before \
         rewriting a charter that looks stale, recover the stored text from \
         the transcript that ran the update - your own session's, or an \
         earlier orchestrator session's, found by the thread's label - the `charter` \
         argument of the last `agents__update` call for that label that \
         supplied one - and edit from that, never from the list view. A charter set only at spawn has no update \
         call: the spawn's `charter` argument is then the record. \
         `mcp_families` revises which MCP families the thread gets, \
         validated exactly as agents__spawn validates it: a list replaces \
         the stored selection, and an empty list restores every family. \
         The thread must already exist: this never creates one, so spawn \
         it with agents__spawn first (which takes the same four texts). \
         Address it by the same `label` you spawned it with, as shown by \
         agents__list."
    }

    fn input_schema(&self) -> serde_json::Value {
        let families: Vec<&str> =
            crate::mcp::McpFamily::ALL.iter().map(|family| family.as_str()).collect();
        serde_json::json!({
            "type": "object",
            "properties": {
                "label": {
                    "type": "string",
                    "description": "The thread to revise, as passed to agents__spawn and listed by agents__list. Non-empty after trim. Must already exist - this never creates a thread.",
                },
                "charter": {
                    "type": "string",
                    "description": "Replacement mission text, threaded into the thread's system prompt on its next respawn. Omit to leave the stored charter unchanged. Non-empty after trim when provided.",
                },
                "kick": {
                    "type": "string",
                    "description": "Replacement first-turn message used when this thread is spawned fresh. Omit to leave the stored kick unchanged. Non-empty after trim when provided.",
                },
                "resume_kick": {
                    "type": "string",
                    "description": "Replacement re-orient message delivered when this thread is resumed while it was working - a forge restart, or a heal after a death that found it with a turn in flight, a prompt queued for the CLI, or background work - in place of the generic restart note. A thread that was idle resumes with nothing delivered. An explicit `/resume` or `/new` of a seat whose task has exited delivers the stored kick, whatever the row's recorded turn state. Kept on the thread's durable row and re-delivered on every interrupted respawn; it never expires, so write it evergreen. Omit to leave the stored value unchanged. Non-empty after trim when provided.",
                },
                "mcp_families": {
                    "type": "array",
                    "items": { "type": "string", "enum": families },
                    "description": "Replacement MCP-family selection for this thread, validated as agents__spawn validates it. Omit to leave the stored selection unchanged; pass an empty list to restore every family. Takes effect on the next respawn. The families, and what each gives a thread, are listed on agents__spawn's `mcp_families` argument; read them there before narrowing. `review` is always on for every thread and cannot be withheld; listing it is accepted but redundant.",
                },
            },
            "required": ["label"],
            "additionalProperties": false,
        })
    }

    async fn call(&self, input: ToolInput) -> ToolOutput {
        let args: UpdateArgs = match serde_json::from_value(input.value) {
            Ok(a) => a,
            Err(err) => return tool_error(format!("invalid arguments: {err}")),
        };

        let Some(caller_project) = self.facade.caller_project(&self.slot) else {
            return tool_error("agents__update: caller resolves to no known project".to_owned());
        };
        if !caller_project.is_orchestrator {
            return tool_error(
                "agents__update is orchestrator-only; this session is a thread. Threads cannot \
                 revise other threads."
                    .to_owned(),
            );
        }

        let label = args.label.trim();
        if label.is_empty() {
            return tool_error("label must be non-empty after trim".to_owned());
        }

        // Same non-empty contract the spawn path holds these texts to.
        // #685 and #686 record its known gaps; match the predicate rather
        // than inventing a stronger one here.
        let mut updated: Vec<&str> = Vec::new();
        for (name, value) in
            [("charter", &args.charter), ("kick", &args.kick), ("resume_kick", &args.resume_kick)]
        {
            if let Some(text) = value {
                if text.trim_end().is_empty() {
                    return tool_error(format!(
                        "{name} must be non-empty after trim when provided"
                    ));
                }
                updated.push(name);
            }
        }
        // A present-but-empty list is the reset (every family); anything
        // else is canonicalised like the spawn argument.
        let mcp_families = match args.mcp_families.as_deref() {
            Some([]) => Some(Vec::new()),
            Some(names) => match crate::mcp::canonical_mcp_families(names) {
                Ok(families) => families,
                Err(message) => return tool_error(message),
            },
            None => None,
        };
        if mcp_families.is_some() {
            updated.push("mcp_families");
        }
        if updated.is_empty() {
            return tool_error(
                "supply at least one of charter, kick, resume_kick or mcp_families; an update \
                 with none of them would change nothing."
                    .to_owned(),
            );
        }

        match self.facade.update_thread(
            &self.slot,
            label,
            args.charter,
            args.kick,
            args.resume_kick,
            mcp_families,
        ) {
            Ok(()) => json_output(&serde_json::json!({ "label": label, "updated": updated })),
            Err(err) => tool_error(format_update_error(&err)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProjectKey;
    use crate::mcp::agents::target::{AgentTarget, ORCHESTRATOR_LABEL};
    use crate::mcp::peers::facade::{MockWorkspaceFacade, WorkspaceFacade};
    use crate::mcp::test_support::text_of;
    use crate::mcp::threads::facade::{
        CallerProject, MockThreadFacade, ThreadCapacity, ThreadFacade,
    };
    use crate::peers::PeerLiveness;
    use crate::protocol::ThreadSpawnReply;
    use forge_primitives::{ThreadLiveness, ThreadStatus};

    struct Host {
        peers: Arc<MockWorkspaceFacade>,
        threads: Arc<MockThreadFacade>,
        dispatcher: Arc<AgentDispatcher>,
    }

    /// The orchestrator of `acme`/`core` is a caller, and so is one of its threads;
    /// `other`/`proj` runs a thread `w1`. Both callers resolve to the same
    /// project, which is what makes an orchestrator's call and a thread's call
    /// comparable.
    fn host() -> Host {
        let peers = Arc::new(MockWorkspaceFacade::new());
        // The peers mock resolves identity by the caller's label rather
        // than by its project, so the thread caller needs a project
        // named after it. The orchestrator's slot is already named `orchestrator`, which
        // is what the mock looks for.
        peers.peers.lock().extend([
            configured("acme", "core"),
            configured("other", "proj"),
            PeerStatus { name: thread_caller().label().to_owned(), ..configured("acme", "core") },
        ]);
        let facade = Arc::new(MockThreadFacade::new());
        // `core` is the key both callers resolve to, so its own pool is
        // what `list` reads; `proj` is what a cross-project target
        // resolves against.
        facade.threads.lock().insert(
            "core".to_owned(),
            vec![thread_status("acme", "core", "w1"), thread_status("acme", "core", "w2")],
        );
        facade.threads.lock().insert("proj".to_owned(), vec![thread_status("other", "proj", "w1")]);
        for (slot, is_orchestrator) in [(caller(), true), (thread_caller(), false)] {
            facade.callers.lock().insert(
                slot,
                CallerProject { project_key: ProjectKey::new("core"), is_orchestrator },
            );
        }
        let dispatcher = AgentDispatcher::new(
            Arc::clone(&peers) as Arc<dyn WorkspaceFacade>,
            Arc::clone(&facade) as Arc<dyn ThreadFacade>,
        );
        Host { peers, threads: facade, dispatcher: Arc::new(dispatcher) }
    }

    fn caller() -> SessionSlot {
        SessionSlot::orchestrator("acme", "core")
    }

    /// A thread on the orchestrator's own team. Every shared verb has to work for
    /// it as well as for the orchestrator: the whole point of the merge is that a
    /// thread's reach is the same.
    fn thread_caller() -> SessionSlot {
        SessionSlot::thread("acme", "core", "w2")
    }

    fn configured(org: &str, name: &str) -> PeerStatus {
        PeerStatus {
            name: name.to_owned(),
            org: org.to_owned(),
            path: std::path::PathBuf::from(format!("/tmp/{name}")),
            status: PeerLiveness::Running,
            spawned_at: None,
        }
    }

    fn thread_status(org: &str, project: &str, label: &str) -> ThreadStatus {
        ThreadStatus {
            label: label.to_owned(),
            charter: format!("{label}'s charter"),
            status: ThreadLiveness::Running,
            session_id: format!("{label}-session"),
            slot: SessionSlot::thread(org, project, label),
            spawned_at: std::time::SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator(org, project),
            diagnostic: None,
            heal_attempt: None,
            heal_next_at: None,
            activity: None,
        }
    }

    fn target(org: &str, project: &str, label: Option<&str>) -> AgentTarget {
        let known = [configured("acme", "core"), configured("other", "proj")];
        AgentTarget::parse(&known, org, project, label).expect("configured project")
    }

    fn fill_address(args: &mut serde_json::Value, to: &AgentTarget) {
        args["org"] = serde_json::json!(to.org());
        args["project"] = serde_json::json!(to.project());
        if to.label() != ORCHESTRATOR_LABEL {
            args["label"] = serde_json::json!(to.label());
        }
    }

    async fn call_send(host: &Host, to: AgentTarget, message: &str) -> ToolOutput {
        let tool = SendMessage { dispatcher: Arc::clone(&host.dispatcher), slot: caller() };
        let mut args = serde_json::json!({ "message": message });
        fill_address(&mut args, &to);
        tool.call(ToolInput { value: args }).await
    }

    /// `agents__handoff` is a shared verb: either kind hands its OWN seat
    /// over, and the note it carries is the brief's judgment half.
    #[tokio::test]
    async fn handoff_hands_the_callers_own_seat_over() {
        for slot in [caller(), thread_caller()] {
            let host = host();
            let tool = Handoff { dispatcher: Arc::clone(&host.dispatcher), slot: slot.clone() };
            let output = tool
                .call(ToolInput {
                    value: serde_json::json!({ "brief": "Now: the cut is half in." }),
                })
                .await;
            assert!(!output.is_error, "a handoff must not error: {:?}", output.blocks);
            assert_eq!(
                host.peers.handoff_calls.lock().as_slice(),
                &[(slot, "Now: the cut is half in.".to_owned())],
                "the caller's own seat, with the note it wrote",
            );
        }
    }

    /// **The tool's own words do not prescribe a shape the skill no longer
    /// asks for.** A heading list here tells the model to write a note shaped
    /// by a contract forge retired; the note's shape is its author's, so both
    /// strings have to say so.
    #[test]
    fn the_handoff_tool_leaves_the_notes_shape_to_its_author() {
        let host = host();
        let tool = Handoff { dispatcher: Arc::clone(&host.dispatcher), slot: caller() };
        let field = tool.input_schema()["properties"]["brief"]["description"]
            .as_str()
            .map(str::to_owned)
            .expect("the brief's own description");

        for text in [tool.description().to_owned(), field] {
            assert!(
                text.contains("in whatever shape reads best"),
                "the tool's words name no shape: {text}",
            );
            for heading in ["five headings", "Where it stood", "Pointers", "Done means"] {
                assert!(!text.contains(heading), "the tool prescribes '{heading}' again: {text}");
            }
        }
    }

    /// **The exit tool describes the brief this cut actually writes.** It is
    /// the text a session reads at the exit call, and the old one named the
    /// files, dirty list, board rows and still-running lists PART 1 no longer
    /// carries.
    #[test]
    fn the_handoff_tool_describes_the_capture_facts_and_the_queries() {
        let host = host();
        let tool = Handoff { dispatcher: Arc::clone(&host.dispatcher), slot: caller() };
        let text = tool.description();
        for clause in [
            "the branch and HEAD at the swap",
            "how much of the tree is uncommitted",
            "the transcript path",
            "queried, not printed",
        ] {
            assert!(text.contains(clause), "the exit tool drops '{clause}': {text}");
        }
        for gone in ["the files and the dirty list", "the board rows, what is still running"] {
            assert!(!text.contains(gone), "the exit tool still names '{gone}': {text}");
        }
    }

    /// A call with no note, or a blank one, gets the explanation that names
    /// the two doors, not a schema error.
    #[tokio::test]
    async fn a_call_without_a_note_is_refused_by_name() {
        for value in [serde_json::json!({}), serde_json::json!({ "brief": "   " })] {
            let host = host();
            let tool = Handoff { dispatcher: Arc::clone(&host.dispatcher), slot: caller() };
            let output = tool.call(ToolInput { value }).await;
            assert!(output.is_error, "a handoff with no note is an error");
            let text = text_of(&output);
            assert!(
                text.contains("/handoff") && text.contains("automatic trigger"),
                "the refusal names both doors: {text}",
            );
            assert!(host.peers.handoff_calls.lock().is_empty(), "and nothing is dispatched");
        }
    }

    async fn call_list(
        host: &Host,
        slot: SessionSlot,
        project_filter: Option<&str>,
        all_projects: bool,
    ) -> Vec<serde_json::Value> {
        let tool = List { dispatcher: Arc::clone(&host.dispatcher), slot };
        let mut args = serde_json::json!({});
        if let Some(name) = project_filter {
            args["project"] = serde_json::json!(name);
        }
        if all_projects {
            args["all_projects"] = serde_json::json!(true);
        }
        let output = tool.call(ToolInput { value: args }).await;
        assert!(!output.is_error, "list must not error: {:?}", output.blocks);
        serde_json::from_str(text_of(&output)).expect("list returns a JSON array")
    }

    /// The despawn trigger is shipped text a session reads at the moment it
    /// decides whether to despawn, and this description plus
    /// [`Despawn::description`] are two of its three homes (the third is
    /// `orchestrator_charter.md`). The trigger is the purpose the thread was
    /// spawned for being finished - for a cut, every PR it produced merged or
    /// closed, including an upstream or third-party PR in another repository -
    /// while a thread whose cut produced no PR closes at handover.
    #[test]
    fn spawn_metadata_shape() {
        let host = host();
        let tool =
            Spawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        assert_eq!(tool.name(), "agents__spawn");
        assert!(
            tool.description().contains("no merge to wait for"),
            "the purpose rule states a non-PR thread finishes at hand-over: {}",
            tool.description()
        );
        assert!(
            tool.description().contains("a finished sweep"),
            "the purpose rule names non-PR outputs: {}",
            tool.description()
        );
        assert!(
            tool.description().contains(
                "A thread whose output is not a PR - a written report, an answered question \
                 or a finished sweep - and that is not a long-running thread, with no cut that \
                 has an open PR, has no merge to wait for and has finished its purpose at \
                 hand-over."
            ),
            "the purpose rule states a non-PR thread finishes at hand-over: {}",
            tool.description()
        );
        for stale in [
            "a merged PR, or equally a reviewed local head",
            "lives until the PR that carries the reviewed head merges",
        ] {
            assert!(
                !tool.description().contains(stale),
                "the spawn no longer carries the old merge endpoint ({stale}): {}",
                tool.description()
            );
        }
        assert!(
            tool.description().contains(
                "for a cut, its purpose includes every PR it produced - the project PR in its \
                 own repository that carries the reviewed head and any PR in another \
                 repository it opened or submitted (an upstream or third-party PR) - merged \
                 or closed. Completing its row or merging its project PR is not the purpose \
                 finishing, and a live thread with an unfinished purpose is not a despawn \
                 candidate whether or not it holds a row: the thread itself holds a row it owns \
                 on a `tasks__wait` `kind: resource` wait naming that open PR in `detail`, or \
                 stays live without a row. The thread lives until that purpose is finished, or \
                 the cut closes; for a cut not yet pushed in a project with no override, the \
                 push itself waits on the user's word, and a refusal closes the cut; for a PR \
                 already in hand under no override, the user's word gates the merge; a refusal \
                 closes the cut"
            ),
            "a cut's purpose includes every PR it produced (the project PR in its own \
             repository that carries the reviewed head and any PR in another repository it \
             opened or submitted, an upstream or third-party PR) merged or closed, the thread \
             itself holds a row it owns on a `tasks__wait` `kind: resource` wait naming that \
             open PR in detail or stays live without a row, and the thread lives until that \
             purpose is finished or the cut closes: {}",
            tool.description()
        );
        assert!(
            tool.description().contains(
                "despawn only once the purpose you spawned it for is finished (or the user \
                 ends it, or the cut closes"
            ),
            "the spawn states the purpose endpoint and the cut's close: {}",
            tool.description()
        );
        assert!(
            tool.description().contains(
                "For a long-running thread - a loop, watcher, steward or long-lived reviewer - \
                 the purpose ends only when the user ends it or says it is no longer wanted."
            ),
            "the spawn states the long-running endpoint: {}",
            tool.description()
        );
        assert!(
            tool.description().contains("with no cut that has an open PR"),
            "a non-PR thread with no open cut has finished at hand-over: {}",
            tool.description()
        );
        assert!(
            !tool.description().contains("handed over what you spawned it to produce"),
            "the old hand-over trigger wording is gone: {}",
            tool.description()
        );
        assert!(
            tool.description().contains(
                "A work cut - one feature, one issue, one fix - lands whole: one branch, one \
                 review, one look, one merge. Never slice it into pieces that land one after \
                 another, and never show or merge an intermediate step on the way."
            ),
            "the handle and the ban, through the ban's period, are pinned together - the same \
             sentence the conduct block and the charter carry: {}",
            tool.description()
        );
        assert!(
            tool.description().contains(
                "The look is the one that cut is owed: a feature waits for the user's own look \
                 before merge; a fix merges after the review loop as usual."
            ),
            "the look's scope is pinned: {}",
            tool.description()
        );
        let schema = tool.input_schema();
        let required = schema["required"].as_array().expect("required field present");
        assert!(required.iter().any(|v| v == "label"));
        assert!(
            required.iter().any(|v| v == "charter"),
            "charter is required - there is no file to fall back to"
        );
        // The engine argument is shipped text an orchestrator reads at the call:
        // its precedence, its two values and its optionality are pinned,
        // so neither the prose nor the schema can drift from the resolver.
        assert!(
            tool.description().contains(
                "A stated value beats the project's `engine` in forge.toml, which beats its \
                 org's"
            ),
            "the description states the engine precedence: {}",
            tool.description(),
        );
        assert!(
            tool.description().contains("certified")
                && tool.description().contains("claude-headless"),
            "the port is marked certified where the argument is described: {}",
            tool.description(),
        );
        let engines: Vec<&str> = schema["properties"]["engine"]["enum"]
            .as_array()
            .expect("the engine enum is advertised")
            .iter()
            .map(|value| value.as_str().expect("an engine name is a string"))
            .collect();
        assert_eq!(engines, ["cli", "forge"], "the schema advertises the two engines");
        assert!(
            !required.iter().any(|value| value == "engine"),
            "the engine stays optional: omitting it falls through to the config",
        );
        // **The values mean what the resolver reads.** A description that
        // still said `default` ran the CLI would send an orchestrator to a word the
        // loader refuses, and a swapped meaning would send it to the wrong
        // binary; both surfaces are pinned.
        let schema_text = schema["properties"]["engine"]["description"]
            .as_str()
            .expect("the engine argument carries a description");
        for (surface, text) in
            [("the tool description", tool.description()), ("the engine schema", schema_text)]
        {
            assert!(
                !text.contains("`default`"),
                "{surface} still names the loader's old value: {text}",
            );
        }
        for needed in
            ["`cli` runs the `claude` CLI", "`forge` runs the certified `claude-headless` port"]
        {
            assert!(
                tool.description().contains(needed),
                "the tool description states {needed}: {}",
                tool.description(),
            );
        }
        for needed in
            ["`cli` is the `claude` CLI", "`forge` is the certified `claude-headless` port"]
        {
            assert!(
                schema_text.contains(needed),
                "the engine schema states {needed}: {schema_text}",
            );
        }
        // **The built-in is forge on both surfaces.** Flipping either to
        // `cli` would send an omitted argument to the CLI while the
        // resolver runs the port.
        assert!(
            tool.description().contains("The built-in engine is `forge`."),
            "the tool description names the built-in: {}",
            tool.description(),
        );
        assert!(
            schema_text.contains(
                "`forge` is the certified `claude-headless` port, which must be installed on \
                 PATH and is the built-in when nothing names one"
            ),
            "the schema names forge as the built-in, not just the phrase: {schema_text}",
        );
        // The promise's two bounds, in both shipped surfaces: a resume
        // keeps the engine only while the row exists, and a despawn deletes
        // that row. An unscoped "a resume keeps it" is a promise the
        // despawn-then-resume flow cannot keep.
        let engine_text = schema_text.to_lowercase();
        for text in [tool.description().to_lowercase(), engine_text] {
            for needed in ["a `resume_session` while its row still exists", "a despawn deletes"] {
                assert!(
                    text.contains(needed),
                    "the engine promise is scoped with {needed}: {text}",
                );
            }
        }
        // The empty-list default is a FRESH SPAWN's: a resume adopts the
        // stored selection, so the unconditional wording promises a reset
        // the spawn does not perform.
        assert!(
            tool.description().contains("the thread gets every family on a fresh spawn"),
            "the top-level text scopes the default to a fresh spawn: {}",
            tool.description(),
        );
        // `review` comes with every selection, so neither text may read as
        // "exactly those listed": an orchestrator that believes it can withhold
        // review is the state this cut removes.
        assert!(
            tool.description().contains(
                "the families the argument lists are granted, and `review` is always on in addition"
            ),
            "the spawn prose grants review in addition to the list: {}",
            tool.description(),
        );
        assert!(
            !tool.description().contains("Pass a list and it gets exactly"),
            "a named list no longer reads as exactly those: {}",
            tool.description(),
        );
        // Each family names what a thread gets from it and who should have
        // it; `review` names its always-on state instead of a recipient.
        let families = schema["properties"]["mcp_families"]["description"]
            .as_str()
            .expect("mcp_families carries a description");
        assert!(
            families.contains(
                "Omit or pass an empty list for every family on a fresh spawn; a resume \
                 adopts the stored selection"
            ),
            "the argument text scopes the empty-list default to a fresh spawn: {families}",
        );
        // Drive the list from the enum, not a hand-written copy: a family
        // added to `McpFamily::ALL` fails the exhaustive match below, and
        // the shipped description then has to carry its purpose too.
        let advertised = |schema: &serde_json::Value| -> Vec<String> {
            schema["properties"]["mcp_families"]["items"]["enum"]
                .as_array()
                .expect("the family enum is advertised")
                .iter()
                .map(|value| value.as_str().expect("a family name is a string").to_owned())
                .collect()
        };
        let enum_names: Vec<String> =
            crate::mcp::McpFamily::ALL.iter().map(|family| family.as_str().to_owned()).collect();
        assert_eq!(advertised(&schema), enum_names, "spawn advertises the enum's own list");
        assert_eq!(
            families.matches("` - ").count(),
            enum_names.len(),
            "the description names every family once and no retired one: {families}",
        );
        for family in crate::mcp::McpFamily::ALL {
            let (purpose, guidance) = match family {
                crate::mcp::McpFamily::Review => (
                    "read and answer reviews filed on its branch or under a document it handed \
                     off",
                    "always on, so an orchestrator never withholds it",
                ),
                crate::mcp::McpFamily::Cron => (
                    "schedule and manage durable work of its own",
                    "give it to any thread that needs a recurring or deferred task",
                ),
                crate::mcp::McpFamily::Tasks => (
                    "claim, file and update rows on the project board",
                    "give it to any thread whose work is on the board",
                ),
                crate::mcp::McpFamily::Gotify => (
                    "subscribe to and read Gotify notifications",
                    "give it to any thread that acts on them",
                ),
                crate::mcp::McpFamily::Slack => (
                    "read Slack, subscribe, and post through held approval",
                    "give it to any thread that works in Slack",
                ),
                crate::mcp::McpFamily::Systemone => (
                    "put a yes/no, a choice or a score to the decision model",
                    "give it to any thread that weighs decisions itself",
                ),
                crate::mcp::McpFamily::Voice => (
                    "speak one utterance aloud to the person listening to this seat",
                    "give it to any thread whose replies someone should hear",
                ),
                crate::mcp::McpFamily::Vault => (
                    "read and change credentials in the Vaultwarden vault, every call held for approval",
                    "give it to any thread that needs its own credentials",
                ),
            };
            assert!(
                families.contains(&format!("`{}` - {purpose}; {guidance}.", family.as_str())),
                "the mcp_families description does not say what {} gives a thread, or who \
                 should have it: {families}",
                family.as_str(),
            );
        }
        // `review` is always on, so an orchestrator reading this list must not come
        // away thinking it can be withheld - and listing it must not read
        // as an error.
        assert!(
            families.contains(
                "`review` is always on for every thread and cannot be withheld; listing it is \
                 accepted but redundant"
            ),
            "the top-level text says review cannot be withheld: {families}",
        );
        // `agents__update` changes the same selection, so it points at the
        // spawn argument for the purposes instead of restating them.
        let update =
            Update { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let update_schema = update.input_schema();
        assert_eq!(advertised(&update_schema), enum_names, "update advertises the enum's own list");
        let update_families = update_schema["properties"]["mcp_families"]["description"]
            .as_str()
            .expect("update's mcp_families carries a description");
        assert!(
            update_families.contains("listed on agents__spawn's `mcp_families` argument"),
            "the update argument points at the one list of family purposes",
        );
        assert!(
            update_families.contains(
                "`review` is always on for every thread and cannot be withheld; listing it is \
                 accepted but redundant"
            ),
            "and repeats the always-on rule, since it can revise the same selection: \
             {update_families}",
        );
    }

    /// The resume kick outlives the restart it re-orients: it rides the
    /// thread's durable row and is re-delivered on every interrupted
    /// respawn, so a dated or one-shot instruction becomes a delivery
    /// loop. The argument text has to say so at the moment it is
    /// written.
    #[test]
    fn spawn_resume_kick_is_pinned_as_stored_and_evergreen() {
        let host = host();
        let tool =
            Spawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let text = tool.input_schema()["properties"]["resume_kick"]["description"]
            .as_str()
            .expect("resume_kick carries a description")
            .to_owned();
        for clause in [
            "delivered when this thread is RESUMED while it was working - a forge restart, or a \
             heal after a death that found it with a turn in flight, a prompt queued for the \
             CLI, or background work",
            "An explicit `/resume` or `/new` of a seat whose task has exited delivers the \
             stored kick, whatever the row's recorded turn state",
            "kept on the thread's durable row and re-delivered on every interrupted respawn",
            "it never expires, so write it evergreen",
            "a dated or one-time instruction ('do X, then we are done') becomes a delivery loop",
        ] {
            assert!(text.contains(clause), "the resume_kick argument states {clause}: {text}");
        }
    }

    /// D1: a row whose session never wrote a transcript cannot be resumed,
    /// and both shipped surfaces state the refusal and the fresh route. The
    /// orchestrator reads the description before calling and the argument's
    /// own text when deciding to set it.
    #[test]
    fn spawn_text_names_the_no_transcript_refusal() {
        let host = host();
        let tool =
            Spawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let schema = tool.input_schema();
        let resume_session = schema["properties"]["resume_session"]["description"]
            .as_str()
            .expect("the resume_session argument carries a description");
        for (surface, text, clause) in [
            (
                "the tool description",
                tool.description(),
                "A row naming a session with no transcript on disk (the thread died before \
                 connecting or never ran a turn) cannot be resumed: the call fails and tells you \
                 to spawn without `resume_session`; that starts a fresh session under the \
                 label - restate its `cwd` and `engine` from the handoff note the session that \
                 handed you this work wrote, if any, otherwise from the spawn request that \
                 created the thread.",
            ),
            (
                "the resume_session schema",
                resume_session,
                "A row that names a session with no transcript on disk (a spawn that failed \
                 before connecting, or a thread that never ran a turn) cannot be resumed: the \
                 call fails and says to spawn without `resume_session` - restate its `cwd` and \
                 `engine` from the handoff note the session that handed you this work wrote, if any, otherwise from \
                 the spawn request that created the thread.",
            ),
        ] {
            assert!(text.contains(clause), "{surface} drops the no-transcript refusal: {text}");
        }
    }

    /// The spawn prose states the widened restart trigger and the parked idle
    /// seat, not only the resume_kick schema text.
    #[test]
    fn spawn_description_states_the_working_trigger_and_the_idle_park() {
        let host = host();
        let tool =
            Spawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let text = tool.description();
        for clause in [
            "A thread that was working when forge stopped - a turn in flight, a prompt queued for \
             the CLI, or background work (subagents or background bash) - is told to continue; \
             one that was idle is resumed parked, with nothing delivered",
            "it replaces the restart note for a thread that was working when forge stopped. Omit \
             it and the generic note is what a working thread gets; a thread that was idle resumes \
             with neither on an automatic restart",
        ] {
            assert!(text.contains(clause), "the spawn description states {clause}: {text}");
        }
    }

    /// The spawn text is read at the moment an orchestrator composes a
    /// charter, which is the only chance to shape the thread before it
    /// starts. The stage-skill demand, the slices and the dispatch list
    /// live in the tool description AND in the `charter` argument's own
    /// text, because the argument is where the charter is written. The
    /// review-only thread is named the long-lived reviewer, so the one
    /// exception the delegation preamble sanctions is the shape the spawn
    /// text offers.
    #[test]
    fn spawn_text_requires_the_stage_skill_and_the_dispatch_list() {
        let host = host();
        let tool =
            Spawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        for clause in [
            "NAME THE STAGE SKILL AND THE SLICES IN THE CHARTER",
            "`forge-thread` for a cut's whole chain",
            "`forge-build` for a build-only thread",
            "`forge-review` for a review-only thread (the long-lived reviewer)",
            "for a thread that builds, the expected file-disjoint build slices, or the named \
             reason the build cannot be split",
            "A live-mutation thread has no cut",
            "its charter names the operation, its target, the evidence it hands back and the \
             approval the change needs",
            "It must also require the thread's report to carry its dispatch list",
            "one line per subagent with its `subagent_type` and what it did",
            "and the reason for any slice that stayed inline",
            "leaves the thread's shape to the always-on block",
        ] {
            assert!(
                tool.description().contains(clause),
                "the spawn description drops '{clause}': {}",
                tool.description(),
            );
        }
        let schema = tool.input_schema();
        let charter = schema["properties"]["charter"]["description"]
            .as_str()
            .expect("the charter argument carries a description");
        for clause in [
            "It must name the stage skill",
            "`forge-thread` for a cut's whole chain",
            "`forge-build` for a build-only thread",
            "`forge-review` for a review-only thread, which is the long-lived reviewer",
            "for a thread that builds, the expected file-disjoint build slices or the named \
             reason the build cannot be split",
            "a live-mutation thread has no cut",
            "its charter names the operation, its target, the evidence to hand back and the \
             approval the change needs instead",
            "the requirement that the thread's report carry its dispatch list",
            "one line per subagent with its `subagent_type` and what it did",
        ] {
            assert!(charter.contains(clause), "the charter argument drops '{clause}': {charter}");
        }
    }

    /// The cut workflow is what the orchestrator runs on every feature,
    /// bugfix, report and live-mutation ask, and the spawn text is read
    /// at the moment a charter is composed - so the chain, the brief's
    /// content and the orchestrator's own limits are pinned in both the
    /// tool description and the charter argument.
    #[test]
    fn spawn_text_carries_the_cut_workflow() {
        let host = host();
        let tool =
            Spawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let schema = tool.input_schema();
        let charter = schema["properties"]["charter"]["description"]
            .as_str()
            .expect("the charter argument carries a description");
        for clause in [
            "INTAKE FIRST: classify the ask with `forge-router`, run `forge-orchestrate` \
             for the intake and write the brief",
            "the ask in one paragraph, the acceptance criteria, the scope boundary, the \
             non-goals and the project's constraints",
            "the brief carries no design decisions and no code, because the orchestrator does \
             not decide the design",
            "NAME THE WHOLE CHAIN, SKILL PER STAGE",
            "the charter names `forge-thread` as the cut's stage skill and repeats the chain \
             it runs",
            "`forge-writing-plans` -> `forge-plan-audit` -> the user approves the thread's \
             implementation plan IN THE THREAD",
            "`forge-brainstorming` (grill the user: concrete options, recommendations, edge \
             cases, UX)",
            "`forge-spec` (numbered acceptance criteria, the check that proves each, non-goals)",
            "`forge-build` (TDD where a test earns its place, file-disjoint subagents, targeted checks, GPG commits)",
            "`forge-review` (fresh adversarial lenses + judge)",
            "A bugfix runs the same chain: the reproduction is the brainstorm input and the \
             failing test is the spec's first criterion",
            "a report or research cut names its researcher or sweep up front \
             (`forge-source-researcher` for source research, a sweep skill such as \
             `forge-board-sweep` for a sweep)",
            "A cut's charter that omits a stage its track runs is invalid - the thread's \
             hand-over names the skills it ran, one line per stage, and names any stage it \
             skipped, and a skipped stage is a finding, not a shortcut",
            "carry that record as the brainstorm input and still require the spec, the plan \
             and the user's approval before any code",
            "the thread owns the design and the code, and you never code, never decide the \
             design, never test",
            "the anchor at the reviewed head, merge preparation and putting deferred items \
             to the user",
            "`forge-anchor` for the anchor and `forge-land` for the land",
            "A reviewable spec, plan, report or design a THREAD writes lives under the project \
             documents directory the system prompt names: the THREAD writes it at its \
             absolute path under that directory as `<kind>/YYYY-MM-DD-<slug>.html`",
            "hands it off itself with `documents__hand_off` `reviewable: true` using the path \
             relative to that directory (the hand-off resolves cwd first, then the project \
             documents directory)",
            "and `reason`: what the person should do with it",
            "a document under a configured `document_roots` entry is equally accepted",
            "where a project wants an extra root, add it to the project's `document_roots` \
             through the settings tools",
            "you present a thread's document only when the thread genuinely cannot reach the \
             documents directory",
            "'the file is in my worktree' is not that case",
        ] {
            assert!(
                tool.description().contains(clause),
                "the spawn description drops '{clause}': {}",
                tool.description(),
            );
            assert!(charter.contains(clause), "the charter argument drops '{clause}': {charter}");
        }
    }

    /// The send cue fires at the moment a report is composed, and the tools
    /// it names can be renamed - pinned so a rename fails here rather than
    /// shipping a cue that resolves to nothing.
    #[test]
    fn send_description_carries_its_systemone_cue() {
        let host = host();
        let tool = SendMessage { dispatcher: Arc::clone(&host.dispatcher), slot: caller() };
        assert!(
            tool.description().contains("and the `systemone__*` tools are in your list"),
            "the cue's guard names the family, so a rename of it fails here: {}",
            tool.description()
        );
        assert!(
            tool.description().contains(
                "make one call on the claim or the pick first: put the claim and its evidence in `state` for a claim check"
            ),
            "the report-moment cue and its fields stay: {}",
            tool.description()
        );
        assert!(
            tool.description()
                .contains("or the options you have already enumerated in `criteria` for a choice"),
            "the choice half names its own field: {}",
            tool.description()
        );
        assert!(
            tool.description().contains(
                "two or more options you have enumerated survive your own reasoning and nothing \
                 outside you decides between them (a routing call with several plausible owners \
                 and no evidence separating them is exactly that case)"
            ),
            "the pick cue carries the widened fork and its routing case: {}",
            tool.description()
        );
    }

    /// Every agents text that points a caller at the roster has to name
    /// the opt-in that widens it: the default lists the caller's own
    /// project, so "as shown by agents__list" alone sends a caller to a
    /// list that cannot show another project's row.
    #[test]
    fn the_send_texts_name_the_all_projects_opt_in() {
        let host = host();
        let tool = SendMessage { dispatcher: Arc::clone(&host.dispatcher), slot: caller() };
        assert!(
            tool.description()
                .contains("agents__list with `all_projects: true` for a label in any project"),
            "the send description names the widening: {}",
            tool.description(),
        );
        let schema = tool.input_schema();
        for field in ["org", "project"] {
            let text = schema["properties"][field]["description"]
                .as_str()
                .unwrap_or_else(|| panic!("{field} carries a description"));
            assert!(text.contains("all_projects"), "the {field} argument names it: {text}");
        }
        let absent = format_despawn_error(&ThreadDespawnError::UnknownLabel {
            label: "w1".to_owned(),
            project_key: "core".to_owned(),
        });
        assert!(
            absent.contains("Call agents__list for your project's live threads"),
            "the despawn refusal scopes the roster it points at: {absent}",
        );
    }

    /// A `sent` is the queue's receipt, not the target's read, and a
    /// session replaced under an unread message loses it with no error.
    /// "Not read yet" keeps it from contradicting the held-delivery
    /// guarantee above it; the action stays in the orchestrator charter.
    #[test]
    fn send_description_carries_the_queued_message_restart_rule() {
        let host = host();
        let tool = SendMessage { dispatcher: Arc::clone(&host.dispatcher), slot: caller() };
        assert!(
            tool.description().contains(
                "A message the target has not read yet can also die with its session: a forge \
                 restart or a resume onto a new session id drops it, and nothing errors."
            ),
            "the unread-message loss and its silence stay stated: {}",
            tool.description()
        );
    }

    /// A long peer message can arrive silently truncated mid-sentence while
    /// the send reports `sent`: the description and the message property
    /// both say to keep it short and send a uniquely named file's path for a
    /// long payload.
    #[test]
    fn send_description_carries_the_truncation_rule() {
        let host = host();
        let tool = SendMessage { dispatcher: Arc::clone(&host.dispatcher), slot: caller() };
        for clause in [
            "Keep a message short: a long message - a findings list or a spec - can arrive \
             silently truncated mid-sentence while the send still reports `sent`",
            "write the full text to a uniquely named file on a path the recipient can read that \
             outlives your worktree - for example `/tmp/<task>-<name>-<timestamp>.md` - and \
             send its path with the key items inline, asking the recipient to confirm what \
             arrived",
        ] {
            assert!(
                tool.description().contains(clause),
                "the send description does not state the truncation rule ({clause}): {}",
                tool.description(),
            );
        }
        let message = tool.input_schema()["properties"]["message"]["description"]
            .as_str()
            .expect("the message property carries a description")
            .to_owned();
        for clause in [
            "Keep it short",
            "silently truncated while the send reports `sent`",
            "uniquely named file",
            "on a path the recipient can read that outlives your worktree",
            "send the path",
            "key items inline",
            "asking the recipient to confirm what arrived",
        ] {
            assert!(
                message.contains(clause),
                "the message property does not state the truncation rule ({clause}): {message}",
            );
        }
    }

    #[test]
    fn despawn_metadata_shape() {
        let host = host();
        let tool =
            Despawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        assert_eq!(tool.name(), "agents__despawn");
        assert!(
            tool.description()
                .contains("Despawn only once the purpose you spawned it for is finished"),
            "the despawn waits for the purpose it was spawned for to be finished: {}",
            tool.description()
        );
        assert!(
            tool.description().contains(
                "Completing its row or merging its project PR is not the purpose finishing, \
                 and a live thread with an unfinished purpose is not a despawn candidate \
                 whether or not it holds a row"
            ),
            "the despawn states the purpose is unfinished despite the row or project PR: {}",
            tool.description()
        );
        for stale in [
            "a merged PR, or equally a reviewed local head",
            "lives until the PR that carries the reviewed head merges",
        ] {
            assert!(
                !tool.description().contains(stale),
                "the despawn no longer carries the old merge endpoint ({stale}): {}",
                tool.description()
            );
        }
        assert!(
            tool.description().contains(
                "the thread lives until that purpose is finished or the cut closes; for a cut \
                 not yet pushed in a project with no override, the push itself waits on the \
                 user's word, and a refusal closes the cut; for a PR already in hand under no \
                 override, the user's word gates the merge; a refusal closes the cut"
            ),
            "the thread lives until that purpose is finished or the cut closes; without an \
             override its push waits on the user's word: {}",
            tool.description()
        );
        assert!(
            tool.description().contains("done when it hands over"),
            "the non-PR case closes at handover: {}",
            tool.description()
        );
        assert!(
            tool.description().contains(
                "any PR in another repository it opened or submitted (an upstream or \
                 third-party PR)"
            ),
            "the despawn names upstream and third-party PRs: {}",
            tool.description()
        );
        assert!(
            tool.description().contains(
                "the thread itself holds a row it owns on a `tasks__wait` `kind: resource` wait \
                 naming that open PR in `detail`, or stays live without a row"
            ),
            "the despawn names the hold actor: {}",
            tool.description()
        );
        assert!(
            tool.description().contains(
                "For a long-running thread - a loop, watcher, steward or long-lived reviewer - \
                 the purpose ends only when the user ends it or says it is no longer wanted."
            ),
            "the despawn states the long-running endpoint: {}",
            tool.description()
        );
        assert!(
            tool.description()
                .contains("is done when it hands over if it has no cut with an open PR"),
            "a non-PR thread is done at hand-over when no cut has an open PR: {}",
            tool.description()
        );
        assert!(
            tool.description().contains("Never prune a thread's worktree by hand to reclaim disk"),
            "the worktree is not a hand-reclaimable directory: {}",
            tool.description()
        );
        assert!(
            tool.description().contains(
                "An abandoned cut that ends before its push takes the force teardown: the \
                 worktree is removed and its unique commits are kept and named in the \
                 branch_cleanup_warning, so nothing reaches origin"
            ),
            "the local-only cut closes by deliberate abandon, its commits kept: {}",
            tool.description()
        );
        assert!(
            tool.description().contains("reclaim is the despawn's"),
            "reclaim is named as this tool's: {}",
            tool.description()
        );
        let schema = tool.input_schema();
        let required = schema["required"].as_array().expect("required field present");
        assert!(required.iter().any(|v| v == "label"));
        assert!(required.iter().all(|v| v != "force"), "force is optional");
        assert!(schema["properties"].as_object().unwrap().contains_key("force"));
    }

    /// A despawn takes the thread's durable state with it: the crons it
    /// registered and its Gotify and Slack subscriptions. A restart does
    /// not - it brings the thread back with them - so a caller who wants
    /// them stopped must despawn, not wait out a restart.
    #[test]
    fn despawn_description_carries_the_durable_state_deletion() {
        let host = host();
        let tool =
            Despawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        for clause in [
            "The despawn deletes the thread's crons and its Gotify and Slack subscriptions",
            "so they stop firing and do not reload",
            "a forge restart keeps them",
            "Closing a live thread's row in the Projects pane deletes them too and removes the \
             thread; closing a failed thread's row keeps them and keeps the row",
        ] {
            assert!(
                tool.description().contains(clause),
                "the despawn's durable-state deletion stays stated ({clause}): {}",
                tool.description()
            );
        }
    }

    /// A spawn without `resume_session` after a despawn that kept
    /// `worktree-<label>` resets the branch to the base the engine cuts from. The
    /// instruction is executable: spawn
    /// without a kick, check and restore while the branch sits at that base tip,
    /// never over the new session's own commits, then kick with the old tip.
    #[test]
    fn spawn_and_despawn_texts_carry_the_kept_branch_reset_rule() {
        let host = host();
        let spawn =
            Spawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let despawn =
            Despawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        for clause in [
            "A spawn without `resume_session` after a despawn that kept `worktree-<label>` (the \
             `branch_cleanup_warning` `agents__despawn` returned names the old tip when it kept commits reachable from no other ref; when it names none, read it from \
             `git reflog show worktree-<label>`) recreates \
             the worktree and RESETS that branch to the base the engine cuts from \
             (`origin/<current-branch>` when it resolves, else local HEAD), dropping the \
             thread's unlanded commits from the ref",
            "Spawn without a `kick` (the thread waits), then before the new session commits \
             check `git -C <worktree> log --oneline -1` - `<worktree>` is the path the spawn \
             returns - against the old tip",
            "restore with `git -C <worktree> reset --hard <old-tip>` while the branch sits at \
             that base tip; never run it over the new session's own commits",
            "Then send the kick naming the old tip so the thread knows which commit it \
             continues from",
        ] {
            assert!(
                spawn.description().contains(clause),
                "the spawn description does not state the kept-branch reset ({clause}): {}",
                spawn.description(),
            );
        }
        let full = despawn.description();
        let at = full
            .find("A later fresh spawn of that label")
            .expect("the kept-branch paragraph opener is present");
        let branch_section = &full[at..];
        let branch_section = branch_section
            .split_once("Returns {status:\"despawned\"}")
            .map(|(section, _)| section)
            .expect("the kept-branch paragraph precedes the Returns clause");
        for clause in [
            "A later fresh spawn of that label recreates the worktree and resets \
             `worktree-<label>` to the base the engine cuts from (`origin/<current-branch>` when \
             it resolves, else local HEAD)",
            "the kept-branch reset and check in `agents__spawn` apply",
            "spawn without a `kick`",
            "check `git -C <worktree> log --oneline -1` against the old tip - the tip this \
             warning named when it kept commits reachable from no other ref, else read it \
             from `git reflog show worktree-<label>`",
            "restore the branch with `git -C <worktree> reset --hard <old-tip>` while it sits \
             at that base tip (never over the new session's own commits)",
            "name the old tip in the kick you send after",
        ] {
            assert!(
                branch_section.contains(clause),
                "the despawn branch paragraph does not state the kept-branch reset ({clause}): {}",
                despawn.description(),
            );
        }
    }

    /// A send reaches a thread in another project (the reach the merge adds:
    /// it replaced two orchestrators and a prose relay) and that project's
    /// own orchestrator.
    #[tokio::test]
    async fn a_send_at_a_projects_own_agent_reaches_that_projects_orchestrator() {
        let host = host();
        let output = call_send(&host, target("other", "proj", Some("w1")), "hi").await;
        assert!(!output.is_error, "cross-project send must land: {:?}", output.blocks);
        assert_eq!(host.threads.deliver_to_project_calls.lock().len(), 1);

        let output = call_send(&host, target("other", "proj", None), "hi").await;
        assert!(!output.is_error, "send to another project's agent must land: {:?}", output.blocks);
        let calls = host.peers.deliver_calls.lock();
        assert_eq!(calls.len(), 1, "the peers engine carried it");
        assert_eq!(calls[0].1, "proj", "addressed by project name");
    }

    /// The result names the send and the seat it reached, and nothing
    /// else: the id is traceability for the sender's own echo, and there
    /// is no outstanding state for a second field to describe.
    #[tokio::test]
    async fn a_send_result_carries_the_id_and_the_seat_it_reached() {
        let host = host();
        let output = call_send(&host, target("other", "proj", Some("w1")), "hi").await;
        assert!(!output.is_error, "the send must land: {:?}", output.blocks);
        let parsed: serde_json::Value =
            serde_json::from_str(text_of(&output)).expect("send returns JSON");
        assert_eq!(parsed["status"], "sent");
        let id = parsed["id"].as_str().expect("the result carries the send's id");
        assert!(id.starts_with("m-"), "ids name the send: {id}");
        assert_eq!(
            parsed["to"],
            serde_json::json!({
                "org": "other",
                "project": "proj",
                "label": "w1",
            })
        );
        assert_eq!(
            parsed.as_object().expect("an object").len(),
            3,
            "the shape is status/id/to and nothing else: {parsed}",
        );
    }

    #[tokio::test]
    async fn list_filters_by_project() {
        let host = host();
        let rows = call_list(&host, caller(), Some("proj"), false).await;
        let slots: Vec<(&str, &str)> = rows
            .iter()
            .map(|row| {
                (
                    row["slot"]["label"].as_str().expect("a label"),
                    row["slot"]["project"].as_str().expect("a project"),
                )
            })
            .collect();
        assert_eq!(
            slots,
            [("orchestrator", "proj"), ("w1", "proj")],
            "the filter keeps that project's own agent and its thread"
        );
        assert!(
            call_list(&host, caller(), None, true).await.len() > 1,
            "every project is an explicit ask"
        );
    }

    /// A new session's first orientation call is this one, and the full
    /// cross-project list is what overflowed the read (#3030). The default
    /// is the caller's own project, for an orchestrator and a thread alike.
    #[tokio::test]
    async fn list_defaults_to_the_callers_own_project() {
        let host = host();
        for slot in [caller(), thread_caller()] {
            let rows = call_list(&host, slot, None, false).await;
            assert!(!rows.is_empty(), "the caller's own project is listed");
            assert!(
                rows.iter().all(|row| row["slot"]["project"] == "core"),
                "the default lists the caller's project and nothing else: {rows:?}"
            );
            assert!(
                rows.iter().any(|row| row["slot"]["label"] == "w1"),
                "its own threads are rows: {rows:?}"
            );
        }
    }

    /// A caller whose slot names a project the catalogue no longer holds
    /// gets an empty list, never a fallback to every project: the default
    /// narrowing is the whole point.
    #[tokio::test]
    async fn a_caller_whose_project_is_gone_lists_nothing_rather_than_every_project() {
        let host = host();
        let rows =
            call_list(&host, SessionSlot::orchestrator("acme", "removed"), None, false).await;
        assert!(rows.is_empty(), "an unconfigured caller project lists nothing: {rows:?}");
    }

    /// Every project stays reachable, but only when the caller asks for
    /// every project: the widening is explicit, not the default.
    #[tokio::test]
    async fn list_names_every_project_only_when_asked() {
        let host = host();
        let rows = call_list(&host, caller(), None, true).await;
        for project in ["core", "proj"] {
            assert!(
                rows.iter().any(|row| row["slot"]["project"] == project),
                "asked for every project, the list names {project}: {rows:?}"
            );
        }
    }

    /// The two scopes answer different questions, so asking for both in
    /// one call is refused by name rather than one silently winning.
    #[tokio::test]
    async fn list_refuses_a_named_project_with_all_projects() {
        let host = host();
        let tool = List { dispatcher: Arc::clone(&host.dispatcher), slot: caller() };
        let output = tool
            .call(ToolInput {
                value: serde_json::json!({ "project": "proj", "all_projects": true }),
            })
            .await;
        assert!(output.is_error, "the two scopes together are refused");
        let text = text_of(&output);
        assert!(
            text.contains("not both") && text.contains("all_projects"),
            "the refusal names the conflict: {text}"
        );
    }

    /// The listing scope is shipped text a session reads when it decides
    /// whether a label is knowable. The default is the caller's own
    /// project - the full list is what overflowed a first orientation -
    /// and every project is an explicit ask the caller has to see named.
    #[test]
    fn list_description_states_the_own_project_default_and_the_full_list_opt_in() {
        let host = host();
        let tool = List { dispatcher: Arc::clone(&host.dispatcher), slot: caller() };
        for clause in [
            "By default this lists YOUR project's own agent and its threads",
            "Pass `all_projects: true` to list every configured project",
            "An empty array means your project has no own agent or live threads",
            "or that this run could not read the roster",
        ] {
            assert!(
                tool.description().contains(clause),
                "the listing scope stays stated ({clause}): {}",
                tool.description()
            );
        }
        let schema = tool.input_schema();
        let all_projects = schema["properties"]["all_projects"]["description"]
            .as_str()
            .expect("the opt-in carries a description");
        assert!(
            all_projects.contains("every configured project"),
            "the opt-in says what it widens to: {all_projects}"
        );
    }

    /// The row's fields mean what the row actually carries: `status` is
    /// the spawn outcome that does not track turn activity, so an idle
    /// connected thread still reads Running while a death moves it to
    /// Restarting or Failed; `activity` is the live field `agents__list`
    /// derives and the `agents__spawn` reply carries; `spawned_at`
    /// separates a respawn from the original; and `session_id` names the
    /// session the thread runs, or last ran, under, which a resume of a
    /// thread with a prior session keeps.
    #[test]
    fn list_description_states_the_thread_row_semantics() {
        let host = host();
        let tool = List { dispatcher: Arc::clone(&host.dispatcher), slot: caller() };
        for clause in [
            "a thread reports its charter, status, activity, spawned_at, session_id and \
             spawned_by (the spawner's slot), plus `diagnostic` (the reason when it failed) \
             and `heal_attempt`/`heal_next_at` when a heal is scheduled",
            "`status` is the spawn outcome, not the live activity: a connected thread reads \
             Running even while idle; a death after connect moves it to Restarting while a \
             heal has attempts left and to Failed when it does not, and a failed resume moves \
             it to Failed once no attempt remains",
            "`activity` is the live field - what forge last observed, not proof of life: \
             Running (a turn in flight, a prompt queued for the CLI, or background work live), Idle \
             (nothing working) or Attention (a working seat blocked on a human) while the session \
             is up, and Spawning, Restarting, Failed, Sleeping or AuthRequired when it is not",
            "`agents__list` derives it, and the `agents__spawn` reply's `worker` row carries the \
             same field",
            "`spawned_at` is the spawn time, so it tells a respawn from the original spawn",
            "`session_id` is the id of the session the thread runs, or last ran, under, which a \
             resume of a thread with a prior session keeps",
        ] {
            assert!(
                tool.description().contains(clause),
                "the thread row's field semantics stay stated ({clause}): {}",
                tool.description()
            );
        }
    }

    #[tokio::test]
    async fn list_addresses_every_row_by_its_slot() {
        let host = host();
        for row in call_list(&host, caller(), None, false).await {
            assert!(row["slot"]["org"].is_string(), "row carries its org: {row}");
            assert!(row["slot"]["project"].is_string(), "row carries its project: {row}");
            assert!(row["slot"]["label"].is_string(), "row carries its label: {row}");
        }
    }

    #[tokio::test]
    async fn whoami_returns_the_callers_own_slot() {
        let host = host();
        // The peers mock resolves identity by the caller's label rather
        // than by its project, so the fixture names a project after the
        // caller. The slot in the response comes from the caller either
        // way, which is what this pins.
        host.peers
            .peers
            .lock()
            .push(PeerStatus { name: caller().label().to_owned(), ..configured("acme", "core") });
        let tool = Whoami { dispatcher: Arc::clone(&host.dispatcher), slot: caller() };
        let output = tool.call(ToolInput { value: serde_json::json!({}) }).await;
        assert!(!output.is_error, "whoami must resolve the caller: {:?}", output.blocks);
        let parsed: serde_json::Value = serde_json::from_str(text_of(&output)).expect("JSON");
        assert_eq!(parsed["slot"]["org"], "acme");
        assert_eq!(parsed["slot"]["project"], "core");
        assert_eq!(parsed["slot"]["label"], ORCHESTRATOR_LABEL);
    }

    #[tokio::test]
    async fn list_carries_the_callers_own_team() {
        let host = host();
        let rows = call_list(&host, caller(), None, false).await;
        let row = rows
            .iter()
            .find(|row| row["slot"]["label"] == "w1" && row["slot"]["project"] == "core")
            .unwrap_or_else(|| panic!("the caller's own thread is a row: {rows:?}"));
        assert_eq!(row["charter"], "w1's charter", "a thread row carries its snapshot");
    }

    /// The row the issue measured as missing: another project's live thread
    /// is listed under its own slot, not left to a side channel.
    #[tokio::test]
    async fn list_carries_every_projects_live_threads_under_their_slots() {
        let host = host();
        let rows = call_list(&host, caller(), None, true).await;
        let row = rows
            .iter()
            .find(|row| {
                row["slot"]
                    == serde_json::json!({
                        "org": "other",
                        "project": "proj",
                        "label": "w1",
                    })
            })
            .unwrap_or_else(|| panic!("another project's thread is a row: {rows:?}"));
        assert_eq!(row["charter"], "w1's charter", "a thread row carries its snapshot");
    }

    /// A Failed row is the only trace that a label exists, so the listing
    /// keeps it; a future `.filter(|w| w.is_live())` would drop it silently.
    #[tokio::test]
    async fn list_keeps_a_failed_thread_row() {
        let host = host();
        let mut failed = thread_status("other", "proj", "crashed");
        failed.status = ThreadLiveness::Failed;
        host.threads.threads.lock().entry("proj".to_owned()).or_default().push(failed);
        let rows = call_list(&host, caller(), None, true).await;
        assert!(
            rows.iter()
                .any(|row| row["slot"]["project"] == "proj" && row["slot"]["label"] == "crashed"),
            "a Failed row stays listed: {rows:?}",
        );
    }

    #[tokio::test]
    async fn a_project_without_live_threads_keeps_its_orchestrator_row() {
        let host = host();
        host.threads.threads.lock().remove("proj");
        let rows = call_list(&host, caller(), None, true).await;
        assert!(
            rows.iter().any(|row| row["slot"]["project"] == "proj"
                && row["slot"]["label"] == ORCHESTRATOR_LABEL),
            "its own agent stays reachable while it sleeps: {rows:?}",
        );
    }

    /// A thread's own call, one per shared verb. The role-set tests pin that
    /// a thread is OFFERED these four; these pin that they work when it calls
    /// them, which is the reach the merge widened and which nothing else
    /// exercises - every other test in this file runs as an orchestrator.
    #[tokio::test]
    async fn a_thread_can_read_its_own_identity() {
        let host = host();
        let tool = Whoami { dispatcher: Arc::clone(&host.dispatcher), slot: thread_caller() };
        let output = tool.call(ToolInput { value: serde_json::json!({}) }).await;
        assert!(!output.is_error, "whoami must resolve a thread caller: {:?}", output.blocks);
        let parsed: serde_json::Value = serde_json::from_str(text_of(&output)).expect("JSON");
        assert_eq!(parsed["slot"]["label"], "w2");
        assert_eq!(parsed["slot"]["project"], "core");
    }

    #[tokio::test]
    async fn a_thread_can_message_its_orchestrator() {
        let host = host();
        let tool = SendMessage { dispatcher: Arc::clone(&host.dispatcher), slot: thread_caller() };
        let output = tool
            .call(ToolInput {
                value: serde_json::json!({
                    "org": "acme",
                    "project": "core",
                    "label": ORCHESTRATOR_LABEL,
                    "message": "done",
                }),
            })
            .await;
        assert!(
            !output.is_error,
            "a thread's message to its orchestrator must land: {:?}",
            output.blocks
        );
        // The reserved label takes the orchestrator path, and only that path:
        // the thread path would look for a thread labelled `orchestrator` in the
        // caller's pool and refuse.
        let parsed: serde_json::Value = serde_json::from_str(text_of(&output)).expect("JSON");
        assert_eq!(parsed["status"], "sent");
    }

    #[tokio::test]
    async fn capacity_floors_at_zero_free_slots_when_the_cap_drops_below_the_pool() {
        // `max_threads` can be lowered under a live pool, and the free-slot
        // count is rendered to the model: subtracting without flooring
        // wraps to a 20-digit number, or panics in a debug build. The
        // assertion below is therefore the release-profile kill; in debug
        // the panic is rustc's subtract-overflow and fires first.
        let host = host();
        *host.threads.capacity_reply.lock() = Some(ThreadCapacity {
            project: "core".to_owned(),
            cap: 1,
            live: 3,
            cap_source: ThreadCapSource::Default,
        });
        let tool =
            Capacity { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let output = tool.call(ToolInput { value: serde_json::json!({}) }).await;
        assert!(!output.is_error, "capacity must answer: {:?}", output.blocks);
        let parsed: serde_json::Value = serde_json::from_str(text_of(&output)).expect("JSON");
        assert_eq!(parsed["available"], 0, "a cap under the live count leaves no free slot");
    }

    /// The spawn result echoes the thread's own row - compared whole
    /// against the row the `agents__list` call itself draws, so a trimmed
    /// subset or a row addressed by the caller's own slot cannot pass -
    /// plus where it landed; the resume outcome is a field, and the old
    /// `session` sentence is gone rather than sent beside it.
    #[tokio::test]
    async fn spawn_echoes_the_thread_row_and_its_worktree() {
        let host = host();
        *host.threads.spawn_reply.lock() = Some(Ok(ThreadSpawnReply {
            session_id: "reviewer-session".to_owned(),
            tag: "forge:thread:reviewer".to_owned(),
            mcp_families: Some(vec!["tasks".to_owned(), "slack".to_owned()]),
            rate_limited_account: None,
            durability_warning: None,
            session_choice: SessionChoice::Resumed,
            worktree: Some("/repo/.claude/worktrees/reviewer".to_owned()),
        }));
        // The live entry the spawn just created, as `agents__list` reads it.
        host.threads
            .threads
            .lock()
            .entry("core".to_owned())
            .or_default()
            .push(thread_status("acme", "core", "reviewer"));
        let tool =
            Spawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };

        let output = tool
            .call(ToolInput {
                value: serde_json::json!({ "label": "reviewer", "charter": "review the diff" }),
            })
            .await;
        assert!(!output.is_error, "the spawn must be answered: {:?}", output.blocks);
        assert_eq!(output.blocks.len(), 1, "the answer stays one text block: {output:?}");
        let parsed: serde_json::Value = serde_json::from_str(text_of(&output)).expect("JSON");
        assert_eq!(parsed["resumed"], true, "resumed is a field a caller can branch on");
        assert_eq!(
            parsed["session_choice"], "resumed",
            "and the three-way outcome stays machine-readable",
        );
        assert_eq!(parsed["worktree"], "/repo/.claude/worktrees/reviewer");
        let listed = call_list(&host, caller(), None, false).await;
        let row = listed
            .iter()
            .find(|row| row["slot"]["label"] == "reviewer")
            .expect("agents__list draws a row for the thread");
        assert_eq!(
            parsed["worker"], *row,
            "the echo is the whole row agents__list draws, slot included",
        );
        assert_eq!(parsed["session_id"], "reviewer-session", "the id stays where callers read it");
        assert_eq!(parsed["mcp_families"], serde_json::json!(["tasks", "slack"]));
        assert!(
            parsed.get("session").is_none(),
            "the outcome is fields now, not a sentence: {parsed}",
        );
    }

    /// The echoed row is the occupant THIS spawn landed on: a Failed row is
    /// deliberately kept under its label so a re-spawn can recover, so a
    /// label-only lookup would echo the previous occupant - its stale status
    /// and its dead session id - beside the fresh id in the same answer.
    #[tokio::test]
    async fn spawn_echoes_the_occupant_it_landed_on_not_the_labels_previous_one() {
        let host = host();
        *host.threads.spawn_reply.lock() = Some(Ok(ThreadSpawnReply {
            session_id: "fresh-session".to_owned(),
            tag: "forge:thread:reviewer".to_owned(),
            mcp_families: None,
            rate_limited_account: None,
            durability_warning: None,
            session_choice: SessionChoice::Fresh,
            worktree: None,
        }));
        let mut stale = thread_status("acme", "core", "reviewer");
        stale.status = ThreadLiveness::Failed;
        stale.session_id = "dead-session".to_owned();
        stale.diagnostic = Some("spawn failed".to_owned());
        let mut fresh = thread_status("acme", "core", "reviewer");
        fresh.session_id = "fresh-session".to_owned();
        host.threads.threads.lock().insert("core".to_owned(), vec![stale, fresh]);
        let tool =
            Spawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };

        let output = tool
            .call(ToolInput {
                value: serde_json::json!({ "label": "reviewer", "charter": "review the diff" }),
            })
            .await;
        assert!(!output.is_error, "the spawn must be answered: {:?}", output.blocks);
        let parsed: serde_json::Value = serde_json::from_str(text_of(&output)).expect("JSON");
        assert_eq!(
            parsed["worker"]["session_id"], "fresh-session",
            "the row is the occupant that was just spawned, not the failed predecessor: {parsed}",
        );
        assert_eq!(parsed["worker"]["status"], "Running", "and it reads as the state it holds");
    }

    /// A non-git project spawns its thread in the project root, so there is
    /// no worktree to name and the key is absent rather than pointing at a
    /// directory that is not one.
    #[tokio::test]
    async fn a_spawn_without_a_worktree_omits_the_path() {
        let host = host();
        *host.threads.spawn_reply.lock() = Some(Ok(ThreadSpawnReply {
            session_id: "s-1".to_owned(),
            tag: "forge:thread:reviewer".to_owned(),
            mcp_families: None,
            rate_limited_account: None,
            durability_warning: None,
            session_choice: SessionChoice::Fresh,
            worktree: None,
        }));
        let tool =
            Spawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };

        let output = tool
            .call(ToolInput {
                value: serde_json::json!({ "label": "reviewer", "charter": "review the diff" }),
            })
            .await;
        assert!(!output.is_error, "the spawn must be answered: {:?}", output.blocks);
        let parsed: serde_json::Value = serde_json::from_str(text_of(&output)).expect("JSON");
        assert_eq!(parsed["resumed"], false, "a fresh spawn says so");
        assert_eq!(parsed["session_choice"], "fresh");
        assert!(parsed.get("worktree").is_none(), "no worktree, no path: {parsed}");
    }

    /// A resume that found no prior session started fresh, so `resumed`
    /// must read false: a caller told it resumed believes the old context
    /// came back when nothing did.
    #[tokio::test]
    async fn a_resume_that_found_nothing_reports_itself_as_not_resumed() {
        let host = host();
        *host.threads.spawn_reply.lock() = Some(Ok(ThreadSpawnReply {
            session_id: "s-1".to_owned(),
            tag: "forge:thread:reviewer".to_owned(),
            mcp_families: None,
            rate_limited_account: None,
            durability_warning: None,
            worktree: None,
            session_choice: SessionChoice::FreshWithoutPrior,
        }));
        let tool =
            Spawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };

        let output = tool
            .call(ToolInput {
                value: serde_json::json!({ "label": "reviewer", "charter": "review the diff" }),
            })
            .await;
        assert!(!output.is_error, "the spawn must be answered: {:?}", output.blocks);
        let parsed: serde_json::Value = serde_json::from_str(text_of(&output)).expect("JSON");
        assert_eq!(parsed["resumed"], false, "nothing was resumed");
        assert_eq!(parsed["session_choice"], "fresh_without_prior", "and the fallback is named");
    }

    #[tokio::test]
    async fn spawn_hands_the_kick_and_the_interactive_flag_to_the_facade() {
        // `kick` is what starts a thread at all and `interactive` decides
        // whether it keeps AskUserQuestion. Both are persisted, so
        // defaulting either here is a thread that never starts or one
        // that can never ask its user anything.
        let host = host();
        *host.threads.spawn_reply.lock() = Some(Ok(ThreadSpawnReply {
            session_id: "s-1".to_owned(),
            tag: "forge:thread:reviewer".to_owned(),
            mcp_families: None,
            rate_limited_account: None,
            durability_warning: None,
            worktree: None,
            session_choice: SessionChoice::Fresh,
        }));
        let tool =
            Spawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let output = tool
            .call(ToolInput {
                value: serde_json::json!({
                    "label": "reviewer",
                    "charter": "review the diff",
                    "kick": "start with the diff",
                    "interactive": true,
                }),
            })
            .await;
        assert!(!output.is_error, "the spawn must be answered: {:?}", output.blocks);
        let calls = host.threads.spawn_calls.lock();
        assert_eq!(calls.len(), 1, "the facade saw the spawn");
        assert_eq!(calls[0].3.as_deref(), Some("start with the diff"), "the kick reaches it");
        assert!(calls[0].5, "the interactive flag reaches it");
    }

    /// The interactive default is behaviour and contract at once: an
    /// absent argument reaches the facade as true, and the schema says so.
    #[tokio::test]
    async fn the_spawn_defaults_interactive_true() {
        // A thread keeps `AskUserQuestion` unless the call says otherwise:
        // the user talks to threads directly for their own work.
        let host = host();
        *host.threads.spawn_reply.lock() = Some(Ok(ThreadSpawnReply {
            session_id: "s-1".to_owned(),
            tag: "forge:thread:reviewer".to_owned(),
            mcp_families: None,
            rate_limited_account: None,
            durability_warning: None,
            worktree: None,
            session_choice: SessionChoice::Fresh,
        }));
        let tool =
            Spawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let output = tool
            .call(ToolInput {
                value: serde_json::json!({ "label": "reviewer", "charter": "review the diff" }),
            })
            .await;
        assert!(!output.is_error, "the spawn must be answered: {:?}", output.blocks);
        let calls = host.threads.spawn_calls.lock();
        assert_eq!(calls.len(), 1, "the facade saw the spawn");
        assert!(calls[0].5, "an absent interactive argument resolves to true");
        let schema = tool.input_schema();
        let interactive = schema["properties"]["interactive"]["description"]
            .as_str()
            .expect("the interactive argument carries a description");
        assert!(
            interactive.contains("Defaults to true."),
            "the schema states the default: {interactive}",
        );
    }

    #[tokio::test]
    async fn a_threads_envelope_carries_its_label_beside_its_project() {
        // Drop the label and a thread's envelope is the bare project name,
        // which is exactly what its own orchestrator sends - so a recipient cannot
        // tell the two apart at all.
        let host = host();
        let tool = SendMessage { dispatcher: Arc::clone(&host.dispatcher), slot: thread_caller() };
        let output = tool
            .call(ToolInput {
                value: serde_json::json!({
                    "org": "other",
                    "project": "proj",
                    "label": "w1",
                    "message": "hi",
                }),
            })
            .await;
        assert!(!output.is_error, "the send must land: {:?}", output.blocks);
        let sent = host.threads.deliver_to_project_calls.lock();
        assert_eq!(sent[0].wrapped.sender_name, "core/w2", "the envelope names the thread");
        assert_eq!(sent[0].wrapped.sender_org, "acme", "and its org, not the project's");
    }

    #[tokio::test]
    async fn update_refuses_a_revision_that_would_change_nothing() {
        // Every field is optional, so a call naming none of them is a
        // no-op the caller would read as a successful revision. The
        // boundary is the assertion: the empty case refuses, and a
        // supplied field is named back rather than silently accepted.
        let host = host();
        let tool =
            Update { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };

        let empty = tool.call(ToolInput { value: serde_json::json!({ "label": "w1" }) }).await;
        assert!(empty.is_error, "an update naming no field is refused");
        assert!(
            text_of(&empty).contains("at least one"),
            "the refusal says what to supply: {}",
            text_of(&empty),
        );
        assert!(host.threads.update_calls.lock().is_empty(), "nothing reached the facade");

        let supplied = tool
            .call(ToolInput {
                value: serde_json::json!({ "label": "w1", "charter": "new mission" }),
            })
            .await;
        assert!(!supplied.is_error, "one supplied field is enough: {:?}", supplied.blocks);
        let parsed: serde_json::Value = serde_json::from_str(text_of(&supplied)).expect("JSON");
        assert_eq!(
            parsed["updated"],
            serde_json::json!(["charter"]),
            "only the supplied field is reported as changed",
        );
    }

    /// The listing serves the running session's spawn-time charter, not
    /// the stored record, so an orchestrator rewriting a charter that looks stale
    /// must not read the stored text off the list view.
    #[test]
    fn update_description_says_the_list_is_the_spawn_time_copy() {
        let host = host();
        let tool =
            Update { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        for (clause, why) in [
            (
                "agents__list shows the running session's spawn-time copy, not this stored \
                 record",
                "the list is not the store",
            ),
            (
                "recover the stored text from the transcript that ran the update - your own \
                 session's, or an earlier orchestrator session's, found by the thread's label - the \
                 `charter` argument of the last `agents__update` call for that label that \
                 supplied one - and edit from that, never from the list view",
                "the stored text's recovery route names the transcript that ran the update and \
                 the argument that supplied a charter",
            ),
            (
                "A charter set only at spawn has no update call: the spawn's `charter` argument \
                 is then the record",
                "the no-update case has its own route",
            ),
        ] {
            assert!(
                tool.description().contains(clause),
                "agents__update drops '{clause}' ({why}): {}",
                tool.description(),
            );
        }
    }

    /// `agents__update` writes the same durable field the spawn sets, so
    /// its argument carries the same warning: the value never expires and
    /// re-delivers on every interrupted respawn, so a dated or one-shot
    /// instruction becomes a loop.
    #[test]
    fn update_resume_kick_carries_the_evergreen_warning() {
        let host = host();
        let tool =
            Update { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let text = tool.input_schema()["properties"]["resume_kick"]["description"]
            .as_str()
            .expect("resume_kick carries a description")
            .to_owned();
        for clause in [
            "delivered when this thread is resumed while it was working - a forge restart, or a \
             heal after a death that found it with a turn in flight, a prompt queued for the \
             CLI, or background work",
            "An explicit `/resume` or `/new` of a seat whose task has exited delivers the \
             stored kick, whatever the row's recorded turn state",
            "Kept on the thread's durable row and re-delivered on every interrupted respawn",
            "it never expires, so write it evergreen",
        ] {
            assert!(text.contains(clause), "the update's resume_kick states {clause}: {text}");
        }
    }

    #[tokio::test]
    async fn despawn_reports_a_blocked_worktree_as_a_result() {
        // A dirty worktree leaves the thread live, so this is a result
        // the caller has to read and act on rather than a tool error.
        let host = host();
        *host.threads.despawn_outcome.lock() =
            Some(DespawnOutcome::Blocked { reason: "3 uncommitted files".to_owned() });
        let tool =
            Despawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let output = tool.call(ToolInput { value: serde_json::json!({ "label": "w1" }) }).await;
        assert!(!output.is_error, "a blocked despawn is not a tool error: {:?}", output.blocks);
        let parsed: serde_json::Value = serde_json::from_str(text_of(&output)).expect("JSON");
        assert_eq!(parsed["status"], "blocked");
        assert_eq!(parsed["reason"], "3 uncommitted files", "the reason reaches the caller");
        assert!(
            !host.threads.despawn_calls.lock()[0].2,
            "an omitted force means the worktree is protected",
        );
    }

    #[tokio::test]
    async fn despawn_carries_a_cleanup_warning_into_the_result() {
        let host = host();
        *host.threads.despawn_outcome.lock() = Some(DespawnOutcome::Despawned {
            worktree_cleanup_warning: Some("the directory lingers".to_owned()),
            branch_cleanup_warning: None,
        });
        let tool =
            Despawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let output = tool
            .call(ToolInput { value: serde_json::json!({ "label": "w1", "force": true }) })
            .await;
        assert!(!output.is_error, "the despawn must be answered: {:?}", output.blocks);
        let parsed: serde_json::Value = serde_json::from_str(text_of(&output)).expect("JSON");
        assert_eq!(parsed["status"], "despawned", "a clean despawn reports it");
        assert_eq!(
            parsed["worktree_cleanup_warning"], "the directory lingers",
            "the worktree warning reaches the caller",
        );
        assert!(
            parsed.get("branch_cleanup_warning").is_none(),
            "a warning that did not fire is absent, not null",
        );
        assert!(host.threads.despawn_calls.lock()[0].2, "force reaches the facade");
    }

    #[tokio::test]
    async fn update_forwards_only_the_supplied_fields() {
        // Every field is optional, so an omitted one must arrive as `None`
        // rather than as an empty string - which the store would write,
        // blanking a text the caller never meant to touch.
        let host = host();
        let tool =
            Update { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let output = tool
            .call(ToolInput {
                value: serde_json::json!({
                    "label": "w1",
                    "resume_kick": "re-read the plan first",
                }),
            })
            .await;
        assert!(!output.is_error, "the update must succeed: {:?}", output.blocks);
        let calls = host.threads.update_calls.lock();
        assert_eq!(calls.len(), 1, "the facade saw one update");
        assert_eq!(calls[0].1, "w1", "the label reaches the facade");
        assert_eq!(calls[0].2, None, "an omitted charter stays None");
        assert_eq!(calls[0].3, None, "an omitted kick stays None");
        assert_eq!(
            calls[0].4.as_deref(),
            Some("re-read the plan first"),
            "the supplied resume_kick reaches the facade",
        );
        assert!(
            text_of(&output).contains("resume_kick"),
            "the reply names the changed field: {}",
            text_of(&output),
        );
    }

    #[tokio::test]
    async fn update_refuses_when_the_thread_does_not_exist() {
        // Update revises a row; it must never create one, because a row is
        // what re-spawns a thread at the next orchestrator connect.
        let host = host();
        *host.threads.update_result.lock() = Some(Err(ThreadUpdateError::NoSuchThread {
            label: "ghost".to_owned(),
            project_key: "core".to_owned(),
        }));
        let tool =
            Update { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let output = tool
            .call(ToolInput { value: serde_json::json!({ "label": "ghost", "charter": "c" }) })
            .await;
        assert!(output.is_error, "an absent thread is refused, not reported as revised");
        assert!(
            text_of(&output).contains("agents__spawn"),
            "the refusal points at spawn: {}",
            text_of(&output),
        );
    }

    #[tokio::test]
    async fn update_refuses_a_field_that_is_empty_after_trim() {
        let host = host();
        let tool =
            Update { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let output = tool
            .call(ToolInput { value: serde_json::json!({ "label": "w1", "kick": "  \n " }) })
            .await;
        assert!(output.is_error, "a whitespace-only field is refused");
        assert!(
            text_of(&output).contains("kick must be non-empty after trim"),
            "the refusal names the offending field: {}",
            text_of(&output),
        );
        assert!(host.threads.update_calls.lock().is_empty(), "refused before touching the store");
    }

    #[tokio::test]
    async fn update_refuses_a_label_that_is_empty_after_trim() {
        // On the facade this tool runs against, `update_thread` checks no
        // label and defaults to `Ok(())`, so without this guard a blank
        // label would be reported as a successful revision.
        let host = host();
        let tool =
            Update { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let output = tool
            .call(ToolInput { value: serde_json::json!({ "label": "   ", "charter": "c" }) })
            .await;
        assert!(output.is_error, "a blank label is refused, not accepted as a revision");
        assert!(
            text_of(&output).contains("label must be non-empty after trim"),
            "the refusal names the label: {}",
            text_of(&output),
        );
        assert!(host.threads.update_calls.lock().is_empty(), "refused before touching the store");
    }

    #[tokio::test]
    async fn update_is_orchestrator_only() {
        let host = host();
        let tool = Update {
            facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>,
            slot: thread_caller(),
        };
        let output = tool
            .call(ToolInput { value: serde_json::json!({ "label": "w1", "charter": "c" }) })
            .await;
        assert!(output.is_error, "a thread caller is refused");
        assert!(host.threads.update_calls.lock().is_empty(), "refused before touching the store");
    }

    #[tokio::test]
    async fn despawn_non_orchestrator_caller_is_error() {
        let host = host();
        let tool = Despawn {
            facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>,
            slot: thread_caller(),
        };
        let output = tool.call(ToolInput { value: serde_json::json!({ "label": "w1" }) }).await;
        assert!(output.is_error, "a thread caller is refused");
        assert!(
            text_of(&output).to_lowercase().contains("orchestrator-only"),
            "the refusal says why: {}",
            text_of(&output),
        );
        assert!(host.threads.despawn_calls.lock().is_empty(), "refused before the facade");
    }

    #[tokio::test]
    async fn despawn_empty_label_is_error() {
        let host = host();
        let tool =
            Despawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let output = tool.call(ToolInput { value: serde_json::json!({ "label": "   " }) }).await;
        assert!(output.is_error, "a blank label is refused");
        assert!(
            text_of(&output).to_lowercase().contains("label"),
            "the refusal names the label: {}",
            text_of(&output),
        );
    }

    #[tokio::test]
    async fn despawn_unknown_label_is_error() {
        // The failure this pins: reporting `despawned` for a label that
        // resolved to nothing tells an orchestrator its thread is gone while it
        // keeps coming back on the next reconnect.
        let host = host();
        let tool =
            Despawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let output = tool.call(ToolInput { value: serde_json::json!({ "label": "ghost" }) }).await;
        assert!(output.is_error, "a label with no live thread is refused, not reported as gone");
        assert!(
            text_of(&output).contains("ghost"),
            "the refusal names the label: {}",
            text_of(&output),
        );
    }

    #[tokio::test]
    async fn despawn_surfaces_a_branch_cleanup_warning() {
        // The description promises this key, so a kept branch has to reach
        // the caller on an otherwise successful despawn.
        let host = host();
        *host.threads.despawn_outcome.lock() = Some(DespawnOutcome::Despawned {
            worktree_cleanup_warning: None,
            branch_cleanup_warning: Some("branch 'worktree-w1' kept: 2 commits".to_owned()),
        });
        let tool =
            Despawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };
        let output = tool.call(ToolInput { value: serde_json::json!({ "label": "w1" }) }).await;
        assert!(!output.is_error, "a kept branch is not an error: {:?}", output.blocks);
        let parsed: serde_json::Value = serde_json::from_str(text_of(&output)).expect("JSON");
        assert_eq!(parsed["status"], "despawned", "a despawn with a kept branch still reports it");
        assert!(
            parsed["branch_cleanup_warning"]
                .as_str()
                .expect("the branch warning is present")
                .contains("worktree-w1"),
            "the warning names the branch: {parsed}",
        );
    }

    #[tokio::test]
    async fn a_target_naming_an_unknown_project_is_refused() {
        let host = host();
        let tool = SendMessage { dispatcher: Arc::clone(&host.dispatcher), slot: caller() };
        let output = tool
            .call(ToolInput {
                value: serde_json::json!({
                    "org": "acme",
                    "project": "absent",
                    "message": "hi",
                }),
            })
            .await;
        assert!(output.is_error, "an unknown project must refuse, not pick a plausible seat");
        assert!(host.peers.deliver_calls.lock().is_empty(), "nothing was delivered");
    }

    fn spawn_tool(host: &Host) -> Spawn {
        Spawn { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() }
    }

    fn preloaded_reply(families: Option<Vec<String>>) -> ThreadSpawnReply {
        ThreadSpawnReply {
            session_id: "s-1".to_owned(),
            tag: "forge:thread:reviewer".to_owned(),
            mcp_families: families,
            rate_limited_account: None,
            durability_warning: None,
            worktree: None,
            session_choice: SessionChoice::Fresh,
        }
    }

    /// A spawn's `cwd`, when stated, reaches the facade as the tree the
    /// thread runs in - the facade resolves it, because a `~`-form or a
    /// repo subdirectory is not a directory the record can hold.
    #[tokio::test]
    async fn spawn_passes_the_stated_cwd_to_the_facade() {
        let host = host();
        *host.threads.spawn_reply.lock() = Some(Ok(preloaded_reply(None)));
        let tool = spawn_tool(&host);

        let output = tool
            .call(ToolInput {
                value: serde_json::json!({
                    "label": "reviewer",
                    "charter": "c",
                    "cwd": "~/Projects/nazar",
                }),
            })
            .await;

        assert!(!output.is_error, "{:?}", output.blocks);
        assert_eq!(
            host.threads.spawn_calls.lock()[0].8.as_deref(),
            Some("~/Projects/nazar"),
            "the stated cwd reaches the facade, which resolves it",
        );
    }

    /// No `cwd` named: the facade hears `None`, so the project's own path
    /// keeps answering exactly as it always did.
    #[tokio::test]
    async fn spawn_without_a_cwd_sends_none() {
        let host = host();
        *host.threads.spawn_reply.lock() = Some(Ok(preloaded_reply(None)));
        let tool = spawn_tool(&host);

        let output = tool
            .call(ToolInput { value: serde_json::json!({"label": "reviewer", "charter": "c"}) })
            .await;

        assert!(!output.is_error, "{:?}", output.blocks);
        assert_eq!(
            host.threads.spawn_calls.lock()[0].8,
            None,
            "no cwd means the project's own path",
        );
    }

    /// The engine argument reaches the facade as the parsed choice: a
    /// stated value wins for this one thread, and an absent argument is
    /// `None` so the config keeps answering exactly as before. `cli` is
    /// stated as a value, not dropped, because a thread told to run the
    /// CLI must stay on it after its project moves.
    #[tokio::test]
    async fn spawn_passes_the_stated_engine_and_omits_an_absent_one() {
        use forge_agent::client::Engine;

        let host = host();
        *host.threads.spawn_reply.lock() = Some(Ok(preloaded_reply(None)));
        let tool = spawn_tool(&host);

        for (stated, expected) in
            [(Some("forge"), Some(Engine::Forge)), (Some("cli"), Some(Engine::Cli)), (None, None)]
        {
            let mut value = serde_json::json!({"label": "reviewer", "charter": "c"});
            if let Some(stated) = stated {
                value["engine"] = serde_json::json!(stated);
            }
            let output = tool.call(ToolInput { value }).await;
            assert!(!output.is_error, "{stated:?}: {:?}", output.blocks);
            let calls = host.threads.spawn_calls.lock();
            assert_eq!(
                calls.last().expect("the call was recorded").9,
                expected,
                "{stated:?} must reach the facade as {expected:?}",
            );
        }
    }

    /// An engine outside the two values is refused before anything is
    /// dispatched, and the refusal names the value and the accepted set -
    /// never a quiet fallback to `claude`.
    #[tokio::test]
    async fn spawn_refuses_an_unknown_engine_by_name() {
        let host = host();
        let tool = spawn_tool(&host);

        let output = tool
            .call(ToolInput {
                value: serde_json::json!({
                    "label": "reviewer",
                    "charter": "c",
                    "engine": "claude",
                }),
            })
            .await;

        assert!(output.is_error, "an unknown engine must refuse");
        let text = text_of(&output);
        for needed in ["claude", "cli", "forge"] {
            assert!(text.contains(needed), "the refusal names {needed}: {text}");
        }
        assert!(host.threads.spawn_calls.lock().is_empty(), "nothing is dispatched");
    }

    /// The spawn argument reaches the facade in canonical wire order,
    /// and the reply echoes exactly what the thread got.
    #[tokio::test]
    async fn spawn_families_are_canonicalised_and_echoed() {
        let host = host();
        *host.threads.spawn_reply.lock() =
            Some(Ok(preloaded_reply(Some(vec!["tasks".to_owned(), "slack".to_owned()]))));
        let tool = spawn_tool(&host);

        let output = tool
            .call(ToolInput {
                value: serde_json::json!({
                    "label": "reviewer",
                    "charter": "c",
                    "mcp_families": ["slack", "tasks"],
                }),
            })
            .await;

        assert!(!output.is_error, "{:?}", output.blocks);
        let parsed: serde_json::Value = serde_json::from_str(text_of(&output)).expect("JSON");
        assert_eq!(
            parsed["mcp_families"],
            serde_json::json!(["tasks", "slack"]),
            "the echo names the canonical order"
        );
        assert_eq!(
            host.threads.spawn_calls.lock()[0].7,
            Some(vec!["tasks".to_owned(), "slack".to_owned()]),
            "the facade gets the canonical list"
        );
    }

    /// No families named: the facade hears `None` and the reply carries
    /// no key at all - absent means every family throughout.
    #[tokio::test]
    async fn spawn_without_families_sends_none_and_omits_the_key() {
        let host = host();
        *host.threads.spawn_reply.lock() = Some(Ok(preloaded_reply(None)));
        let tool = spawn_tool(&host);

        let output = tool
            .call(ToolInput { value: serde_json::json!({"label": "reviewer", "charter": "c"}) })
            .await;

        assert!(!output.is_error, "{:?}", output.blocks);
        let parsed: serde_json::Value = serde_json::from_str(text_of(&output)).expect("JSON");
        assert!(parsed.get("mcp_families").is_none(), "no key when nothing is narrowed: {parsed}");
        assert_eq!(host.threads.spawn_calls.lock()[0].7, None);
    }

    /// A name that is not selectable is refused before anything is
    /// persisted, and the refusal names the selectable set; `agents` is
    /// refused as always-on.
    #[tokio::test]
    async fn spawn_refuses_unselectable_families() {
        for (bad, needle) in [("bogus", "selectable families are"), ("agents", "always on")] {
            let host = host();
            let tool = spawn_tool(&host);

            let output = tool
                .call(ToolInput {
                    value: serde_json::json!({
                        "label": "reviewer",
                        "charter": "c",
                        "mcp_families": [bad],
                    }),
                })
                .await;

            assert!(output.is_error, "{bad} must refuse");
            assert!(text_of(&output).contains(needle), "{bad}: {}", text_of(&output));
            assert!(host.threads.spawn_calls.lock().is_empty(), "{bad} persists nothing");
        }
    }

    /// Update's family contract: a list replaces, an empty list resets,
    /// an absent argument leaves the stored selection alone.
    #[tokio::test]
    async fn update_families_replace_reset_or_stay() {
        let host = host();
        let tool =
            Update { facade: Arc::clone(&host.threads) as Arc<dyn ThreadFacade>, slot: caller() };

        let output = tool
            .call(ToolInput { value: serde_json::json!({"label": "w1", "mcp_families": ["cron"]}) })
            .await;
        assert!(!output.is_error, "{:?}", output.blocks);
        assert!(
            text_of(&output).contains("mcp_families"),
            "the update names what changed: {}",
            text_of(&output)
        );
        assert_eq!(host.threads.update_calls.lock()[0].5, Some(vec!["cron".to_owned()]));

        let output = tool
            .call(ToolInput { value: serde_json::json!({"label": "w1", "mcp_families": []}) })
            .await;
        assert!(!output.is_error, "{:?}", output.blocks);
        assert_eq!(
            host.threads.update_calls.lock()[1].5,
            Some(Vec::new()),
            "empty list is the reset"
        );

        let output = tool
            .call(ToolInput { value: serde_json::json!({"label": "w1", "charter": "c2"}) })
            .await;
        assert!(!output.is_error, "{:?}", output.blocks);
        assert_eq!(
            host.threads.update_calls.lock()[2].5,
            None,
            "absent keeps the stored selection"
        );
    }
}
