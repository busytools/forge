//! App-level spawn command handlers. Called from
//! [`crate::Workspace::dispatch`] when an App-level
//! `Command::SpawnProject` arrives.
//! Each handler resolves the id the session will run under, emits
//! `SessionUpdate::Spawning` under it, and kicks off the agent spawn.
//! The matching `Connected` arrives later under the same key.

use std::sync::Arc;
use std::time::SystemTime;

use forge_agent::client::SessionLaunchSettings;
use forge_tools::cron::{CronCooling, CronFireOutcome};
use forge_tools::slack::SlackDelivery;

use crate::gotify::GotifyNotification;
use crate::peers::WrappedPrompt;
use crate::protocol::{Command, PromptSource, SessionUpdate, ThreadSpawnReply, ThreadStatusAction};
use crate::target::ProjectKey;
use crate::workspace::DespawnCleanupPending;
use crate::workspace::LiveThreadRefusal;
use crate::workspace::PromptDisposition;
use crate::workspace::Workspace;
use crate::{SessionSlot, SessionTarget};

use forge_primitives::slack::SlackMessage;

/// A failed prompt dispatch to a running target unwinds the echo's
/// already-opened turn: without this its bar counts forever and the
/// bucket spinner never drops (mirrors the typed-submit
/// compensation). Per-site warns stay at the call sites.
pub(crate) fn send_dispatch_turn_error(
    workspace: &Workspace,
    key: SessionSlot,
    err: &crate::protocol::DispatchError,
) {
    let _ = workspace.update_sender().send(SessionUpdate::TurnError {
        key,
        message: err.to_string(),
        class: None,
        terminal_reason: None,
    });
}

/// The `claude` CLI's tools forge has replaced with its own surfaces: the
/// task quartet (`mcp__forge__tasks__*` over forge's own store), the cron
/// trio (forge's durable crons), `SendMessage` / `ListAgents` (the
/// `agents__*` group), `Workflow` (forge's threads) and `RemoteTrigger`
/// (cloud routines, which forge has no equivalent for and nothing here
/// reaches for).
const REPLACED_CLI_TOOLS: [&str; 11] = [
    "CronCreate",
    "CronDelete",
    "CronList",
    "TaskCreate",
    "TaskGet",
    "TaskList",
    "TaskUpdate",
    "SendMessage",
    "ListAgents",
    "Workflow",
    "RemoteTrigger",
];

/// The `--disallowedTools` value for a session, comma-separated - the form
/// the CLI's variadic `<tools...>` parser accepts.
///
/// Every session loses the tools forge has replaced, so nothing depends on
/// a distinction a caller cannot see. A thread additionally loses the two
/// worktree-hop tools, because it is pinned to its spawn location, and a
/// session that cannot put a question to the user loses
/// `AskUserQuestion` - that one is a property of the spawn, not of the
/// kind.
fn blocked_tools_for(kind: crate::protocol::SessionKind, interactive: bool) -> String {
    let mut blocked: Vec<&str> = REPLACED_CLI_TOOLS.to_vec();
    if matches!(kind, crate::protocol::SessionKind::Thread) {
        blocked.extend(["EnterWorktree", "ExitWorktree"]);
    }
    if !interactive {
        blocked.push("AskUserQuestion");
    }
    blocked.join(",")
}

/// Deny every session - orchestrator, resumed or thread - the tools forge has
/// replaced, merging into a `--disallowedTools` value already there, so the
/// flag is emitted once with every name in it rather than twice. A thread's
/// spawn is the case that carries one: its own denials already hold that
/// entry. Called from the one spawn path every session goes through and
/// from the respawn stamp, so no launch can be assembled without it.
///
/// `interactive` decides the question denial, and each caller answers it
/// from the only place it can. A thread's spawn hands it the flag it was
/// given; a respawn reads the thread's stored row, which is where the flag
/// outlives the launch settings a view rebuilds. The one spawn path in
/// `get_agent_handle_at_key` passes `true` because it cannot know: a
/// thread's [`build_thread_extra_args`] has already written that name into
/// the same entry, and the merge leaves it there.
pub(crate) fn apply_blocked_tools(
    settings: &mut SessionLaunchSettings,
    kind: crate::protocol::SessionKind,
    interactive: bool,
) {
    let blocked = blocked_tools_for(kind, interactive);
    let Some((_, value)) =
        settings.extra_args.iter_mut().find(|(flag, _)| flag == "disallowedTools")
    else {
        settings.extra_args.push(("disallowedTools".to_owned(), Some(blocked)));
        return;
    };
    let existing = value.get_or_insert_with(String::new);
    for tool in blocked.split(',') {
        if existing.split(',').any(|name| name == tool) {
            continue;
        }
        if !existing.is_empty() {
            existing.push(',');
        }
        existing.push_str(tool);
    }
}

/// Build the list of `(flag, value)` extra CLI args specific to a
/// thread spawn. When the project is a git repo, append
/// `("worktree", Some(label))` so the spawned `claude` subprocess
/// creates a worktree at `<base>/.claude/worktrees/<label>/` - `base`
/// the repo's canonical root, the main checkout for a project that is
/// itself a linked worktree - and runs the session inside it. In all
/// cases, append the thread's
/// [`blocked_tools_for`] set as its `--disallowedTools` entry: threads are
/// pinned to their spawn-time location (whether a worktree or the
/// project cwd) and must not be able to call claude's built-in
/// worktree-hop tools to escape. Comma-separated value form is
/// empirically accepted by the CLI's variadic `<tools...>` parser.
///
/// Unless `interactive`, `AskUserQuestion` joins that list. A thread's
/// question renders in its own row, which nobody is usually looking
/// at, and an answer that does arrive is indistinguishable from a
/// decision the user made. Denying it at spawn means the capability is
/// never offered rather than refused after the model has already
/// decided to ask.
///
/// The `is_git_repo` boolean is passed in (already-computed by the
/// caller) so the git-repo probe runs at most once per spawn even
/// when the same answer is needed for both the `ThreadEntry.is_git_repo_at_spawn`
/// field and this argument list.
fn build_thread_extra_args(
    is_git_repo: bool,
    label: &str,
    interactive: bool,
) -> Vec<(String, Option<String>)> {
    let mut args = Vec::new();
    if is_git_repo {
        args.push(("worktree".to_owned(), Some(label.to_owned())));
    }
    let blocked = blocked_tools_for(crate::protocol::SessionKind::Thread, interactive);
    args.push(("disallowedTools".to_owned(), Some(blocked)));
    args
}

/// Charter every orchestrator session is launched with.
pub(crate) use forge_skills::DEFAULT_ORCHESTRATOR_CHARTER;

/// Stamp [`DEFAULT_ORCHESTRATOR_CHARTER`] onto the launch settings so every
/// orchestrator session carries one. No-op when a charter is already set -
/// thread spawns supply their own and we never overwrite it.
pub(crate) fn apply_orchestrator_charter(settings: &mut SessionLaunchSettings) {
    if settings.charter.is_some() {
        return;
    }
    settings.charter = Some(DEFAULT_ORCHESTRATOR_CHARTER.to_owned());
}

/// Append the project's policy notes to an orchestrator's charter - the
/// lessons a teaching's answer recorded, one per class. **They are read at
/// spawn**: a note written after an orchestrator's spawn reaches it at its
/// next spawn or through its own `tasks__policy` read, never in a running
/// prompt.
pub(crate) fn append_policy_notes(
    settings: &mut SessionLaunchSettings,
    notes: &[crate::store::policy::PolicyNote],
) {
    use std::fmt::Write as _;
    if notes.is_empty() {
        return;
    }
    let Some(charter) = settings.charter.as_mut() else { return };
    charter.push_str(
        "\n\n## The project's policy notes\n\n\
         A teaching's lesson is recorded here for its class. These are the user's own \
         rules: the drive will not raise an ask a note settles, so read them before you \
         ask.\n",
    );
    for note in notes {
        // Writing into a String cannot fail; the ignored result is the
        // alternative to a `push_str(&format!(...))` the lint refuses.
        let _ = write!(charter, "\n- **{}**: {}", note.class, note.text);
    }
    charter.push('\n');
}

/// Stamp the project's `permission_mode` into the launch settings'
/// `permissions.defaultMode`, where the existing
/// `applied_permission_mode` arm in `forge_sdk_worker` picks it up;
/// overrides a launcher-supplied default.
pub(crate) fn stamp_permission_mode(
    settings: &mut SessionLaunchSettings,
    mode: forge_primitives::permission::PermissionMode,
) {
    let object =
        settings.settings.get_or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    let Some(map) = object.as_object_mut() else {
        return;
    };
    let perms = map
        .entry(SessionLaunchSettings::PERMISSIONS_KEY.to_owned())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if let Some(perms) = perms.as_object_mut() {
        perms.insert(
            SessionLaunchSettings::PERMISSIONS_DEFAULT_MODE_KEY.to_owned(),
            serde_json::Value::String(mode.as_wire().to_owned()),
        );
    }
}

/// Emit a `SessionUpdate` and log at debug when no subscriber took it
/// (the view has not attached yet, or has gone). The send is logically
/// best-effort - no caller can act on the failure - but visibility
/// in the log distinguishes "no view took it" from "the emit never
/// happened" during diagnosis.
fn try_emit(workspace: &Workspace, label: &'static str, update: SessionUpdate) {
    if !workspace.update_tx().send(update) {
        tracing::debug!(
            target: "forge_workspace::spawn",
            label,
            "SessionUpdate not taken - no subscriber attached"
        );
    }
}

/// Resolve the id the project's orchestrator will run under, emit
/// `SessionUpdate::Spawning` under it, then spawn the agent. The
/// `Connected` event from the resulting `SessionTask` lands under the
/// same key, so the announced bucket is the one the child connects
/// under. A spawn that fails names the reason, which the heal's own
/// supervisor counts as a failed attempt; a command dispatch drops it.
pub(crate) fn handle_spawn_project(
    workspace: &Arc<Workspace>,
    project_name: &str,
    launch_settings: SessionLaunchSettings,
) -> Result<(), String> {
    spawn_project_inner(
        workspace,
        project_name,
        launch_settings,
        true,
        crate::workspace::SpawnFreshness::Inferred,
    )
}

/// The heal's resume: the same spawn as [`handle_spawn_project`], but it
/// cannot open a seat the reader closed. A heal recovers a death; it is
/// never an opening door.
pub(crate) fn handle_heal_project_spawn(
    workspace: &Arc<Workspace>,
    project_name: &str,
    launch_settings: SessionLaunchSettings,
) -> Result<(), String> {
    spawn_project_inner(
        workspace,
        project_name,
        launch_settings,
        false,
        crate::workspace::SpawnFreshness::Resume,
    )
}

/// Spawn a project's orchestrator as the replacement a task-less `/new` or
/// `/resume` names: `fresh` selects a fresh occupant (whose cached
/// approvals clear at registration) or a resume of the stored conversation
/// (whose approvals stay).
pub(crate) fn handle_spawn_project_as(
    workspace: &Arc<Workspace>,
    project_name: &str,
    launch_settings: SessionLaunchSettings,
    fresh: bool,
) -> Result<(), String> {
    let freshness = if fresh {
        crate::workspace::SpawnFreshness::Fresh
    } else {
        crate::workspace::SpawnFreshness::Resume
    };
    spawn_project_inner(workspace, project_name, launch_settings, true, freshness)
}

fn spawn_project_inner(
    workspace: &Arc<Workspace>,
    project_name: &str,
    mut launch_settings: SessionLaunchSettings,
    reopen: bool,
    freshness: crate::workspace::SpawnFreshness,
) -> Result<(), String> {
    let Some(project) = workspace.find_project_view_by_name(project_name) else {
        tracing::warn!(
            target: "forge_workspace::spawn",
            project = project_name,
            "Command::SpawnProject for unknown project; ignoring"
        );
        try_emit(
            workspace,
            "spawn_project::unknown_project",
            SessionUpdate::ServiceStatus {
                severity: forge_primitives::cloud::service_status::ServiceSeverity::Warning,
                message: format!("Unknown project: {project_name}"),
            },
        );
        return Err(format!("Unknown project: {project_name}"));
    };

    apply_orchestrator_charter(&mut launch_settings);
    // **A failed policy read does not stop the spawn.** The orchestrator still needs
    // its charter and delegation rules; the notes are additive, so a read
    // failure logs and the orchestrator starts without them rather than not at all.
    match workspace.policy_notes_for_project(project_name) {
        Ok(notes) => append_policy_notes(&mut launch_settings, &notes),
        Err(error) => tracing::warn!(
            target: "forge_workspace::spawn",
            event_name = "policy_notes_unavailable_at_spawn",
            project = project_name,
            %error,
            "an orchestrator's policy notes could not be read; spawning without them",
        ),
    }

    // The id this orchestrator will run under, resolved before the spawn so the
    // bucket announced here is the bucket the child connects under.
    let session_key = match workspace.resolve_slot(&SessionTarget::Named(project_name.to_owned())) {
        Ok(key) => key,
        Err(err) => {
            tracing::warn!(
                target: "forge_workspace::spawn",
                project = project_name,
                error = %err,
                "spawn_project: target resolution failed",
            );
            // No spawn will happen, so record what this project's orchestrator
            // has parked rather than leaving it for a connect that never
            // comes.
            let slot = crate::SessionSlot::orchestrator(&project.org, &project.name);
            workspace.expire_parked_for_slot(
                &slot,
                crate::peers::PeerFailureReason::TargetConnectionFailed,
            );
            // The attempt never reached a session task, so its ending clears
            // the seat's cached vault approvals here rather than in a task.
            workspace.clear_vault_seat_approvals_after_failed_attempt(&slot);
            let message = format!("agent spawn failed: {err}");
            try_emit(
                workspace,
                "spawn_project::ConnectionFailed",
                SessionUpdate::ConnectionFailed { key: slot, message: message.clone() },
            );
            return Err(message);
        }
    };
    try_emit(
        workspace,
        "spawn_project::Spawning",
        SessionUpdate::Spawning { key: session_key.clone() },
    );

    match workspace.get_agent_handle_at_key(
        SessionTarget::Named(project_name.to_owned()),
        launch_settings,
        Some(session_key.clone()),
        &crate::protocol::SpawnRole::Orchestrator,
        reopen,
        freshness,
    ) {
        Ok(_handle) => {
            tracing::info!(
                target: "forge_workspace::spawn",
                project = project_name,
                slot = %session_key.display(),
                // The pool fast path returns a live handle without
                // building a task, so `forge_sdk_options_built` is the
                // per-subprocess signal.
                "spawn dispatched for project"
            );
            // The orchestrator's profile comes up with the session rather than
            // paying the launch on its first browser call.
            warm_browser_seat(workspace, &session_key);
            Ok(())
        }
        Err(err) => {
            // **A close that landed mid-spawn is the reader's stop, not a
            // spawn failure.** Only the heal's non-opening spawn can be
            // refused this way, and it must leave no failure record or
            // Failed row for the project the reader just shut.
            if matches!(
                err.downcast_ref::<crate::error::WorkspaceError>(),
                Some(crate::error::WorkspaceError::SeatClosedDuringSpawn { .. })
            ) {
                tracing::debug!(
                    target: "forge_workspace::spawn",
                    project = project_name,
                    slot = %session_key.display(),
                    "the seat was closed while its recovery spawn was in flight; the stop stands"
                );
                return Ok(());
            }
            tracing::error!(
                target: "forge_workspace::spawn",
                project = project_name,
                error = %err,
                "spawn_project: get_agent_handle failed"
            );
            // No SessionTask exists to run its ConnectionFailed arm, so
            // record everything parked for this project's orchestrator here -
            // otherwise the caller's LLM waits on a spawn that never
            // happened, and a parked delivery's claim stays in flight
            // unannounced instead of being released for re-offer.
            workspace.expire_parked_for_slot(
                &crate::SessionSlot::orchestrator(&project.org, &project.name),
                crate::peers::PeerFailureReason::TargetConnectionFailed,
            );
            // The failed attempt ended before any session task existed, so
            // clear the seat's cached vault approvals here, fenced on a live
            // replacement being absent.
            workspace.clear_vault_seat_approvals_after_failed_attempt(&session_key);
            // The only record of the failure for the same reason: a view
            // reading the slot afterwards would otherwise see a project
            // that never started and no way to say why.
            let message = format!("agent spawn failed: {err}");
            workspace.record_spawn_failure(&session_key, &message);
            try_emit(
                workspace,
                "spawn_project::ConnectionFailed",
                SessionUpdate::ConnectionFailed { key: session_key, message: message.clone() },
            );
            Err(message)
        }
    }
}

/// Handle a `Command::DeliverPeerPrompt`. Resolves the target
/// project to a running SessionTask (deliver immediately) or a
/// sleeping one (buffer + auto-spawn), then dispatches the wrapped
/// prompt as a regular `Command::Prompt`.
///
/// The answer is this handler's own: `Ok(())` once the prompt was accepted
/// by the running session or parked for a spawn it kicked off, `Err(reason)`
/// when nothing could take it. The caller's ack is built from it, so a
/// delivery that never left forge cannot read as sent (#2342).
pub(crate) fn handle_deliver_peer_prompt(
    workspace: &Arc<Workspace>,
    caller: &SessionSlot,
    target_project: String,
    wrapped: WrappedPrompt,
) -> Result<(), String> {
    // Find the target project's running orchestrator session (if any). The
    // `list_projects()` snapshot has `sessions: Vec<SessionView>` per
    // project; `is_open == true` on a session means an Agent is in
    // the workspace pool - that's "running." MUST skip thread
    // sessions: once a thread connects it lands in `view.sessions`
    // too, and a thread can sit at position 0 / be the first
    // is_open session. Returning a thread here dispatches the peer
    // envelope to the thread's chat instead of the orchestrator's, which is
    // wrong (peers address project orchestrators, not threads). Asking for the
    // orchestrator slot by name cannot reach a thread: the label is part of the
    // slot, so the two are distinct keys rather than candidates to
    // subtract.
    let target_running_key =
        workspace.list_projects().into_iter().find(|v| v.name == target_project).and_then(|v| {
            let slot = SessionSlot::orchestrator(&v.org, &v.name);
            workspace.session_is_pooled(&slot).then_some(slot)
        });

    if let Some(target_key) = target_running_key {
        // The typed peer-envelope update goes out beside the dispatch, with
        // the envelope's typed fields. The row itself is the session task's,
        // drawn at the CLI's `started` in the CLI's order - not forged here.
        let uuid = forge_sdk::request_id::next_prompt_id();
        push_peer_user_turn_into_chat(workspace, &target_key, &wrapped, &uuid);
        let text = wrapped.to_prose();
        // The peer path keeps the sender: a swap's hold answers that seat if
        // the handoff never reaches a successor.
        if let Err(err) = workspace.dispatch_peer_prompt_under(caller, &target_key, text, uuid) {
            tracing::warn!(
                target: "forge_workspace::spawn",
                target_project = %target_project,
                error = ?err,
                "DeliverPeerPrompt dispatch to running target failed"
            );
            send_dispatch_turn_error(workspace, target_key, &err);
            return Err(format!("the target's running session did not take the message ({err})"));
        }
        return Ok(());
    }

    // Target is sleeping (or unknown - defensive). If the project
    // exists in forge.toml, park the envelope for its orchestrator and dispatch
    // SpawnProject.
    let Some(target) = workspace.find_project_view_by_name(&target_project) else {
        tracing::warn!(
            target: "forge_workspace::spawn",
            target_project = %target_project,
            "DeliverPeerPrompt target not in forge.toml; dropping"
        );
        return Err(format!(
            "project '{target_project}' is not in forge.toml any more, so the message went nowhere"
        ));
    };

    // The orchestrator's own first `Connected` drains the bucket, so the park
    // must land BEFORE the spawn. The sender rides beside the payload so a
    // spawn that never connects can acknowledge the message back to it.
    let target_key = crate::SessionSlot::orchestrator(&target.org, &target.name);
    let message_id = wrapped.id.clone();
    workspace.park_peer_prompt(&target_key, caller, wrapped);

    // Dispatch SpawnProject. Move target_project
    // into the command rather than cloning (it's the last use).
    let project_for_log = target_project.clone();
    if let Err(err) = workspace.dispatch(Command::SpawnProject {
        project_name: target_project,
        launch_settings: SessionLaunchSettings::default(),
    }) {
        tracing::warn!(
            target: "forge_workspace::spawn",
            target_project = %project_for_log,
            error = ?err,
            "DeliverPeerPrompt SpawnProject dispatch failed"
        );
        return Err(format!(
            "the target's project could not be woken ({err}); the parked message stays with it"
        ));
    }
    // **The dispatch's Ok is not the wake's.** `handle_spawn_project` runs
    // inline and can fail, and its own arm expires the bucket it just parked;
    // a message that is no longer parked was not accepted, whatever the
    // command returned.
    if !workspace.peer_prompt_is_parked(&target_key, &message_id) {
        return Err(format!(
            "project '{}' could not be woken, so the parked message was returned to you",
            target.org,
        ));
    }
    Ok(())
}

/// Text delivered for a cron fire: the raw prompt, prefixed with a plain
/// marker when the fire is overdue so the owner can tell a catch-up from
/// an on-time fire.
pub(crate) fn missed_cron_text(prompt: &str, missed: bool) -> String {
    if missed { format!("[missed cron] {prompt}") } else { prompt.to_owned() }
}

/// Deliver a due cron's prompt into its OWNER's session as a plain user turn
/// and record the schedule pairing its row draws. `team_role` `None` routes
/// to the project orchestrator,
/// `Some(label)` to that thread. A live owner gets a `Command::PromptUnder`
/// whose row draws at the CLI's `started`; an asleep-but-existing owner is
/// woken by dispatching `Command::SpawnProject` (which resumes the orchestrator and,
/// through the orchestrator's respawn, the thread), the prompt buffered by
/// `(project, team_role)` and drained on the owner's connect. An owner that no
/// longer exists (a gone project, or a thread label with no persisted row)
/// yields `TargetGone`.
pub(crate) fn deliver_cron_prompt(
    workspace: &Arc<Workspace>,
    cron: &forge_primitives::CronEntry,
    missed: bool,
) -> CronFireOutcome {
    let project_name = cron.project_name.as_str();
    let team_role = cron.team_role.as_deref();
    let Some(view) = workspace.list_projects().into_iter().find(|v| v.name == project_name) else {
        return CronFireOutcome::TargetGone;
    };

    if let Some(target_key) = live_cron_slot(workspace, &view, team_role) {
        // The pairing is written before the dispatch: it is what lets the row
        // the CLI's `started` draws say which schedule produced it, on this
        // path and when a reload reads the row back off the transcript.
        let text = missed_cron_text(&cron.prompt, missed);
        let uuid = forge_sdk::request_id::next_prompt_id();
        workspace.remember_cron_name(
            &target_key,
            &uuid,
            cron.id.as_str(),
            cron.description.as_deref(),
        );
        return match workspace.dispatch_workspace_prompt_under(
            &target_key,
            text,
            PromptSource::Cron,
            &uuid,
        ) {
            Ok(_) => CronFireOutcome::Delivered,
            Err(err) => {
                tracing::warn!(
                    target: "forge_workspace::spawn",
                    project = %project_name,
                    error = ?err,
                    "cron fire dispatch to live owner failed",
                );
                send_dispatch_turn_error(workspace, target_key, &err);
                CronFireOutcome::DispatchFailed
            }
        };
    }

    // Asleep: only wake an owner we can confirm still exists. A conclusive
    // absence removes the cron; an owner check that could not read leaves it
    // for the next tick rather than deleting a real owner's cron on a hiccup.
    match cron_slot_exists(workspace, &view, team_role) {
        CronOwnerCheck::Exists => {}
        CronOwnerCheck::CannotBeWoken { directory } => {
            if cron.wake {
                return CronFireOutcome::TargetCannotBeWoken { directory };
            }
        }
        CronOwnerCheck::Absent => return CronFireOutcome::TargetGone,
        CronOwnerCheck::Unknown => {
            if cron.wake {
                return CronFireOutcome::DispatchFailed;
            }
        }
    }
    // No live slot and no wake: skip the tick and leave the entry due, so
    // the next session start runs it. A `wake: false` cron asks for this.
    if !cron.wake {
        return CronFireOutcome::SkippedAsleep;
    }
    // A spawn needs the account map settled: the walk skips every account
    // still `Loading`, so a project whose only account for its model has
    // not settled is refused at the walk, and that refusal is transient
    // where a dead target is not. Deferring the fire is a delay rather
    // than a drop, because the next tick retries once the map settles;
    // parking now would have the spawn refusal expire the prompt instead.
    //
    // This is NOT a boot gate, and do not simplify it into one. The two
    // halves are different kinds of thing: `gateway_ready` is bind-time
    // only and monotonic, while `all_loaded` is defined over the account
    // map, so it goes false again whenever anything re-enters `Loading`.
    // A fire deferred by the second half is a delay for the same reason
    // as the first, not a drop.
    if !workspace.all_accounts_loaded() {
        tracing::warn!(
            target: "forge_workspace::spawn",
            project = %project_name,
            "cron fire deferred: the account map has not settled, so a spawn would be refused \
             and its parked prompt expired",
        );
        return CronFireOutcome::DispatchFailed;
    }
    // A cooldown empties the walk until its reset, which is transient the
    // same way an unsettled map is, and a refusal there expires the park
    // too. A walk empty because no account declares the model is the other
    // case, and that one is permanent - deferring it would retry a broken
    // cron forever, so it is left to fail as before.
    if let Some(cooling) = workspace.project_walk_cooling(&view.key) {
        return CronFireOutcome::DeferredCooling {
            cooling: CronCooling {
                reset_in: cooling.reset_in,
                org: cooling.org,
                model: cooling.model,
                tried: cooling.tried,
            },
        };
    }
    // Buffer by owner, then wake via resume: SpawnProject resumes the orchestrator,
    // whose reconnect re-spawns the persisted threads; each drains its own
    // bucket on connect.
    let slot = crate::SessionSlot::for_label(&view.org, &view.name, team_role);
    workspace.park_cron(&slot, cron, missed);
    match workspace.dispatch(Command::SpawnProject {
        project_name: project_name.to_owned(),
        launch_settings: SessionLaunchSettings::default(),
    }) {
        Ok(()) => CronFireOutcome::Delivered,
        Err(err) => {
            tracing::warn!(
                target: "forge_workspace::spawn",
                project = %project_name,
                error = ?err,
                "cron fire SpawnProject dispatch failed",
            );
            CronFireOutcome::DispatchFailed
        }
    }
}

/// The live session that fills the cron's slot in `view`: for an orchestrator
/// cron the running orchestrator (the first open session that is not a live
/// thread); for a thread cron the live thread with that label. `None`
/// when no session holds the slot.
fn live_cron_slot(
    workspace: &Arc<Workspace>,
    view: &crate::views::ProjectView,
    team_role: Option<&str>,
) -> Option<SessionSlot> {
    let live = workspace.list_live_threads(&view.key);
    let candidate = if let Some(label) = team_role {
        // **`live_thread_with_label`, not a bare label match**: a `Failed`
        // entry is kept by design and is NOT live, so a bare match picks a
        // slot whose session failed and drops the prompt into it.
        // `cron_slot_exists` beside this applies the same rule (#1208's
        // class, one resolver over).
        crate::threads::live_thread_with_label(&live, label).map(|w| w.slot.clone())
    } else {
        let slot = SessionSlot::orchestrator(&view.org, &view.name);
        workspace.session_is_pooled(&slot).then_some(slot)
    };
    // Only treat the owner as a live dispatch target once it has stamped
    // its session_id. A still-spawning owner (session_id None) would drop
    // a bare Command::Prompt, so fall through to the buffer-and-wake path
    // where its own Connected handler drains the owner-keyed buffer.
    let key = candidate?;
    workspace.domain_session_for(&key).filter(|d| d.lock().session_id.is_some()).map(|_| key)
}

/// Outcome of checking whether a cron's owner still exists to be woken.
enum CronOwnerCheck {
    /// The owner exists (the orchestrator, or a thread with a persisted row).
    Exists,
    /// The owner has a row, but the boot wave would skip it - a resume
    /// would have no directory to start in - so there is nothing to wake
    /// and nothing that would drain a parked prompt. Carries that
    /// directory for the fire's warning.
    CannotBeWoken { directory: std::path::PathBuf },
    /// Conclusively gone: the read succeeded and the label has no row in
    /// the session store.
    Absent,
    /// The durable-thread lookup could not read, so absence is unconfirmed.
    Unknown,
}

/// Whether a cron's slot still has a session that can be woken. An orchestrator's
/// does whenever its project does; a thread's does while its label has a
/// row AND that row can still start, since the boot wave is what
/// re-spawns it. A read failure yields [`CronOwnerCheck::Unknown`] so the
/// fire router leaves the cron rather than deleting a live slot's cron on
/// a transient hiccup.
fn cron_slot_exists(
    workspace: &Arc<Workspace>,
    view: &crate::views::ProjectView,
    team_role: Option<&str>,
) -> CronOwnerCheck {
    let Some(label) = team_role else {
        return CronOwnerCheck::Exists;
    };
    // A thread spawned this second is live before it is connected, and
    // `live_cron_slot` cannot address it until it stamps a session id on
    // connect. Its directory is being created along with it, so it is not
    // unwakeable: the fire parks and the thread's own Connected drains it.
    //
    // `live_thread_with_label`, not a bare label match: a `Failed` entry
    // is kept by design and is NOT live, so counting one would answer
    // "wakeable" for a thread the wave will never start - parking the fire
    // in the bucket this path exists to keep empty, with nothing left to
    // drain it.
    if crate::threads::live_thread_with_label(&workspace.list_live_threads(&view.key), label)
        .is_some()
    {
        return CronOwnerCheck::Exists;
    }
    match workspace.stored_thread_row(&view.key, label) {
        Ok(None) => CronOwnerCheck::Absent,
        Ok(Some(row)) => {
            // The tree this fire would wake the thread in is the one the
            // ROW records: a thread pointed at another directory starts
            // there, so its worktree (and its absence) is read there.
            let root = row.cwd.as_deref().map_or(view.path.as_path(), std::path::Path::new);
            let directory = crate::threads::thread_tag_dir(
                root,
                &row.label,
                matches!(row.is_git_repo, Some(true)),
            );
            let can_start = crate::threads::thread_row_can_start(
                root,
                &row.label,
                row.is_git_repo,
                row.session_id.is_some(),
            );
            if can_start {
                CronOwnerCheck::Exists
            } else {
                CronOwnerCheck::CannotBeWoken { directory }
            }
        }
        Err(_) => CronOwnerCheck::Unknown,
    }
}

/// Deliver a matched Gotify `notification` into `project` as a plain user
/// turn and emit its typed update beside it. When `team_role` names a
/// running team thread, deliver straight to it; otherwise deliver to the
/// project orchestrator - push the update and dispatch a `Command::PromptUnder` if
/// it's running, else park it for the target's slot and dispatch
/// `Command::SpawnProject`
/// (`SessionTask` drains + echoes on Connected via
/// `deliver_parked_gotify`). A team-thread subscription with NO live entry
/// falls through to orchestrator delivery (spawning the project brings the team
/// up); a live-but-not-yet-connected thread parks for its own label
/// instead. A project no longer in forge.toml is logged and skipped.
pub(crate) fn deliver_gotify_message(
    workspace: &Arc<Workspace>,
    project: &str,
    team_role: Option<&str>,
    notification: GotifyNotification,
) {
    // A team-thread subscription targets that thread. Once it's a live
    // entry the notification belongs to it, never the orchestrator - so handle
    // both the connected case (dispatch now) and the still-spawning case
    // (buffer on the thread's own DomainSession for its Connected drain)
    // here, and never fall through to the orchestrator below.
    if let Some(role) = team_role
        && let Some(thread_key) = team_thread_key(workspace, project, role)
    {
        let connected = workspace
            .domain_session_for(&thread_key)
            .is_some_and(|d| d.lock().session_id.is_some());
        if connected {
            // The typed update goes out beside the dispatch (mirrors
            // handle_deliver_peer_prompt); the row draws at the CLI's
            // `started`.
            let uuid = forge_sdk::request_id::next_prompt_id();
            push_gotify_notification_into_chat(workspace, &thread_key, &notification, &uuid);
            if let Err(err) = workspace.dispatch_workspace_prompt_under(
                &thread_key,
                notification.to_prose(),
                PromptSource::Gotify,
                &uuid,
            ) {
                tracing::warn!(
                    target: "forge_workspace::spawn",
                    project = %project,
                    role = %role,
                    error = ?err,
                    "gotify deliver to running team thread failed",
                );
                send_dispatch_turn_error(workspace, thread_key, &err);
            }
        } else {
            // Still spawning: park it for the thread's slot, drained by
            // its own first `Connected`.
            workspace.park_gotify(&thread_key, notification);
        }
        return;
    }

    let running_orchestrator =
        workspace.list_projects().into_iter().find(|v| v.name == project).and_then(|v| {
            let slot = SessionSlot::orchestrator(&v.org, &v.name);
            workspace.session_is_pooled(&slot).then_some(slot)
        });

    if let Some(target_key) = running_orchestrator {
        let uuid = forge_sdk::request_id::next_prompt_id();
        push_gotify_notification_into_chat(workspace, &target_key, &notification, &uuid);
        if let Err(err) = workspace.dispatch_workspace_prompt_under(
            &target_key,
            notification.to_prose(),
            PromptSource::Gotify,
            &uuid,
        ) {
            tracing::warn!(
                target: "forge_workspace::spawn",
                project = %project,
                error = ?err,
                "gotify deliver to running project failed",
            );
            send_dispatch_turn_error(workspace, target_key, &err);
        }
        return;
    }

    // Asleep: park it for the project's orchestrator and spawn the project (only
    // if it's a real forge.toml project).
    let Some(view) = workspace.find_project_view_by_name(project) else {
        tracing::warn!(
            target: "forge_workspace::spawn",
            project = %project,
            "gotify delivery target gone from forge.toml; skipping",
        );
        return;
    };

    workspace.park_gotify(&crate::SessionSlot::orchestrator(&view.org, &view.name), notification);

    if let Err(err) = workspace.dispatch(Command::SpawnProject {
        project_name: project.to_owned(),
        launch_settings: SessionLaunchSettings::default(),
    }) {
        tracing::warn!(
            target: "forge_workspace::spawn",
            project = %project,
            error = ?err,
            "gotify fire SpawnProject dispatch failed",
        );
    }
}

/// [`deliver_slack_block`]'s answer reduced to whether the block was handed
/// off whole - dispatched, routed, or parked for a destination that will
/// read it - for a test that only asks that.
#[cfg(test)]
pub(crate) fn deliver_slack_message(
    workspace: &Arc<Workspace>,
    project: &str,
    team_role: Option<&str>,
    messages: Vec<SlackMessage>,
) -> bool {
    matches!(
        deliver_slack_block(
            workspace,
            project,
            team_role,
            messages,
            // The routing these fixtures exercise does not turn on the class.
            forge_tools::slack::DeliveryClass::EveryReply,
        ),
        SlackDelivery::Committed { .. } | SlackDelivery::Held { .. }
    )
}

/// The class a delivered Slack block carried, recorded once per block.
///
/// **The record answers why a block stamped nothing**: the class is the
/// pump's pass snapshot; a MixedBlock or Single delivery records no
/// high-water, and this line names the class the block carried. It carries
/// the workspace label too, so a reader can tell which Slack workspace the
/// block came from. Its target is one the default log directives keep,
/// because the question is asked from a log a user reads without
/// configuring anything.
pub(crate) fn record_slack_delivery_class(
    workspace: &str,
    project: &str,
    team_role: Option<&str>,
    conversation: &str,
    class: forge_tools::slack::DeliveryClass,
    records: bool,
) {
    tracing::debug!(
        target: "forge_workspace::slack",
        event_name = "slack_delivery_class",
        %workspace,
        %project,
        ?team_role,
        %conversation,
        ?class,
        records,
        "a slack block's delivery class",
    );
}

/// The block-level hand-off: dispatch one conversation's or thread's block
/// to its destination session - now when that session is running, parked in
/// the slot's bucket when it is still spawning or asleep - and
/// report what this call itself handed over and whether another in-flight
/// hand-off already held part of the block, so a caller never advances a
/// shared cursor over a message whose outcome it does not know. Mirrors
/// [`deliver_gotify_message`], including its rule that a thread-owned
/// subscription falls through to the orchestrator only when the thread is gone
/// entirely: the despawn race (teardown removed its subscriptions first),
/// or a `Failed` entry, which is kept by design and is not live - a bucket
/// parked for one would never drain. The fall-through claims under the
/// thread's own dedupe key, so while the claim holds (its prompt starts) the
/// batch stays with the orchestrator and a durable thread that later
/// respawns does not re-receive it; a failed or expired park releases the
/// claim for re-offer, and a respawned thread is a delivery target again.
///
/// **The dedupe entries are claimed before the hand-off and released when
/// it fails**, rather than committed only on success: a re-run must skip
/// what was already handed over, and a failed hand-off must not suppress
/// re-delivery. Each successful early return (a thread spawned, an orchestrator
/// dispatched, a block parked) keeps the claim in flight, and only the
/// prompt's own start commits it; every early return that fails releases it
/// and answers [`SlackDelivery::Failed`], so the pump holds its cursor over
/// the batch and the next sweep re-runs it.
pub(crate) fn deliver_slack_block_with_corrections(
    workspace: &Arc<Workspace>,
    project: &str,
    team_role: Option<&str>,
    messages: Vec<SlackMessage>,
    class: forge_tools::slack::DeliveryClass,
    corrections: &[forge_tools::slack::SlackEditCorrection],
) -> SlackDelivery {
    fn outcome(dispatched: Vec<String>, held: Vec<String>) -> SlackDelivery {
        if held.is_empty() {
            SlackDelivery::Committed { dispatched }
        } else {
            SlackDelivery::Held { dispatched, held }
        }
    }
    // A sweep re-runs a batch after a 429, a failed watermark write or a
    // crash; the re-run must drop what was already handed over. A message
    // another hand-off holds in flight is NOT handed over: its outcome is
    // unknown, so the caller must hold its cursor over it.
    let Some(first) = messages.first() else {
        return SlackDelivery::Committed { dispatched: Vec::new() };
    };
    let conversation = first.conversation.clone();
    let workspace_label = first.workspace.clone();
    // **Claim in one lock.** The mention sweep and a conversation walk can
    // hold the same message at the same moment; a check here and a record
    // after the dispatch would let both pass and both deliver. A failed
    // hand-off below releases its claim.
    //
    // **The whole batch is kept for the floors**: the messages another
    // hand-off holds are not in `pending`, and their reply positions are what
    // this delivery's thread stamp must stop below (#3229).
    let batch = messages.clone();
    let (pending, held) = workspace.slack.slack_delivery_claim(project, team_role, messages);
    if pending.is_empty() {
        tracing::debug!(
            target: "forge_workspace::spawn",
            project = %project,
            conversation = %conversation,
            held = held.len(),
            "every message in this slack batch was already delivered or in flight",
        );
        return outcome(Vec::new(), held);
    }
    let dispatched: Vec<String> = pending.iter().map(|message| message.ts.clone()).collect();
    let prose = forge_tools::slack::bundle::to_prose(
        &pending,
        workspace.slack.slack_stale_after(&workspace_label),
        SystemTime::now(),
    );
    // **The class the pass matched, recorded now.** The pump decided it from
    // the subscription that delivered the block (or the walk's own read), so
    // a watch-mode change - or a second subscription on the same destination
    // - cannot change what this delivery carried. A claim can outlive both,
    // and its settlement stamps by this record (#3229).
    let thread_stamp = crate::handoff::ThreadStamp {
        records: class == forge_tools::slack::DeliveryClass::EveryReply,
        held_floors: crate::handoff::held_reply_floors(&batch, &held),
        // **The outstanding corrections the pass's read-through threads
        // owe**, carried so the prompt's start settles the shared edit
        // watermark under the full-coverage proof. Only an every-reply
        // block read its parents through; a MixedBlock or a mention
        // carries none and settles nothing (#3284, judge L2).
        corrections: if class == forge_tools::slack::DeliveryClass::EveryReply {
            corrections.to_vec()
        } else {
            Vec::new()
        },
    };
    // **The record can answer why a block stamped nothing.** The class is
    // the pump's pass snapshot; a MixedBlock or Single delivery records no
    // high-water, and this line names the class the block carried.
    record_slack_delivery_class(
        &workspace_label,
        project,
        team_role,
        &conversation,
        class,
        thread_stamp.records,
    );

    if let Some(role) = team_role
        && let Some(thread_key) = team_thread_key(workspace, project, role)
    {
        let connected = workspace
            .domain_session_for(&thread_key)
            .is_some_and(|d| d.lock().session_id.is_some());
        if connected {
            let uuid = forge_sdk::request_id::next_prompt_id();
            let claim = crate::handoff::SlackHeldDelivery {
                project: project.to_owned(),
                team_role: team_role.map(str::to_owned),
                messages: pending.clone(),
                thread_stamp,
            };
            match workspace.dispatch_workspace_prompt_claiming(
                &thread_key,
                prose.clone(),
                PromptSource::Slack,
                &uuid,
                Some(claim),
            ) {
                Ok(PromptDisposition::Routed) => {
                    // Echo only once the dispatch lands: a failed one answers
                    // `SlackDelivery::Failed` so the sweep re-runs the batch,
                    // and an echo pushed before it would paint the block
                    // twice for a turn the LLM sees once.
                    push_slack_message_into_chat(workspace, &thread_key, &prose, &uuid);
                    // **Accepted is not done.** The task owns the claim until
                    // the CLI starts the prompt: a swap that re-holds it, or
                    // a session that dies before starting it, must be able to
                    // give the message back. The cursor holds until that
                    // lifecycle settles it, so a release is re-offered rather
                    // than passed over (#3237).
                    return SlackDelivery::Held {
                        dispatched: Vec::new(),
                        held: dispatched.iter().cloned().chain(held).collect(),
                    };
                }
                Ok(PromptDisposition::Held) => {
                    // **A window holds it for the successor.** The claim stays
                    // in flight: the window's close commits it when the
                    // successor takes the prompt and releases it when nothing
                    // does, so the sweep either moves on later or re-offers
                    // the message (#3190). The cursor is told to hold, which
                    // is what keeps the release meaningful.
                    push_slack_message_into_chat(workspace, &thread_key, &prose, &uuid);
                    return SlackDelivery::Held {
                        dispatched: Vec::new(),
                        held: dispatched.iter().cloned().chain(held).collect(),
                    };
                }
                Err(err) => {
                    tracing::warn!(
                        target: "forge_workspace::spawn",
                        project = %project,
                        role = %role,
                        error = ?err,
                        "slack deliver to running team thread failed",
                    );
                    send_dispatch_turn_error(workspace, thread_key, &err);
                    // **The claim is the dispatcher's to settle.** It
                    // recorded the claim before routing and gives it back on
                    // its own Err; a release here would remove a claim taken
                    // by a concurrent sweep in between (#3225, M1).
                    return SlackDelivery::Failed;
                }
            }
        }
        // Still spawning: the claim stays in flight - the sweep must not
        // re-run it, and must hold its cursor rather than advance over a
        // message nothing has run - and the batch is parked for the thread's
        // slot, drained by its own first `Connected`. The slot carries the
        // thread's own org and project, so a project dropped from forge.toml
        // since its spawn still keys correctly. **The park carries the stored
        // identity and the pump's thread stamp**, so the drain commits and
        // stamps exactly the marks this pass decided (#3225, C; #3284).
        let held_ts: Vec<String> = dispatched.iter().cloned().chain(held).collect();
        workspace.run_slack_park_gate();
        let refused = workspace.park_slack_for_live_thread(
            &thread_key,
            crate::parked::ParkedSlack {
                project: project.to_owned(),
                team_role: team_role.map(str::to_owned),
                messages: pending,
                thread_stamp,
            },
        );
        if let Some(batch) = refused {
            // **The thread's entry left between the lookup and the park**
            // (a close's teardown): no bucket would drain, so the claim goes
            // back and the sweep re-offers the batch rather than leaving its
            // marks in flight and the cursor pinned (#3284, judge L3).
            workspace.slack.slack_delivery_release(
                &batch.project,
                batch.team_role.as_deref(),
                &batch.messages,
            );
            return SlackDelivery::Failed;
        }
        return SlackDelivery::Held { dispatched: Vec::new(), held: held_ts };
    }

    let running_orchestrator =
        workspace.list_projects().into_iter().find(|v| v.name == project).and_then(|v| {
            let slot = SessionSlot::orchestrator(&v.org, &v.name);
            workspace.session_is_pooled(&slot).then_some(slot)
        });

    if let Some(target_key) = running_orchestrator {
        let uuid = forge_sdk::request_id::next_prompt_id();
        let claim = crate::handoff::SlackHeldDelivery {
            project: project.to_owned(),
            team_role: team_role.map(str::to_owned),
            messages: pending.clone(),
            thread_stamp,
        };
        match workspace.dispatch_workspace_prompt_claiming(
            &target_key,
            prose.clone(),
            PromptSource::Slack,
            &uuid,
            Some(claim),
        ) {
            Ok(PromptDisposition::Routed) => {
                // Echo after the dispatch lands, so the sweep's re-run of a
                // failed delivery does not paint a second block for the same
                // batch.
                push_slack_message_into_chat(workspace, &target_key, &prose, &uuid);
                // Accepted is not done: the task owns the claim until the CLI
                // starts the prompt, and the cursor holds until then (#3237).
                SlackDelivery::Held {
                    dispatched: Vec::new(),
                    held: dispatched.iter().cloned().chain(held).collect(),
                }
            }
            Ok(PromptDisposition::Held) => {
                // Held for the successor; the window's close settles the
                // claim, exactly as on the thread arm.
                push_slack_message_into_chat(workspace, &target_key, &prose, &uuid);
                SlackDelivery::Held {
                    dispatched: Vec::new(),
                    held: dispatched.iter().cloned().chain(held).collect(),
                }
            }
            Err(err) => {
                tracing::warn!(
                    target: "forge_workspace::spawn",
                    project = %project,
                    error = ?err,
                    "slack deliver to running project failed",
                );
                send_dispatch_turn_error(workspace, target_key, &err);
                // **The claim is the dispatcher's to settle.** It recorded
                // the claim before routing and gives it back on its own Err;
                // a release here could remove a new claim taken by a
                // concurrent sweep in between (#3225, M1).
                SlackDelivery::Failed
            }
        }
    } else {
        // Asleep: park it for the project's orchestrator and spawn the project (only
        // if it's a real forge.toml project). A target missing from
        // forge.toml answers `SlackDelivery::Failed` having released its
        // claim: the sweep re-runs it, and delivery resumes if the project
        // returns or the subscription is removed - the pump sees a decision,
        // not a silent drop.
        let Some(view) = workspace.find_project_view_by_name(project) else {
            tracing::warn!(
                target: "forge_workspace::spawn",
                project = %project,
                "slack delivery target gone from forge.toml; leaving it for the next sweep",
            );
            workspace.slack.slack_delivery_release(project, team_role, &pending);
            return SlackDelivery::Failed;
        };

        // **The park carries the stored identity and the pump's stamp.** A
        // fall-through delivery for a subscription's team role is parked on
        // the project's orchestrator slot, so the drain and the release must
        // key from the subscription's role, never from the slot it landed on
        // (#3225, C, M1). The marks stay in flight: the sweep holds its
        // cursor, and only the parked prompt's start commits them (#3284).
        let held_ts: Vec<String> = dispatched.iter().cloned().chain(held).collect();
        workspace.park_slack(
            &crate::SessionSlot::orchestrator(&view.org, &view.name),
            crate::parked::ParkedSlack {
                project: project.to_owned(),
                team_role: team_role.map(str::to_owned),
                messages: pending,
                thread_stamp,
            },
        );

        if let Err(err) = workspace.dispatch(Command::SpawnProject {
            project_name: project.to_owned(),
            launch_settings: SessionLaunchSettings::default(),
        }) {
            tracing::warn!(
                target: "forge_workspace::spawn",
                project = %project,
                error = ?err,
                "slack fire SpawnProject dispatch failed",
            );
            // **A dispatch that never reached the spawner is not a park.** No
            // session is coming to drain the bucket, so the slot's expiry
            // releases the claim for the sweep to re-offer instead of
            // pinning the slot until a later spawn or a restart (#3284).
            release_unspawned_park(workspace, &view.org, &view.name);
            return SlackDelivery::Failed;
        }
        SlackDelivery::Held { dispatched: Vec::new(), held: held_ts }
    }
}

/// Withdraw a park whose spawn dispatch never reached the dispatcher.
///
/// No session is coming to drain the bucket, so the slot's expiry releases
/// the claim for the sweep to re-offer rather than pinning the slot until a
/// later spawn or a restart (#3284). Its own fn so the defensive arm - the
/// command bus accepting every `SpawnProject` today - is still pinned by a
/// test.
fn release_unspawned_park(workspace: &Arc<Workspace>, org: &str, project: &str) {
    let slot = crate::SessionSlot::orchestrator(org, project);
    workspace
        .expire_parked_for_slot(&slot, crate::peers::PeerFailureReason::TargetConnectionFailed);
}

/// [`deliver_slack_block_with_corrections`] with no outstanding set, for the
/// fixtures whose block carries no read-through thread. Fixtures only:
/// production goes through the seam, which always passes the pass's set.
#[cfg(test)]
pub(crate) fn deliver_slack_block(
    workspace: &Arc<Workspace>,
    project: &str,
    team_role: Option<&str>,
    messages: Vec<SlackMessage>,
    class: forge_tools::slack::DeliveryClass,
) -> SlackDelivery {
    deliver_slack_block_with_corrections(workspace, project, team_role, messages, class, &[])
}

/// The team thread labelled `label` in `project`, if a LIVE entry
/// exists - regardless of whether it has finished connecting. The
/// caller checks connectedness to decide dispatch-vs-buffer.
///
/// A `Failed` entry is kept by design (its tombstone row stays
/// visible) but is not live: the thread has no session to drain a
/// bucket and no spawn coming to make one, so it is not a delivery
/// target - parking for its slot is the bucket nothing drains, whose
/// contents land as fresh turns whenever the thread is next opened.
fn team_thread_key(workspace: &Arc<Workspace>, project: &str, label: &str) -> Option<SessionSlot> {
    let view = workspace.list_projects().into_iter().find(|v| v.name == project)?;
    crate::threads::live_thread_with_label(&workspace.list_live_threads(&view.key), label)
        .map(|w| w.slot.clone())
}

/// Emit a typed `PeerEnvelopeAppended` carrying the envelope's typed fields
/// beside the row the CLI's `started` draws. The row itself is the session
/// task's; this update is not a row's carrier except for the delivery-failure
/// notice, whose `delivery_turn` arm still forges one.
pub(crate) fn push_peer_user_turn_into_chat(
    workspace: &Workspace,
    target_key: &SessionSlot,
    wrapped: &WrappedPrompt,
    uuid: &str,
) {
    let _ = workspace.update_sender().send(SessionUpdate::PeerEnvelopeAppended {
        key: target_key.clone(),
        wrapped: wrapped.clone(),
        uuid: uuid.to_owned(),
    });
}

/// Emit a typed `GotifyNotificationAppended` carrying the notification's
/// fields beside the row the CLI's `started` draws. Mirrors
/// [`push_peer_user_turn_into_chat`].
pub(crate) fn push_gotify_notification_into_chat(
    workspace: &Workspace,
    target_key: &SessionSlot,
    notification: &GotifyNotification,
    uuid: &str,
) {
    let _ = workspace.update_sender().send(SessionUpdate::GotifyNotificationAppended {
        key: target_key.clone(),
        notification: notification.clone(),
        uuid: uuid.to_owned(),
    });
}

/// Emit a typed `SlackMessageAppended` carrying the delivered prose beside
/// the row the CLI's `started` draws. Mirrors
/// [`push_gotify_notification_into_chat`].
pub(crate) fn push_slack_message_into_chat(
    workspace: &Workspace,
    target_key: &SessionSlot,
    prose: &str,
    uuid: &str,
) {
    let _ = workspace.update_sender().send(SessionUpdate::SlackMessageAppended {
        key: target_key.clone(),
        prose: prose.to_owned(),
        uuid: uuid.to_owned(),
    });
}

/// The caller-facing refusal for an at-cap thread spawn. One source so
/// the classifier pin in the facade tests tracks the real text.
pub(crate) fn thread_limit_reached_message(project: &str, live: usize, cap: usize) -> String {
    let threads = if live == 1 { "thread" } else { "threads" };
    format!(
        "thread limit reached: project '{project}' has {live} {threads} live and its cap is {cap} (the project's max_threads in forge.toml, default {}); despawn one first, or raise/remove max_threads",
        crate::config::DEFAULT_MAX_THREADS_PER_PROJECT
    )
}

/// The refusal for a spawn whose tree resolves to a project `forge.toml`
/// declares (D3). One source: the facade refuses with it before it
/// ensures anything, and the handler refuses with it as the shared core
/// both dispatch sources pass through.
///
/// The sentence interpolates a project NAME, which is whatever a project
/// is called - "worktree" included - and the classifier scans this text
/// for exactly that word. What keeps it a dispatch failure is the
/// classifier's own guard on the phrase "which forge.toml declares",
/// which sits ahead of the name in both arms.
pub(crate) fn known_project_refusal(known: &str, own: &str) -> String {
    if known == own {
        format!(
            "this thread's tree is inside '{known}', which forge.toml declares - your own \
             project, which a thread of it already runs in by default; omit `cwd`"
        )
    } else {
        format!(
            "this thread's tree is inside the project '{known}', which forge.toml declares; a \
             declared project is driven by its own agent - message that project's agent \
             instead of pointing a thread at its tree"
        )
    }
}

/// The per-thread half of a spawn request, bundled so a caller cannot
/// transpose `kick` with `resume_kick` - both are `Option<String>` and
/// the mistake is silent.
pub(crate) struct ThreadSpawnArgs {
    pub label: String,
    pub charter: String,
    pub kick: Option<String>,
    pub resume_kick: Option<String>,
    pub interactive: bool,
    /// The validated MCP-family allowlist from `agents__spawn`; `None`
    /// or empty means every family.
    pub mcp_families: Option<Vec<String>>,
    /// The tree this spawn runs the thread in, resolved to its repo root
    /// by the facade (or, on a boot re-spawn, taken from the row): `None`
    /// means the project's own path.
    pub cwd: Option<String>,
    /// The engine this spawn's own `engine` argument stated, if any. It
    /// outranks the project's key and the org's; `None` falls through to
    /// them, or - on a resume of a thread whose row records one - to the
    /// engine that thread was spawned with.
    pub engine: Option<forge_agent::client::Engine>,
}

/// The charter a spawned thread's prompt carries: the stored text plus
/// the withheld-family lines for the EFFECTIVE set - the same config
/// gate the tool build applies, so the prompt and the tools cannot
/// disagree about a family.
fn spawn_prompt_charter(
    charter: &str,
    families: Option<&[String]>,
    systemone_available: bool,
    voice_available: bool,
    vault_available: bool,
) -> String {
    charter_with_withheld_families(
        charter,
        &crate::mcp::effective_mcp_families(
            families,
            systemone_available,
            voice_available,
            vault_available,
        ),
    )
}

/// The thread's prompt charter: the stored text plus one line per
/// withheld MCP family. The row keeps the RAW charter - these lines are
/// composed per spawn from the current selection, so they can neither
/// duplicate across re-spawns nor outlive a revision.
fn charter_with_withheld_families(
    charter: &str,
    families: &std::collections::BTreeSet<crate::mcp::McpFamily>,
) -> String {
    let lines = crate::mcp::withheld_family_lines(families);
    if lines.is_empty() {
        return charter.to_owned();
    }
    let mut text = String::with_capacity(
        charter.len() + lines.iter().map(|line| line.len() + 1).sum::<usize>(),
    );
    text.push_str(charter);
    for line in lines {
        text.push('\n');
        text.push_str(line);
    }
    text
}

/// What the spawn reply echoes as the thread's families: the selection
/// resolved (which always carries `review`), canonicalised into wire
/// order. `None` when it means every family, the wire's own spelling of
/// that - so a narrowed thread's reply names review beside the families
/// its row listed, and an unnarrowed one still reads as every family.
fn granted_families(stored: Option<&[String]>) -> Option<Vec<String>> {
    let stored = stored?;
    let resolved = crate::mcp::resolve_mcp_families(Some(stored));
    if resolved == crate::mcp::McpFamily::all() {
        return None;
    }
    Some(resolved.into_iter().map(|family| family.as_str().to_owned()).collect())
}

/// Handle a `Command::SpawnThread`: insert a `Spawning` thread entry
/// in `live_threads[project_key]`, dispatch a spawn for the id the
/// thread will run under (or the id being resumed) with the charter
/// threaded onto `SessionLaunchSettings`, then reply on `return_to`
/// with that id and the tag value. The Connected handler in
/// `session_task::translate_event` writes the actual JSONL tag row
/// and transitions the entry from Spawning to Running (or rolls back
/// on tag-write failure).
///
/// The reply's session id is informational: the LLM's `agents__spawn`
/// caller addresses the thread by label, not by id, and logs the id to
/// have a stable handle on the row.
pub(crate) fn handle_spawn_thread(
    workspace: &Arc<Workspace>,
    project_key: ProjectKey,
    args: ThreadSpawnArgs,
    spawned_by: SessionSlot,
    resume_existing: Option<&str>,
    from_boot_respawn: bool,
    return_to: tokio::sync::oneshot::Sender<Result<ThreadSpawnReply, String>>,
) {
    let ThreadSpawnArgs {
        label,
        charter,
        kick,
        resume_kick,
        interactive,
        mcp_families,
        cwd,
        engine,
    } = args;
    let label = label.as_str();
    let resume_kick = resume_kick.as_deref();
    // **The label rules belong to this handler, not only to the tool.** The
    // command bus and the socket pass-through reach it without the MCP
    // facade's own validation, and a `orchestrator` label there collides with the
    // orchestrator's slot while a slash desynchronises forge's worktree path and
    // branch from claude's rewritten pair (#1682, #1603). Nothing is minted
    // or probed before this refusal.
    if let Err(refusal) = crate::mcp::threads::facade::validate_thread_label(label) {
        let _ = return_to.send(Err(refusal.message()));
        return;
    }
    // Verify the project exists before minting the thread's id. A thread
    // that already has a row takes its git-repo-ness from that row: it is
    // the flag the launchpad and the boot wave read to decide whether the
    // directory this spawn would enter is there, so probing again here
    // could compose a different cwd than the one they cleared. Only a
    // first spawn probes the project path - a blocking FS call,
    // deliberately BEFORE the live_threads critical section below so it
    // never widens the dedup window. Either way the result feeds both the
    // ThreadEntry flag and the `--worktree` extra-arg thread ing below.
    let projects = workspace.list_projects();
    let Some(view) = projects.iter().find(|v| v.key == project_key) else {
        let _ = return_to.send(Err(format!("project not found: {}", project_key.as_str())));
        return;
    };
    // The tree this spawn runs the thread in: the resolved root the facade
    // resolved (or the boot wave took off the row), else the project's own
    // path. Every probe below and every path composed from it reads the
    // same root, so the entry, the row and the CLI cannot disagree about
    // where the thread lives.
    let root = cwd.as_deref().map_or_else(|| view.path.clone(), std::path::PathBuf::from);
    // D3: a tree inside a project `forge.toml` declares is driven by that
    // project's own agent, so the spawn is refused here - before the label
    // is reserved, before the obstruction probe and before the row is
    // written, so nothing at all is minted for a spawn that cannot run.
    // The sentence names the project as the door; the classifier reads it
    // as a dispatch failure by its own phrase guard, which see.
    if cwd.is_some()
        && let Some(known) = workspace.project_name_for_resolved_path(&root.to_string_lossy())
    {
        let reason = known_project_refusal(&known, &view.name);
        tracing::warn!(
            target: "forge_workspace::spawn",
            event_name = "thread_spawn_refused_known_project",
            project = %project_key.as_str(),
            label = %label,
            tree = %root.display(),
            known_project = %known,
            "the thread's tree resolves to a declared project, so the spawn is refused",
        );
        let _ = return_to.send(Err(reason));
        return;
    }
    let is_git = if cwd.is_some() {
        // A stated tree answers for itself: the row's recorded gitness
        // belongs to the directory the row names, which is not this one.
        forge_env::worktree::is_git_repo(&root)
    } else {
        workspace
            .recorded_thread_is_git_repo(&project_key, label)
            .unwrap_or_else(|error| {
                tracing::warn!(
                    target: "forge_workspace::spawn",
                    event_name = "thread_row_gitness_unreadable",
                    project = %project_key.as_str(),
                    label = %label,
                    %error,
                    "reading the thread's recorded gitness failed; probing the project path, \
                     which may compose a different directory than the row names",
                );
                None
            })
            .unwrap_or_else(|| forge_env::worktree::is_git_repo(&root))
    };

    // The tree this thread runs in: the CLI's location under the base
    // checkout.
    let worktree_path = is_git.then(|| crate::threads::thread_tag_dir(&root, label, true));

    // Hold the composed path for the whole spawn, so the claim taken and
    // the registry insert cannot be separated by another project's spawn
    // or by a despawn removing the tree this one is entering. Re-entrant
    // with a resume facade's pre-ensure claim.
    let _claim = match worktree_path.as_ref() {
        Some(path) => match workspace.claim_worktree(
            path,
            &project_key,
            label,
            crate::workspace::WorktreeOp::Spawn,
        ) {
            Ok(claim) => Some(claim),
            Err(refusal) => {
                tracing::warn!(
                    target: "forge_workspace::spawn",
                    event_name = "thread_spawn_refused_worktree_claimed",
                    project = %project_key.as_str(),
                    label = %label,
                    tree = %root.display(),
                    reason = %refusal,
                    "the thread's worktree is in use, so the spawn is refused",
                );
                let message = if refusal.is_transient() {
                    refusal.to_string()
                } else {
                    format!(
                        "this thread's worktree cannot be shared: {refusal}; spawn under a \
                         different label"
                    )
                };
                let _ = return_to.send(Err(message));
                return;
            }
        },
        None => None,
    };

    // The composed worktree is repository-global, so a label can name a
    // tree that already belongs to another project - its own checkout, or
    // another project's thread's worktree. Reusing it would put two
    // sessions in one tree and hand the later despawn the power to delete
    // it; refuse before anything is minted.
    if let Some(collision) = worktree_path.as_ref().and_then(|dir| {
        workspace.worktree_collision(dir, &project_key, label, crate::workspace::WorktreeOp::Spawn)
    }) {
        tracing::warn!(
            target: "forge_workspace::spawn",
            event_name = "thread_spawn_refused_shared_worktree",
            project = %project_key.as_str(),
            label = %label,
            tree = %root.display(),
            reason = %collision,
            "the thread's worktree is shared with another project, so the spawn is refused",
        );
        let message = if collision.is_transient() {
            collision.to_string()
        } else {
            format!(
                "this thread's worktree cannot be shared: {collision}; spawn under a different \
                 label"
            )
        };
        let _ = return_to.send(Err(message));
        return;
    }

    // The pool key a fresh thread spawns under: an id minted here and
    // recorded under the thread's slot before the child starts, so the
    // pool, the registry entry, the gateway binding and the CLI's own
    // `--session-id` all name the same string and nothing has to move on
    // `Connected`. A resume keys on the id being resumed instead.
    // The thread's slot, and the id it runs under. A fresh spawn mints
    // and records the id here; a resume adopts the one being resumed, so
    // the row names the occupant the child will actually run as.
    //
    // **A task-less fresh start may still name its explicit id** (a
    // handoff's `NewSession`): the marker tells this spawn apart from an
    // explicit `/resume` of the stored conversation, which carries an id
    // too but continues the same occupant.
    let fresh_start = resume_existing
        .is_some_and(|id| workspace.take_fresh_thread_start(&project_key, label, id));
    let is_resume = resume_existing.is_some() && !fresh_start;
    let slot = SessionSlot::thread(&view.org, &view.name, label);
    let session_id = match resume_existing {
        Some(resuming) => forge_primitives::SessionId::new(resuming),
        None => forge_primitives::SessionId::new(uuid::Uuid::new_v4().to_string()),
    };
    let tag = forge_primitives::thread_tag(label);

    // Insert ThreadEntry as Spawning BEFORE the agent spawn so the
    // Connected handler can find the entry via thread_lookup_for_session
    // when it fires (thread_lookup_for_session reads live_threads).
    //
    // On the resume path `needs_tag` is false - the tag is already on
    // disk in the JSONL (the orchestrator Connected hook only resumes sessions
    // whose tag matches `forge:thread:<label>` so this invariant is
    // guaranteed by the caller).
    //
    // The entry is keyed by the thread's slot, and carries the id it
    // runs under: a fresh one was minted above and recorded below, once
    // the guard admits the spawn, so the pool, the registry and the
    // child's `--session-id` start in agreement. That agreement does not
    // hold for the whole life: the CLI can adopt another id at `Connected`,
    // or a `/clear` can replace the occupant, and `note_thread_session_id`
    // rewrites `session_id` to mirror it. The agent's session id mirrors
    // whatever the CLI adopted, so the spawn's stable identity is the nonce
    // minted here, which no rewrite touches.
    let spawn_nonce = workspace.next_spawn_nonce();
    let entry = crate::threads::ThreadEntry {
        label: label.to_owned(),
        charter: charter.clone(),
        slot: slot.clone(),
        session_id: Some(session_id.clone()),
        spawn_nonce,
        status: forge_primitives::ThreadLiveness::Spawning,
        spawned_at: std::time::SystemTime::now(),
        spawned_by,
        needs_tag: !is_resume,
        is_git_repo_at_spawn: is_git,
        cwd: cwd.as_deref().map(std::path::PathBuf::from),
        diagnostic: None,
        kick,
    };
    // Label uniqueness AND the project's thread cap, enforced atomically
    // at this shared core so neither dispatch source - the boot
    // re-spawn or an MCP `agents__spawn` - can double-insert and fork
    // two subprocesses onto one worktree, or overshoot the cap on
    // genuinely-concurrent dispatches. The cap is per project: the
    // project's `max_threads` override, else the
    // default. Boot re-spawns pass no cap: they restore persisted
    // threads the user already had, and their spawn reply is dropped,
    // so a refusal there could never reach a caller.
    let cap = (!from_boot_respawn).then(|| {
        workspace
            .project_for_key(&project_key)
            .and_then(|project| project.max_threads)
            .unwrap_or(crate::config::DEFAULT_MAX_THREADS_PER_PROJECT)
    });
    let superseded = match workspace.insert_live_thread_if_label_absent(
        &project_key,
        entry.clone(),
        cap,
    ) {
        Ok(superseded) => superseded,
        Err(refusal) => {
            match refusal {
                LiveThreadRefusal::LabelLive(existing) => {
                    let existing_session = existing.display();
                    tracing::debug!(
                        target: "forge_workspace::spawn",
                        project = %project_key.as_str(),
                        label = %label,
                        %existing_session,
                        "spawn_thread: label already live; skipping duplicate spawn",
                    );
                    let _ = return_to.send(Err(format!(
                            "a thread labeled '{label}' is already live (session {existing_session}); message it with agents__send_message or close it first (one live thread per label)"
                        )));
                }
                LiveThreadRefusal::CleanupPending => {
                    tracing::info!(
                        target: "forge_workspace::spawn",
                        project = %project_key.as_str(),
                        label = %label,
                        "spawn_thread: refused, the label's previous despawn is still cleaning up",
                    );
                    // No "worktree" in this sentence, and no interpolated
                    // label either (a label may carry the word): the facade's
                    // failure classifier routes that word to a
                    // worktree-creation failure, which is not what happened.
                    let _ = return_to.send(Err(
                            "this label's previous despawn is still cleaning up; retry once it finishes"
                                .to_owned(),
                        ));
                }
                LiveThreadRefusal::AtCap { live, cap } => {
                    tracing::info!(
                        target: "forge_workspace::spawn",
                        project = %project_key.as_str(),
                        label = %label,
                        live,
                        cap,
                        "spawn_thread: refused, at the concurrent thread cap",
                    );
                    let _ = return_to.send(Err(thread_limit_reached_message(
                        project_key.as_str(),
                        live,
                        cap,
                    )));
                }
            }
            return;
        }
    };
    // The thread's directory is not optional, and claude's `--worktree
    // <label>` creation is not a check: when it does nothing (measured:
    // the derived branch is already checked out in another worktree),
    // the session starts anyway and the thread reads live with nowhere to
    // work. Ask git what creation would be refused for, and refuse the
    // spawn here instead - before the row is written and before any
    // subprocess exists - leaving claude to create the worktree as it
    // always has.
    if is_git
        && !is_resume
        && let Some(obstacle) = forge_env::worktree::worktree_creation_obstacle(
            &root,
            label,
            &crate::threads::thread_tag_dir(&root, label, true),
        )
    {
        tracing::warn!(
            target: "forge_workspace::spawn",
            event_name = "thread_spawn_refused_no_worktree",
            project = %project_key.as_str(),
            label = %label,
            %obstacle,
            "a worktree cannot be created for this thread where it would have to run, so the \
             spawn is refused rather than started with nowhere to work",
        );
        // A boot re-spawn's reply is dropped, so rolling the entry back
        // would leave the row listed and nothing running with the reason
        // nowhere on screen. It keeps the entry as the visible failure the
        // async spawn failures leave instead; every caller that DOES hear
        // the reply gets the rollback, so nothing half-live is left behind.
        if from_boot_respawn {
            crate::workspace::transition_thread_to_failed(
                workspace,
                &project_key,
                &slot,
                entry.spawn_nonce,
                Some(obstacle.clone()),
            );
        } else {
            let _ = workspace.roll_back_spawn(&project_key, label, &slot, spawn_nonce, superseded);
            // The refused entry is gone, so anything parked for its slot is
            // released for re-offer (#3284).
            workspace.expire_parked_for_slot(
                &slot,
                crate::peers::PeerFailureReason::TargetConnectionFailed,
            );
        }
        // The row is rolled back or marked Failed and no session task was
        // built, so the seat's cached vault approvals clear here, fenced on
        // a live replacement being absent.
        workspace.clear_vault_seat_approvals_after_failed_attempt(&slot);
        // The obstacle text reads as one sentence, so the MCP tool's
        // "worktree creation failed:" label lands on top of it as one
        // statement rather than two.
        let _ = return_to.send(Err(obstacle));
        return;
    }
    // The row is the whole registry entry a boot re-spawns from, so it
    // carries the spawn args alongside the id rather than leaving them in
    // memory. One path writes it for both spawns and re-spawns; what a
    // re-spawn must not restate is the `kick` handled just below.
    //
    // AFTER the guard above, which is the point of the order: both
    // refusals return without spawning, and a row written first would
    // outlive them. A refused duplicate would have overwritten the
    // RUNNING thread's row with a fresh id and the new args, so the next
    // boot would resume an id no session ever ran under; an at-cap
    // refusal would leave a row the boot re-spawn wave picks up with no
    // cap, bringing back a thread the caller was told does not exist.
    // The row's `kick` is the thread's first turn, which only a first
    // spawn states. A resume's live kick is the restart note (or the row's
    // `resume_kick`) when the seat was working - a turn in flight, a prompt
    // queued, or background work - decided upstream from the pre-spawn row
    // - and writing that here would make it the thread's opening turn on
    // every later `--new` re-spawn.
    let kick_field = if is_resume { None } else { entry.kick.as_deref() };
    // The stored-selection contract, mirrored exactly by `families`
    // below so the reply, the running surface and the row cannot
    // disagree: a re-spawn stating nothing adopts the stored value; a
    // stated list is a revision; a fresh spawn stating nothing means
    // every family, which writes as absence.
    let resume_like = is_resume || from_boot_respawn;
    // The thread's engine, in precedence order: what this spawn stated,
    // else - on a resume or boot re-spawn - the engine its row already
    // recorded, so the thread comes back on the binary it was spawned
    // with even after the project's key moved. A fresh spawn stating
    // nothing resolves nothing, and the project's key answers exactly as
    // it always has. `cli` is a value here, not an absence: a thread told
    // to run the CLI must stay on it.
    let resolved_engine = match engine {
        Some(stated) => Some(stated),
        None if resume_like => {
            workspace.recorded_thread_engine(&project_key, label).unwrap_or_else(|error| {
                tracing::warn!(
                    target: "forge_workspace::spawn",
                    event_name = "thread_row_engine_unreadable",
                    project = %project_key.as_str(),
                    label = %label,
                    %error,
                    "reading the thread's recorded engine failed; resolving the project's key",
                );
                None
            })
        }
        None => None,
    };
    let families_field: Option<&[String]> = if resume_like && mcp_families.is_none() {
        None
    } else {
        Some(mcp_families.as_deref().unwrap_or(&[]))
    };
    let durability_warning = match workspace.record_thread_row(
        &project_key,
        label,
        session_id.as_str(),
        &charter,
        kick_field,
        resume_kick,
        interactive,
        crate::threads::ThreadTree {
            is_git_repo: is_git,
            // What the spawn resolved, written verbatim: a stated tree is
            // the row's durable handle to where the JSONL lives, and a
            // spawn that stated none records none.
            cwd: cwd.clone(),
        },
        families_field,
        resolved_engine,
    ) {
        Ok(()) => None,
        Err(error) => {
            tracing::warn!(
                target: "forge_workspace::spawn",
                project = %project_key.as_str(),
                label = %label,
                %error,
                "recording the thread's row failed; it will not survive a restart",
            );
            Some(format!(
                "recording this thread for durability failed ({error}); it will not survive a forge restart"
            ))
        }
    };
    try_emit(
        workspace,
        "spawn_thread::ThreadStatusChanged::Added",
        SessionUpdate::ThreadStatusChanged {
            project_key: project_key.clone(),
            action: ThreadStatusAction::Added,
            status: entry.to_status(),
        },
    );

    // Spawn the fresh session under the picked account. The charter
    // is threaded onto SessionLaunchSettings.charter; the spawn path
    // (forge_sdk_worker::build_options_with_callback) appends it to
    // the system prompt via --append-system-prompt. `extra_args`
    // carries `("worktree", Some(label))` for git-repo projects so
    // claude forks a worktree at `<base>/.claude/worktrees/<label>/`,
    // `base` being the repo's canonical root (#2460).
    //
    // Resume path: `SessionTarget::Session` reads the original cwd
    // from the catalog (Workspace::session_cwd_for) so claude lands
    // back in the worktree it was first spawned in. If the worktree
    // dir was removed out-of-band, claude's spawn fails and the
    // existing ConnectionFailed surface (workspace.rs:570) reports
    // it - we don't silently fall back to fresh-spawn (that would
    // lose state without warning).
    // The selection this spawn composes from: a stated argument wins (a
    // resume stating one is a revision); otherwise a resume or boot
    // re-spawn adopts the row; a fresh spawn with nothing stated means
    // every family.
    let families = if mcp_families.is_some() {
        mcp_families.clone()
    } else if resume_like {
        workspace.recorded_thread_mcp_families(&project_key, label).unwrap_or_else(|error| {
            tracing::warn!(
                target: "forge_workspace::spawn",
                event_name = "thread_row_families_unreadable",
                project = %project_key.as_str(),
                label = %label,
                %error,
                "reading the thread's recorded mcp families failed; \
                 composing the full surface",
            );
            None
        })
    } else {
        None
    };
    let settings = SessionLaunchSettings {
        charter: Some(spawn_prompt_charter(
            &charter,
            families.as_deref(),
            workspace.systemone.read().is_some(),
            workspace.voice_enabled(),
            workspace.vault.read().is_some(),
        )),
        extra_args: build_thread_extra_args(is_git, label, interactive),
        ..Default::default()
    };
    let target = if is_resume {
        SessionTarget::Session(slot.clone())
    } else {
        SessionTarget::FreshInProject {
            slot: slot.clone(),
            // The same resolved root the row and the entry carry, so the
            // child starts where they say it runs.
            cwd: cwd.as_deref().map(std::path::PathBuf::from),
        }
    };
    // **A fresh spawn starts with an empty approval cache.** A crashed
    // occupant's exit keeps the seat's cached vault read approvals for its
    // heal resume; a fresh (non-resume) spawn admitted for the same label
    // is a replacement occupant, not that resume, so it must not inherit
    // them. The clear rides the successor's registration in
    // `get_agent_handle_at_key`, under the pool lock, so a dying occupant
    // that still owns the slot at admission cannot fence it off. A heal's
    // resume spawn keeps them.
    let freshness = if is_resume {
        crate::workspace::SpawnFreshness::Resume
    } else {
        crate::workspace::SpawnFreshness::Fresh
    };
    match workspace.get_agent_handle_at_key(
        target,
        settings,
        None,
        &crate::protocol::SpawnRole::Thread {
            label: label.to_owned(),
            // The same predicate the synchronous rollback below deletes
            // under: a resume and a boot re-spawn adopt a row that was
            // already there, so only a spawn that minted this one may
            // take it away.
            wrote_row: !is_resume && !from_boot_respawn,
            mcp_families: families.clone(),
            // What this thread's launch runs on when its own record named
            // an engine: the cold spawn stamp reads it in place of the
            // project's key.
            engine: resolved_engine,
        },
        // A thread spawn is an opening door like the orchestrator's: it starts the
        // seat it names.
        true,
        freshness,
    ) {
        Ok(handle) => {
            tracing::info!(
                target: "forge_workspace::spawn",
                project = %project_key.as_str(),
                label = %label,
                slot = %slot.display(),
                "spawn dispatched for thread"
            );
            // Best-effort, like the orchestrator's: the profile is up before the
            // thread's first browser call rather than because of it.
            warm_browser_seat(workspace, &slot);
            // The walk lands on a saturated or bailed account only when
            // nothing else in the pin declares the project's model, so
            // the orchestrator hears about it at spawn rather than when the
            // thread stalls on a 429.
            let rate_limited_account =
                handle.display_name().and_then(|name| workspace.degraded_account_name(&name));
            // Reply to the LLM with the id the thread runs under. The
            // LLM addresses subsequent calls by label; the session_id
            // field is informational, and it is no longer a placeholder
            // the rekey machinery has to correct.
            let _ = return_to.send(Ok(ThreadSpawnReply {
                session_id: session_id.as_str().to_owned(),
                tag,
                mcp_families: granted_families(families.as_deref()),
                rate_limited_account,
                // Set when the row could not be written above; the boot
                // re-spawn paths drop the reply, so they read the warn
                // instead.
                durability_warning,
                // Where the thread runs, which this handler decided above:
                // a git project's thread gets the CLI's
                // `<base>/.claude/worktrees/<label>`, and everything else
                // runs in the project root and has no worktree to name.
                worktree: worktree_path.as_ref().map(|dir| dir.display().to_string()),
                // What the arguments say, which is all this handler
                // knows: a `resume_session` spawn whose lookup found
                // nothing arrives here as a fresh spawn like any other,
                // and the facade that resolved it restates this.
                session_choice: if is_resume {
                    crate::protocol::SessionChoice::Resumed
                } else {
                    crate::protocol::SessionChoice::Fresh
                },
            }));
        }
        Err(err) => {
            let message = format!("agent spawn failed: {err}");
            tracing::error!(
                target: "forge_workspace::spawn",
                project = %project_key.as_str(),
                label = %label,
                error = %err,
                "spawn_thread: get_agent_handle failed"
            );
            // **The reason a view reads.** The orchestrator's arm records the same
            // failure for its slot, and without this one the rollback's
            // `Removed` event is all a view has: it names no cause, and the
            // chat draws it as a close.
            workspace.record_spawn_failure(&slot, &message);
            // A fresh spawn the caller asked for creates its row above, so
            // a failure here has to take the row with it: the caller is
            // told the spawn failed and the live entry is rolled back, and
            // a row left behind brings the thread back on the next boot.
            // A resume and a boot re-spawn are not that case - their row
            // pre-existed and is the only handle on the id being resumed,
            // so deleting it would lose the thread rather than let it
            // retry.
            if !is_resume && !from_boot_respawn {
                let _ = workspace.delete_thread_row(&project_key, label);
            }
            // Roll back the live_threads entry we just inserted, and release
            // whatever was parked for its slot while it spawned - the
            // rolled-back entry is no drainer (#3284).
            let rolled =
                workspace.roll_back_spawn(&project_key, label, &slot, spawn_nonce, superseded);
            workspace.expire_parked_for_slot(
                &slot,
                crate::peers::PeerFailureReason::TargetConnectionFailed,
            );
            // No session task was built for this attempt, so the seat's
            // cached vault approvals clear here, fenced on a live
            // replacement being absent.
            workspace.clear_vault_seat_approvals_after_failed_attempt(&slot);
            if let Some(mut rolled) = rolled {
                // The last-known snapshot is carried for symmetry, so the
                // reason rides it too: a view that renders the event's
                // status has the cause even though the entry is gone.
                rolled.diagnostic = Some(message.clone());
                try_emit(
                    workspace,
                    "spawn_thread::ThreadStatusChanged::Removed",
                    SessionUpdate::ThreadStatusChanged {
                        project_key,
                        action: ThreadStatusAction::Removed,
                        status: rolled.to_status(),
                    },
                );
            }
            // The caller's error is the same sentence the slot records, so
            // the two cannot name different failures.
            let _ = return_to.send(Err(message));
        }
    }
}

/// Shared thread teardown used by both `handle_close_thread` (a view's
/// X-button) and `handle_despawn_thread` (the `agents__despawn` MCP
/// tool): remove the exact thread entry `expected` names from
/// `live_threads[project_key]` and release its session (terminates the
/// claude subprocess on drop). The entry is matched by slot and stable
/// spawn identity, so a later occupant of the label is never torn down by
/// a caller acting on the one it saw, and its tombstone record is retired
/// in the same critical section that removes it. Returns the removed
/// `ThreadEntry`, or `None` when that entry is already gone.
/// JSONL on disk is NOT deleted - teardown only removes the in-memory
/// live state.
///
/// The `Removed` event is the caller's to emit via
/// [`emit_thread_removed`].
fn teardown_thread(
    workspace: &Arc<Workspace>,
    project_key: &ProjectKey,
    label: &str,
    expected: &crate::threads::ThreadEntry,
) -> Option<crate::threads::ThreadEntry> {
    let entry = workspace.take_live_thread_by_identity(
        project_key,
        label,
        &expected.slot,
        expected.spawn_nonce,
    )?;
    // Both entry points into this routine (the Projects-pane close and
    // the `agents__despawn` MCP tool) delete the persisted thread row so
    // it never re-spawns. Cancel and the orchestrator-close cascade go through
    // other paths and deliberately leave the row intact.
    let _ = workspace.delete_thread_row(project_key, label);
    // The row is gone, so nothing re-spawns this label: its durable state
    // has no owner left to wake and goes with it.
    workspace.remove_gotify_subscriptions_for_thread(project_key, label);
    // Same for its Slack subscriptions: a despawned thread cannot strand
    // records that would reload at boot, and a delivery for it must not
    // fall through to the orchestrator.
    workspace.remove_slack_subscriptions_for_thread(project_key, label);
    workspace.stop_slack_subsystem_if_idle();
    workspace.delete_crons_for_thread(project_key, label);
    // Closes exactly one thread, so the non-cascading primitive. The
    // cascading variant would reach the same result: it cascades only
    // from an orchestrator slot, and this one carries the thread's own label.
    // Per-row close must only affect the thread being closed, so the
    // narrower call is the one to read here.
    workspace.release_session(&entry.slot);
    // A payload parked for this label while it was still spawning has no
    // session left to drain it.
    workspace.expire_parked_for_slot(
        &entry.slot,
        crate::peers::PeerFailureReason::TargetConnectionFailed,
    );
    Some(entry)
}

/// Announce a torn-down thread to the views.
fn emit_thread_removed(
    workspace: &Arc<Workspace>,
    project_key: &ProjectKey,
    entry: &crate::threads::ThreadEntry,
) {
    let _ = workspace.update_tx().send(SessionUpdate::ThreadStatusChanged {
        project_key: project_key.clone(),
        action: ThreadStatusAction::Removed,
        status: entry.to_status(),
    });
}

/// The demoted record for a close whose peeked entry vanished before
/// teardown. Its target is one the default log directives keep, because
/// the race is read from a log a user reads without configuring anything.
pub(crate) fn record_close_entry_vanished(
    project_key: &ProjectKey,
    label: &str,
    slot: &SessionSlot,
) {
    tracing::debug!(
        target: "forge_workspace::spawn",
        event_name = "thread_close_entry_vanished",
        project = %project_key.as_str(),
        label = %label,
        slot = %slot.display(),
        "handle_close_thread: the peeked entry vanished before teardown"
    );
}

/// Handle a `Command::CloseThread` (a view's per-row X-button): tear
/// the thread down via [`teardown_thread`]. Does NOT touch the git
/// worktree - that's the `agents__despawn` path's job; the X-button's
/// behavior is intentionally unchanged.
pub(crate) fn handle_close_thread(
    workspace: &Arc<Workspace>,
    project_key: &ProjectKey,
    label: &str,
) {
    // Announced before the teardown, and only where a thread is really here:
    // other views' rows say where the seat is going for the seconds the close
    // takes, and a label with no live thread has no row to mark (#1930). The
    // peek is the despawn handler's own shape; the teardown acts on the
    // exact entry it names, so a spawn or close landing in between cannot
    // redirect it to another occupant.
    let live = workspace
        .list_live_threads(project_key)
        .into_iter()
        .rev()
        .find(|thread| thread.label == label);
    // **A failed spawn is a seat to dismiss, not a session to tear down.**
    // Its entry is a tombstone (or was rolled back), so there is nothing
    // running to kill and the persisted row is what lets the label start
    // again - [`teardown_thread`] would delete it.
    if live
        .as_ref()
        .is_some_and(|entry| matches!(entry.status, forge_primitives::ThreadLiveness::Failed))
    {
        dismiss_failed_thread(workspace, project_key, label, live.as_ref());
        return;
    }
    let Some(expected) = live.as_ref() else {
        // No live entry: the seat may still be here as a persisted row with
        // a spawn failure that rolled its entry back. The close dismisses
        // that trace; with none, there is nothing to close.
        if dismiss_failed_thread(workspace, project_key, label, None) {
            return;
        }
        tracing::warn!(
            target: "forge_workspace::spawn",
            project = %project_key.as_str(),
            label = %label,
            "handle_close_thread: no matching live thread"
        );
        return;
    };
    workspace.announce_release(&expected.slot);
    let Some(entry) = teardown_thread(workspace, project_key, label, expected) else {
        // The entry vanished between the peek and the teardown; the close
        // falls back to dismissing whatever failure trace is left.
        if dismiss_failed_thread(workspace, project_key, label, None) {
            return;
        }
        record_close_entry_vanished(project_key, label, &expected.slot);
        return;
    };
    emit_thread_removed(workspace, project_key, &entry);
    sweep_browser_seats(workspace);
}

/// Close a failed thread, or one whose failure is all that is left of it:
/// take the tombstone entry when one survives, clear the slot's failure
/// record, and announce the release so views re-read the row without it.
///
/// **Not [`teardown_thread`]**: the persisted row stays, because it is what
/// lets the label start again once whatever refused the spawn is fixed. The
/// thread's subscriptions and schedules stay with it for the same reason.
/// Answers whether anything was there to dismiss.
fn dismiss_failed_thread(
    workspace: &Arc<Workspace>,
    project_key: &ProjectKey,
    label: &str,
    entry: Option<&crate::threads::ThreadEntry>,
) -> bool {
    let slot = if let Some(entry) = entry {
        entry.slot.clone()
    } else {
        // The slot is the identity the failure is recorded under; a project
        // no longer in the config has no seat left to address.
        let Some(view) =
            workspace.list_projects().into_iter().find(|view| view.key == *project_key)
        else {
            return false;
        };
        SessionSlot::thread(&view.org, &view.name, label)
    };
    if entry.is_none() && workspace.spawn_failure(&slot).is_none() {
        return false;
    }
    // The label is dismissed, so a superseded tombstone has no rollback
    // left to come back into; the exact entry's record is retired in the
    // same `live_threads` critical section that removes the entry, and a
    // later occupant of the slot keeps its own.
    if let Some(entry) = entry {
        let _ = workspace.remove_live_thread_by_identity(&entry.slot, entry.spawn_nonce);
    }
    workspace.announce_release(&slot);
    workspace
        .expire_parked_for_slot(&slot, crate::peers::PeerFailureReason::TargetConnectionFailed);
    if let Some(entry) = entry {
        emit_thread_removed(workspace, project_key, entry);
    }
    sweep_browser_seats(workspace);
    true
}

/// Tell the browser fleet which seats remain: **the seat is down, so its
/// tabs go with it**, except any a parked hand-off holds. The sweep runs off
/// the teardown path, which is reaping a child and can take minutes; a fleet
/// that is not installed is a workspace with no browsers to sweep. The
/// snapshot carries its capture generation, so the fleet drops a sweep that
/// arrives after a newer capture.
fn sweep_browser_seats(workspace: &Arc<Workspace>) {
    let (Some(host), Some(snapshot)) = (workspace.browser_host(), workspace.live_seats()) else {
        return;
    };
    tokio::spawn(async move { host.sweep_sessions(&snapshot.seats, snapshot.generation).await });
}

/// Warm the seat's browser profile: create the entry and start its host, with
/// no tab. **Best-effort**, off the spawn's own path: a profile whose host
/// cannot start is logged by the fleet rather than failing the spawn.
fn warm_browser_seat(workspace: &Arc<Workspace>, seat: &forge_primitives::SessionSlot) {
    let Some(host) = workspace.browser_host() else { return };
    let seat = seat.clone();
    tokio::spawn(async move { host.warm(&seat).await });
}

/// Handle a `Command::DespawnThread` (the `agents__despawn` MCP
/// tool): the orchestrator's clean-close gesture. Unlike `handle_close_thread`
/// it also cleans up the thread's git worktree.
///
/// Order matters: the worktree dirty-check runs BEFORE any teardown,
/// so a dirty thread(uncommitted/untracked or unpushed) is blocked
/// without being killed (unless `force`). Teardown then releases the
/// session, which drops the thread's command sender; the disconnect
/// itself runs asynchronously on the thread's own task and can take
/// up to the 5s close-wait budget to reap the child. The worktree
/// removal runs on the blocking pool (see [`DespawnCleanup`]) only after
/// that task has finished dying - its exit path reaps the session's own
/// child (waits it out, then SIGKILLs), so that child is dead before the
/// removal takes the tree (#1767; descendants that outlive a SIGKILLed
/// child are #2337) - without holding the caller's runtime, and bounded
/// by [`TEARDOWN_WAIT`] so a teardown that never answers cannot wedge the
/// reply. A post-teardown worktree-removal failure is surfaced as a
/// warning in the
/// [`DespawnResult`](crate::protocol::DespawnResult) but never rolls back
/// the kill - teardown and worktree cleanup are independent.
pub(crate) fn handle_despawn_thread(
    workspace: &Arc<Workspace>,
    project_key: &ProjectKey,
    label: &str,
    force: bool,
    respond: tokio::sync::oneshot::Sender<crate::protocol::DespawnResult>,
) {
    handle_despawn_thread_within(workspace, project_key, label, force, TEARDOWN_WAIT, respond);
}

/// How long the despawn holds its worktree removal for the session task's
/// teardown signal before giving up and removing anyway: the SDK's
/// close-wait budget (the child's reap) plus a margin for the task to
/// observe its closed channel, disconnect and drop. An expiry is logged -
/// it is the one shape where the removal goes ahead unprotected.
pub(crate) const TEARDOWN_WAIT: std::time::Duration =
    forge_sdk::CLOSE_WAIT_TIMEOUT.saturating_add(std::time::Duration::from_secs(5));

/// [`handle_despawn_thread`] with the teardown wait injected, so a case
/// can drive the expiry without sitting out the production budget.
pub(crate) fn handle_despawn_thread_within(
    workspace: &Arc<Workspace>,
    project_key: &ProjectKey,
    label: &str,
    force: bool,
    teardown_wait: std::time::Duration,
    respond: tokio::sync::oneshot::Sender<crate::protocol::DespawnResult>,
) {
    use crate::protocol::DespawnResult;

    // `orchestrator` is not a thread label: it is the project orchestrator's own row, the
    // stored id an ordinary boot resumes the orchestrator from, and the spawn path
    // reserves the label so no thread can hold it. Clearing that row and
    // reporting a despawn would orphan the orchestrator's conversation.
    if label == crate::store::sessions::ORCHESTRATOR_LABEL {
        let _ = respond.send(DespawnResult::NotFound);
        return;
    }

    // Peek the latest-spawned matching threadWITHOUT removing it, so a
    // blocked despawn leaves it live.
    let live =
        workspace.list_live_threads(project_key).into_iter().rev().find(|w| w.label == label);

    // The gitness this despawn acts on, and whether there is a thread here
    // at all. A live entry stamped its gitness at spawn; with no entry the
    // durable row answers both, and the two questions are separate: a row
    // whose `is_git_repo` is absent has a thread but no known worktree,
    // which is how `thread_tag_dir` and the boot wave read the same field.
    // Asking one question for both is what makes a row the migration wrote
    // - it records no gitness before the first spawn - look like no row,
    // and that row is exactly the one #1142 exists to reach.
    //
    // The tree is read in the same breath for the same reason: a thread
    // the spawn pointed at another directory keeps its worktree THERE, so
    // the probe, the removal and the branch reap all run against that
    // tree - composing them against the project path would probe (and
    // block on) a directory the thread never ran in.
    let (is_git_repo, recorded_cwd) = match live.as_ref() {
        Some(entry) => (Some(entry.is_git_repo_at_spawn), entry.cwd.clone()),
        None => match workspace.stored_thread_row(project_key, label) {
            Ok(Some(row)) => {
                (Some(matches!(row.is_git_repo, Some(true))), row.cwd.map(std::path::PathBuf::from))
            }
            Ok(None) => (None, None),
            // A row that cannot be read is not an absent one, and reading
            // it is how this call decides whether there is anything here.
            Err(error) => {
                let _ = respond.send(DespawnResult::Failed {
                    reason: format!(
                        "could not read the durable row for '{label}': {error}; whether one \
                         exists is unknown"
                    ),
                });
                return;
            }
        },
    };
    let Some(is_git_repo) = is_git_repo else {
        let _ = respond.send(DespawnResult::NotFound);
        return;
    };

    // Resolve the worktree path for git-repo threads (claude's
    // `<base>/.claude/worktrees/<label>/`, `base` being the CLI's
    // canonical root, so a project that is itself a linked worktree
    // resolves to the main checkout - which is where the CLI created the
    // worktree). Non-git threads have no worktree to clean.
    let project_view = workspace.list_projects().into_iter().find(|v| v.key == *project_key);
    let spawn_root = recorded_cwd.or_else(|| project_view.as_ref().map(|v| v.path.clone()));
    let worktree_path = if is_git_repo {
        spawn_root.as_ref().map(|root| crate::threads::thread_tag_dir(root, label, true))
    } else {
        None
    };
    // Every worktree operation below runs against the checkout whose
    // `.claude/worktrees` holds the tree - the CLI's base, which is the
    // main checkout for a linked-worktree project.
    let worktree_root = if is_git_repo {
        spawn_root.map(|root| forge_env::worktree::worktree_base(&root))
    } else {
        spawn_root
    };

    // The path is repository-global: it may be another project's checkout
    // or another project's thread's tree. Removing it would delete that,
    // so refuse before the probe; a force cannot override this.
    if let Some(path) = worktree_path.as_ref()
        && let Some(collision) = workspace.worktree_collision(
            path,
            project_key,
            label,
            crate::workspace::WorktreeOp::Despawn,
        )
    {
        if collision.is_transient() {
            tracing::warn!(
                target: "forge_workspace::spawn",
                event_name = "despawn_refused_worktree_claim",
                project = %project_key.as_str(),
                label = %label,
                worktree = %path.display(),
                reason = %collision,
                "a refused-spawn rollback is still removing the thread's worktree, so the \
                 despawn is refused; retry once it finishes",
            );
        } else {
            tracing::warn!(
                target: "forge_workspace::spawn",
                event_name = "despawn_refused_shared_worktree",
                project = %project_key.as_str(),
                label = %label,
                worktree = %path.display(),
                reason = %collision,
                "the thread's worktree is shared with another project, so the despawn is refused",
            );
        }
        let reason = if collision.is_transient() {
            format!("refusing to despawn '{label}': {collision}")
        } else {
            format!(
                "refusing to despawn '{label}': {collision}; if it is not that project's tree, \
                 remove it by hand"
            )
        };
        let _ = respond.send(DespawnResult::Failed { reason });
        return;
    }

    // Hold the path through the teardown and the removal: teardown drops
    // the durable row before the removal runs, so another project's spawn
    // would otherwise be admitted into a tree the cleanup is deleting.
    // Released when the cleanup ends.
    let claim = match worktree_path.as_ref() {
        Some(path) => match workspace.claim_worktree(
            path,
            project_key,
            label,
            crate::workspace::WorktreeOp::Despawn,
        ) {
            Ok(claim) => Some(claim),
            Err(reason) => {
                let _ = respond.send(DespawnResult::Failed {
                    reason: format!("refusing to despawn '{label}': {reason}"),
                });
                return;
            }
        },
        None => None,
    };

    // A thread's worktree carries its own build tree, so the removal
    // below deletes hundreds of thousands of files and can run for
    // minutes. Nothing else on this path is slow, so these phase records
    // are what tells a long close apart from a hung one (#1113).
    let worktree_display =
        worktree_path.as_ref().map_or_else(|| "none".to_owned(), |path| path.display().to_string());
    tracing::info!(
        target: "forge_workspace::spawn",
        project = %project_key.as_str(),
        label = %label,
        force,
        worktree = %worktree_display,
        "despawn: starting",
    );

    // A stranded row - or a non-live thread's tombstone (`Failed` or
    // `Restarting`) - whose worktree is already gone is the shape the boot
    // wave skips: nothing is on disk to remove and nothing in it to lose, so
    // the checks that guard live work stand down for it. A live thread's
    // worktree vanishing is the opposite case, and keeps them.
    let worktree_already_gone = live.as_ref().is_none_or(|entry| !entry.is_live())
        && worktree_path.as_ref().is_some_and(|path| !path.exists());

    // Dirty-check BEFORE teardown: block (nothing torn down) when the
    // worktree is dirty and `force` is not set. `force` skips the probe
    // rather than ignoring its verdict, and so does a worktree that is not
    // there to probe - `worktree_dirty_reason` cannot read a directory
    // that does not exist, and blocking on that would refuse a despawn
    // over work there is no worktree to hold.
    let dirty_reason = if force || worktree_already_gone {
        None
    } else {
        worktree_path.as_ref().and_then(|path| worktree_dirty_verdict(path))
    };
    tracing::info!(
        target: "forge_workspace::spawn",
        project = %project_key.as_str(),
        label = %label,
        dirty = dirty_reason.is_some(),
        reason = dirty_reason.as_deref().unwrap_or("none"),
        "despawn: dirty verdict",
    );
    if let Some(reason) = dirty_reason {
        let _ = respond.send(DespawnResult::Blocked { reason });
        return;
    }

    // The session's teardown signal, taken before the teardown releases
    // it, so the cleanup below can hold the worktree removal until the
    // thread's session has finished dying (#1767). Only a git thread has
    // a worktree to order against, so only it takes one.
    //
    // A git thread with a live entry but no signal yet is MID-SPAWN - the
    // entry goes in before the session task is minted - so the removal
    // would race a child that is only starting: #1767's own class of
    // overlap, for that window. Refuse rather than report Despawned over
    // a live spawn; the caller retries once the thread is up.
    let mut teardown_done = None;
    if is_git_repo && let Some(entry) = live.as_ref() {
        teardown_done = workspace.session_teardown(&entry.slot);
        if teardown_done.is_none()
            && matches!(entry.status, forge_primitives::ThreadLiveness::Spawning)
        {
            let _ = respond.send(DespawnResult::Blocked {
                reason: format!(
                    "'{label}' is still spawning, so its session's teardown cannot be waited \
                     for; retry once it is up"
                ),
            });
            return;
        }
    }

    // The label stays reserved for the whole cleanup: marked here, before
    // the teardown frees the entry, so no spawn can take the label in
    // between and be handed the worktree this despawn is about to delete.
    // The guard rides into the cleanup below and releases the label when
    // the cleanup ends (or unwinds). Every refusal path above this point
    // returns before the mark, so a blocked or absent despawn frees
    // nothing it did not take.
    let cleanup_pending = workspace.mark_despawn_cleanup_pending(project_key, label);
    // The peek, the claim and the cleanup mark run in sequence, so a spawn
    // admitted between the peek and the mark is not the entry this despawn
    // saw: the mark now keeps further spawns out, and re-reading under the
    // registry's lock is definitive. When the occupant changed, give the
    // mark back and ask the caller to retry rather than tear down a thread
    // it never saw.
    if workspace.label_occupant_changed(project_key, label, live.as_ref()) {
        drop(cleanup_pending);
        let _ = respond.send(DespawnResult::Blocked {
            reason: format!(
                "the thread for '{label}' changed while the despawn was starting; retry the \
                 despawn"
            ),
        });
        return;
    }

    // Teardown. A live thread goes through `teardown_thread`, which kills
    // the subprocess on drop, removes the entry, deletes the row and
    // clears the records and payloads addressed to it.
    //
    // A stranded row has no entry to tear down: the row is the whole of
    // it, so it goes here with the records and payloads its label still
    // owns. Without that, a despawn would report a thread gone while
    // leaving exactly what the live path exists to clear (#1142).
    if let Some(expected) = live.as_ref() {
        // Announced here rather than at the removal below: this despawn's
        // own frame only goes out once the worktree cleanup finishes, and
        // that can run for minutes - so other views' rows read the seat as
        // working for the whole cleanup without this (#1930). Every refusal
        // path returned above, so a blocked or absent despawn marks nothing.
        workspace.announce_release(&expected.slot);
        // Spawn and despawn handlers run inline from concurrent MCP
        // dispatch tasks as well as the socket loop, so the registry can
        // move between the peek and here; the re-read under the cleanup
        // mark named the exact occupant, and it is removed by that
        // identity rather than by label.
        if teardown_thread(workspace, project_key, label, expected).is_none() {
            let _ = respond.send(DespawnResult::NotFound);
            return;
        }
    } else {
        match workspace.delete_thread_row(project_key, label) {
            Ok(true) => {}
            Ok(false) => {
                let _ = respond.send(DespawnResult::NotFound);
                return;
            }
            // A store that could not be written is not an absent row:
            // reporting NotFound would send the caller looking for a
            // thread that is right there. `delete_thread_row` has already
            // logged why, so the caller gets the reason and the log has
            // the site.
            Err(error) => {
                let _ = respond.send(DespawnResult::Failed {
                    reason: format!(
                        "could not clear the durable row for '{label}': {error}; whether one \
                         exists is unknown, so nothing was reported as removed"
                    ),
                });
                return;
            }
        }
        workspace.remove_gotify_subscriptions_for_thread(project_key, label);
        workspace.remove_slack_subscriptions_for_thread(project_key, label);
        workspace.stop_slack_subsystem_if_idle();
        workspace.delete_crons_for_thread(project_key, label);
        if let Some(view) = project_view.as_ref() {
            let slot = SessionSlot::thread(&view.org, &view.name, label);
            workspace.expire_parked_for_slot(
                &slot,
                crate::peers::PeerFailureReason::TargetConnectionFailed,
            );
            workspace.clear_vault_seat_approvals(&slot);
        }
        tracing::info!(
            target: "forge_workspace::spawn",
            event_name = "despawn_cleared_stranded_thread",
            project = %project_key.as_str(),
            label = %label,
            "despawn: no live thread matched; cleared its stranded durable row and records",
        );
    }

    // **The seat is down, so its browser profiles go with it** - here, after
    // teardown and before the worktree cleanup, which can run for minutes.
    sweep_browser_seats(workspace);

    // Everything from here runs `git` or walks the tree, and the removal
    // alone can take minutes: inline on a runtime worker it holds the
    // socket's own work for the whole time (#1633), so it goes to the
    // blocking pool, as the subagent worktree reap does. The reply, the
    // pane's event and any warning still go out when the cleanup finishes.
    let log_project = project_key.clone();
    let log_label = label.to_owned();
    let cleanup = DespawnCleanup {
        workspace: Arc::clone(workspace),
        project_key: project_key.clone(),
        label: label.to_owned(),
        force,
        worktree_path,
        worktree_display,
        worktree_already_gone,
        claim,
        worktree_root,
        project_view,
        live,
        respond,
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        // A wrapper task holds the removal until the thread's session
        // has finished dying, then awaits the blocking handle, so a
        // panic in the cleanup names its site in the log instead of
        // vanishing with the JoinHandle; the caller still sees the
        // dropped reply.
        //
        // The wait is the point: the session's exit path is what reaps
        // the claude child (waits it out, then SIGKILLs), and a
        // removal that overlapped those final seconds is how a
        // runaway wrote back into the path the removal had already
        // taken (#1767). `Err` means the task went away without
        // firing - nothing is left to wait for. The wait is BOUNDED:
        // the close-wait budget bounds the reap, not the whole path to
        // the task's drop, and an unbounded wait would leave the reply
        // never arriving and the label cleanup-pending forever.
        handle.spawn(async move {
            if let Some(mut done) = teardown_done
                && tokio::time::timeout(teardown_wait, async {
                    if *done.borrow_and_update() {
                        return;
                    }
                    let _ = done.changed().await;
                })
                .await
                .is_err()
            {
                warn_teardown_wait_expired(&log_project, &log_label, teardown_wait);
            }
            let task = tokio::task::spawn_blocking(move || cleanup.run(cleanup_pending));
            if let Err(join_err) = task.await {
                tracing::warn!(
                    target: "forge_workspace::spawn",
                    event_name = "despawn_cleanup_panicked",
                    project = %log_project.as_str(),
                    label = %log_label,
                    error = %join_err,
                    "despawn: the worktree cleanup panicked part-way through",
                );
            }
        });
    } else {
        // No runtime to hand it to - a caller outside one: the cleanup runs
        // where it is, the way this path always did. The wait still
        // happens, bounded: the value is polled on a deadline, since the
        // watch's change notification is async-only.
        if let Some(mut done) = teardown_done {
            let deadline = std::time::Instant::now() + teardown_wait;
            while !*done.borrow_and_update() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            if !*done.borrow() {
                warn_teardown_wait_expired(project_key, label, teardown_wait);
            }
        }
        cleanup.run(cleanup_pending);
    }
}

/// The removal went ahead without the ordering: the session's teardown did
/// not answer within the wait. Warned rather than silent - it is the one
/// shape where the despawn's protection is absent.
fn warn_teardown_wait_expired(project_key: &ProjectKey, label: &str, wait: std::time::Duration) {
    tracing::warn!(
        target: "forge_workspace::spawn",
        event_name = "despawn_teardown_wait_expired",
        project = %project_key.as_str(),
        label = %label,
        ?wait,
        "despawn: the thread's session did not finish dying within the wait; removing the \
         worktree without it",
    );
}

/// The despawn's dirty verdict, taken off the runtime's worker: `git status`
/// walks the tracked tree, and the verdict gates the teardown, so the caller
/// cannot await a `spawn_blocking` handle. `block_in_place` hands the thread's
/// tasks to another thread for the call; a current-thread runtime has no other
/// thread, and stays inline. A `LocalSet` is not detected - tokio still reports
/// `MultiThread` there, where `block_in_place` panics - and the workspace runs
/// none.
fn worktree_dirty_verdict(path: &std::path::Path) -> Option<String> {
    let on_runtime_worker = tokio::runtime::Handle::try_current()
        .is_ok_and(|handle| handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread);
    if on_runtime_worker {
        return tokio::task::block_in_place(|| forge_env::worktree::worktree_dirty_reason(path));
    }
    forge_env::worktree::worktree_dirty_reason(path)
}

/// The despawn's filesystem half, handed to the blocking pool.
///
/// Split out of [`handle_despawn_thread`] so the peek, the dirty verdict's
/// ordering and the teardown stay on the calling task, while the probe and the
/// cleanup's own `git` calls - the `git worktree remove` above all - run off
/// the runtime.
struct DespawnCleanup {
    workspace: Arc<Workspace>,
    project_key: ProjectKey,
    label: String,
    force: bool,
    worktree_path: Option<std::path::PathBuf>,
    worktree_display: String,
    worktree_already_gone: bool,
    /// The path's claim, held until the cleanup ends so no spawn in
    /// another project can enter the tree while it is removed.
    claim: Option<crate::workspace::WorktreeClaimGuard>,
    /// The checkout whose `.claude/worktrees` holds the thread's tree -
    /// the repo every `git` call in the cleanup anchors on. The main
    /// checkout for a thread the CLI forked under it. `None` when the
    /// project is no longer loaded and the row recorded no tree of its
    /// own.
    worktree_root: Option<std::path::PathBuf>,
    project_view: Option<crate::views::ProjectView>,
    live: Option<crate::threads::ThreadEntry>,
    respond: tokio::sync::oneshot::Sender<crate::protocol::DespawnResult>,
}

impl DespawnCleanup {
    /// Run the cleanup, holding `pending` - the label's in-flight mark -
    /// until the end, so the label is reserved for every step that touches
    /// the worktree and released only once the removal is done and its
    /// outcome has been announced.
    fn run(self, pending: DespawnCleanupPending) {
        use crate::protocol::DespawnResult;

        let Self {
            workspace,
            project_key,
            label,
            force,
            worktree_path,
            worktree_display,
            worktree_already_gone,
            // Held for the cleanup's whole span; released on drop.
            claim: _claim,
            worktree_root,
            project_view,
            live,
            respond,
        } = self;
        let label = label.as_str();
        // Resolve the torn-down worktree's `(project name, branch)` while
        // the path still exists, so its persisted review state can be judged
        // once the worktree is gone. Keyed by the forge.toml project NAME to
        // match what the diff overlay saved under.
        //
        // A worktree that is already gone is the expected stranded-row
        // shape and has no HEAD to read: the branch is the conventional
        // `worktree-<label>` one `reap_thread_branch` targets. Only a
        // present worktree whose branch cannot be read is a warning.
        let review_key = worktree_path.as_ref().and_then(|path| {
            let branch = if worktree_already_gone || !path.exists() {
                tracing::debug!(
                    target: "forge_workspace::spawn",
                    event_name = "despawn_worktree_branch_from_convention",
                    project = %project_key.as_str(),
                    label = %label,
                    worktree = %path.display(),
                    "despawn: the worktree directory is already gone, so the branch is the \
                     conventional worktree-<label> one",
                );
                format!("worktree-{label}")
            } else {
                let Some(branch) = forge_env::worktree::worktree_branch(path) else {
                    tracing::warn!(
                        target: "forge_workspace::spawn",
                        event_name = "despawn_worktree_branch_unreadable",
                        project = %project_key.as_str(),
                        label = %label,
                        worktree = %path.display(),
                        "despawn: could not resolve the worktree branch (detached HEAD or git error); its review threads are not cleaned up and may resurrect on a later worktree reusing the branch",
                    );
                    return None;
                };
                branch
            };
            let Some(name) = project_view.as_ref().map(|v| v.name.clone()) else {
                tracing::warn!(
                    target: "forge_workspace::spawn",
                    event_name = "despawn_project_name_unknown",
                    project = %project_key.as_str(),
                    label = %label,
                    branch = %branch,
                    "despawn: could not resolve the project name; the branch's review threads are not cleaned up",
                );
                return None;
            };
            Some((name, branch))
        });

        // Worktree cleanup runs AFTER teardown on a verified-clean (or
        // forced) worktree. A failure here is reported but never rolls
        // back the already-completed teardown.
        let mut branch_cleanup_warning = None;
        let worktree_cleanup_warning = match worktree_path.as_ref() {
            // A stranded row whose worktree is already gone is the definition
            // of that state - it is why the boot wave skips the row - so there
            // is nothing to remove and git's failure over an untracked path
            // would be a warning about nothing. A live thread's worktree
            // vanishing is the opposite: anomalous, and the live shape below
            // keeps reporting what git said.
            //
            // The BRANCH is a different matter, and it is still there: `git
            // worktree remove` never deletes one. With the directory gone the
            // branch is certainly not checked out, so this is the one place
            // reaping it is unambiguously safe.
            Some(path) if worktree_already_gone => {
                tracing::debug!(
                    target: "forge_workspace::spawn",
                    event_name = "despawn_stranded_worktree_already_gone",
                    project = %project_key.as_str(),
                    label = %label,
                    worktree = %worktree_display,
                    "despawn: the stranded row's worktree is already gone; nothing to remove",
                );
                // The directory is gone, so any earlier admission for this
                // label is spent; retract it rather than let it authorize
                // deleting a directory that later takes its place.
                if let Some(root) = worktree_root.as_deref() {
                    forge_env::worktree::record_worktree_gone(root, label, path);
                }
                branch_cleanup_warning = reap_branch_and_reviews(
                    &workspace,
                    worktree_root.as_deref(),
                    review_key.as_ref(),
                    label,
                );
                None
            }
            Some(path) => {
                // git refuses a worktree holding initialized submodules
                // however clean it is (git-worktree(1)), so its refusal is
                // not a verdict on the disk and cannot stand as one. Re-judge
                // it against the worktree as it is now: `--force` discards
                // uncommitted work, so it stands in only for a verdict taken
                // here rather than one taken before the thread was torn down.
                // The admitted removal is recorded before git runs, so a
                // removal that dies part-way leaves the record the
                // leftover clear deletes on. `worktree_root` is Some
                // whenever `worktree_path` is (the path is derived from
                // the root above), so the plain-removal arm is a fallback
                // the flow cannot reach today.
                let remove = |force: bool| match worktree_root.as_deref() {
                    Some(root) => {
                        forge_env::worktree::remove_owned_worktree(root, label, path, force)
                    }
                    None => forge_env::worktree::remove_worktree(path, force),
                };
                let removal = match remove(force) {
                    Err(err)
                        if !force && forge_env::worktree::worktree_dirty_reason(path).is_none() =>
                    {
                        tracing::debug!(
                            target: "forge_workspace::spawn",
                            event_name = "despawn_worktree_removal_forced",
                            project = %project_key.as_str(),
                            label = %label,
                            worktree = %path.display(),
                            error = %err,
                            "despawn: git refused the removal of a clean worktree; retrying with --force",
                        );
                        remove(true)
                    }
                    other => other,
                };
                // git deregisters a worktree before it walks the tree, so
                // a delete that failed part-way (a build still writing
                // into `target/`) leaves the directory with no
                // registration: the re-check above can no longer read the
                // tree and every later `git worktree remove` refuses it.
                // With the tree unreadable, the fallback re-checks the
                // path's shape, that git no longer lists it, and the
                // removal record written above; the cleanliness behind
                // the delete is the verdict taken before teardown (or the
                // caller's `force`), since a deregistered tree cannot be
                // asked again.
                let removal = match removal {
                    Ok(()) => Ok(()),
                    Err(git_error) => match worktree_root.as_deref() {
                        None => Err(git_error.to_string()),
                        Some(root) => {
                            match forge_env::worktree::remove_orphaned_worktree_dir(root, path) {
                                Ok(()) => {
                                    tracing::info!(
                                        target: "forge_workspace::spawn",
                                        event_name = "despawn_worktree_leftover_removed",
                                        project = %project_key.as_str(),
                                        label = %label,
                                        worktree = %path.display(),
                                        "despawn: removed the leftover directory git could no \
                                         longer remove",
                                    );
                                    Ok(())
                                }
                                Err(forge_env::worktree::WorktreeError::LeftoverUndeletable {
                                    error,
                                    ..
                                }) => Err(format!(
                                    "{git_error}; and its leftover directory could not be \
                                     deleted: {error}"
                                )),
                                // A refusal means the directory was kept -
                                // a registered worktree, a foreign one, or
                                // one with no admitted removal. Carry its
                                // detail so the operator sees why, and the
                                // remedy, rather than git's bare error.
                                Err(refusal) => {
                                    tracing::debug!(
                                        target: "forge_workspace::spawn",
                                        event_name = "despawn_worktree_leftover_kept",
                                        project = %project_key.as_str(),
                                        label = %label,
                                        worktree = %path.display(),
                                        error = %refusal,
                                        "despawn: the leftover path was left in place",
                                    );
                                    Err(format!(
                                        "{git_error}; and the leftover directory was kept: \
                                         {refusal}"
                                    ))
                                }
                            }
                        }
                    },
                };
                match removal {
                    Ok(()) => {
                        tracing::info!(
                            target: "forge_workspace::spawn",
                            project = %project_key.as_str(),
                            label = %label,
                            worktree = %path.display(),
                            "despawn: worktree removed",
                        );
                        // Only after a successful removal: while the worktree
                        // stands it holds the branch checked out, and git refuses
                        // to delete a checked-out branch.
                        branch_cleanup_warning = reap_branch_and_reviews(
                            &workspace,
                            worktree_root.as_deref(),
                            review_key.as_ref(),
                            label,
                        );
                        None
                    }
                    Err(err) => {
                        tracing::warn!(
                            target: "forge_workspace::spawn",
                            project = %project_key.as_str(),
                            label = %label,
                            error = %err,
                            "despawn: thread torn down but worktree cleanup failed"
                        );
                        Some(err)
                    }
                }
            }
            None => None,
        };

        // Only a torn-down live thread has a pane row to remove; a stranded
        // row's label reaches the launchpad by reading the store per frame, so
        // it needs no event.
        //
        // The event is keyed by label and lands here, after the removal, so
        // it evicts whichever occupant holds the seat when a viewer reads it.
        // The in-flight mark is load-bearing for that: it keeps a same-label
        // spawn from putting a new occupant under the seat this event is
        // about to clear, and it is held until the guard below drops.
        if let Some(entry) = live.as_ref() {
            emit_thread_removed(&workspace, &project_key, entry);
        }

        // The label is free from here, before the reply: the worktree this
        // held it for is gone (or the failure to remove it was reported),
        // and a caller that re-admits the label the moment its reply lands
        // must find it free by ordering, not by luck.
        drop(pending);
        let _ = respond
            .send(DespawnResult::Despawned { worktree_cleanup_warning, branch_cleanup_warning });
    }
}

/// Reap the thread's branch and, once that is gone, the review state keyed
/// to it. Returns the warning a kept branch produces, which the caller's
/// result carries.
///
/// The branch outlives the worktree - `git worktree remove` does not delete
/// one - so this runs after a removal, and also for a worktree that was
/// already gone: gone means the branch is no longer checked out, which is
/// exactly when the delete is safe.
fn reap_branch_and_reviews(
    workspace: &Arc<Workspace>,
    repo: Option<&std::path::Path>,
    review_key: Option<&(String, String)>,
    label: &str,
) -> Option<String> {
    let warning = repo.and_then(|repo| reap_thread_branch(repo, label));
    // Threads are only orphaned once their branch is gone, and the reap
    // above can be what removes it - a thread that made no branch of its
    // own sits on `worktree-<label>`. The review state stays keyed by the
    // project's name: that is where the diff overlay saved it, even when
    // the thread ran in another tree.
    if let Some((project, branch)) = review_key
        && let Some(repo) = repo
        && !forge_env::worktree::branch_ref_exists(repo, branch)
    {
        workspace.delete_branch_review_state(project, branch);
    }
    warning
}

/// Reap the `worktree-<label>` branch claude creates for a thread's
/// worktree, which outlives the worktree itself. Returns a warning when
/// the branch was left in place, `None` when it was deleted or never
/// existed.
///
/// The branch is named by convention, never taken from whatever the
/// worktree had checked out: a thread that made its own feature branch
/// has real work on that one, and this must not aim at it.
fn reap_thread_branch(repo: &std::path::Path, label: &str) -> Option<String> {
    use forge_env::worktree::BranchReapOutcome;

    let branch = format!("worktree-{label}");
    let warning = match forge_env::worktree::reap_worktree_branch(repo, &branch) {
        BranchReapOutcome::Reaped => None,
        BranchReapOutcome::NotPresent => {
            tracing::debug!(
                target: "forge_workspace::spawn",
                label = %label,
                branch = %branch,
                "despawn: no worktree branch to reap"
            );
            None
        }
        BranchReapOutcome::Kept { count, tip } => {
            let plural = if count == 1 { "" } else { "s" };
            Some(format!(
                "branch '{branch}' kept: {count} commit{plural} reachable from no other ref \
                 (tip {tip}). Inspect with 'git log -{count} {tip}', then 'git branch -D \
                 {branch}' once it has landed."
            ))
        }
        BranchReapOutcome::KeptOnError { reason } => Some(format!(
            "branch '{branch}' kept: could not verify it holds no unique commits ({reason}). \
             Check 'git log {branch}' and delete it by hand."
        )),
        BranchReapOutcome::DeleteFailed { reason } => Some(format!(
            "branch '{branch}' holds no unique commits, but the delete failed ({reason}). \
             Retry with 'git branch -D {branch}'."
        )),
    };
    // The oneshot reply reaches an LLM's tool result and nothing else, so
    // without this the operator's log has no record of a kept branch.
    if let Some(warning) = &warning {
        tracing::warn!(
            target: "forge_workspace::spawn",
            label = %label,
            branch = %branch,
            warning = %warning,
            "despawn: worktree branch kept"
        );
    }
    warning
}

/// Handle a `Command::DeliverThreadPrompt`: route a wrapped peer-style
/// envelope to the thread matching `target_label` in the caller's
/// project. Latest-spawned-wins on duplicate labels. The typed
/// PeerEnvelopeAppended update follows the same pattern as
/// `handle_deliver_peer_prompt`; the row draws at the CLI's `started`.
///
/// Unlike `handle_deliver_peer_prompt`, this handler never buffers +
/// auto-spawns: threads are only addressable while live. If the
/// target label vanished between the dispatch and the handler firing
/// (thread closed, orchestrator cascade fired), the prompt is dropped with a
/// warn log.
/// Buffer `wrapped` on `target_key`'s `DomainSession` when the target
/// hasn't finished its Connected handshake (no `session_id` yet). Returns
/// `Some(wrapped)` when the target IS connected (caller delivers now), or
/// `None` when it parked (the target's Connected handler drains the
/// bucket, doing the render + dispatch). Mirrors the sleeping-peer
/// buffering in `handle_deliver_peer_prompt`, sender included so an
/// expired bucket can still acknowledge the message.
fn buffer_prompt_until_connected(
    workspace: &Arc<Workspace>,
    sender: &crate::SessionSlot,
    target_key: &SessionSlot,
    wrapped: WrappedPrompt,
) -> Option<WrappedPrompt> {
    let Some(domain) = workspace.domain_session_for(target_key) else {
        // No DomainSession to park against (target vanished); let the
        // caller proceed - its dispatch warns on the missing target.
        return Some(wrapped);
    };
    if domain.lock().session_id.is_some() {
        return Some(wrapped);
    }
    workspace.park_peer_prompt(target_key, sender, wrapped);
    None
}

pub(crate) fn handle_deliver_thread_prompt(
    workspace: &Arc<Workspace>,
    caller: &SessionSlot,
    project_key: &ProjectKey,
    target_label: &str,
    wrapped: WrappedPrompt,
    respond: Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
) {
    // Latest-spawned matching label wins (mirrors the addressing rule
    // in agents__send_message). Failed entries are skipped, the same rule
    // the spawn gate applies: a crashed thread keeps its row for the label
    // to be respawnable, and a prompt addressed there would go nowhere.
    let Some(entry) = workspace
        .list_live_threads(project_key)
        .into_iter()
        .rev()
        .find(|w| w.label == target_label && w.is_live())
    else {
        tracing::warn!(
            target: "forge_workspace::spawn",
            project = %project_key.as_str(),
            label = %target_label,
            "deliver_thread_prompt: no matching live thread(target gone since dispatch)"
        );
        answer_delivery(
            respond,
            Err(format!(
                "no live thread with label '{target_label}' in '{}' any more",
                project_key.as_str()
            )),
        );
        return;
    };
    let target_key = entry.slot.clone();

    // A thread addressed before it finishes its Connected handshake has
    // no session_id yet, so a bare Command::Prompt would be dropped by
    // execute_command_via_handle. Park it for the thread's label instead -
    // its Connected handler drains the bucket (render + dispatch)
    // exactly like the sleeping-peer path. Skips the tag retry / dispatch
    // below.
    let Some(wrapped) = buffer_prompt_until_connected(workspace, caller, &target_key, wrapped)
    else {
        // Parked for the thread's connect, whose drain delivers it.
        answer_delivery(respond, Ok(()));
        return;
    };

    // **Written to the CLI now, mid-turn or not.** The CLI's own queue is
    // the account of what is waiting, and its `started` frame is where the
    // row draws - a forge hold here kept the words invisible while they
    // waited and drew the row by a second echo at the drain.
    //
    // Opportunistic tag-write retry: if this thread was spawned idle
    // (no initial_prompt), the JSONL didn't exist at Connected and
    // the tag-write at that point exhausted into a deferred state.
    // claude is about to process this turn, which means it's about
    // to write the JSONL - kick off a fire-and-forget retry now.
    if entry.needs_tag
        && let Some(session_id) = entry.session_id.clone()
    {
        // The retry composes the tag directory from the thread's OWN
        // tree - the same rule every read-back follows - with the
        // project's path as the fallback for a thread that has none: a
        // thread the spawn pointed at another repository keeps its JSONL
        // under that repository's worktree, so a retry aimed at the
        // project's path never finds it and the thread stays untagged.
        let root = entry.cwd.clone().or_else(|| {
            workspace
                .list_projects()
                .into_iter()
                .find(|view| view.key == *project_key)
                .map(|view| view.path)
        });
        if let Some(root) = root {
            workspace.retry_thread_tag_opportunistic(
                project_key,
                &target_key,
                session_id.as_str(),
                target_label,
                &root.to_string_lossy(),
                entry.is_git_repo_at_spawn,
            );
        } else {
            tracing::debug!(
                target: "forge_workspace::spawn",
                project = %project_key.as_str(),
                label = %target_label,
                "deliver_thread_prompt: project view missing; skipping tag retry"
            );
        }
    }

    // The typed peer-envelope update still goes out: it is what a view keeps
    // beside the row the CLI's `started` draws (the envelope's kind and
    // sender), and it is what a page's read pairs the row with. Compute the
    // prose body BEFORE the move into PeerEnvelopeAppended so we consume
    // `wrapped` exactly once (the push helper takes `&WrappedPrompt` and
    // clones internally).
    let text = wrapped.to_prose();
    let uuid = forge_sdk::request_id::next_prompt_id();
    push_peer_user_turn_into_chat(workspace, &target_key, &wrapped, &uuid);
    drop(wrapped);
    if let Err(err) =
        workspace.dispatch_workspace_prompt_under(&target_key, text, PromptSource::Peer, &uuid)
    {
        tracing::warn!(
            target: "forge_workspace::spawn",
            project = %project_key.as_str(),
            label = %target_label,
            error = ?err,
            "DeliverThreadPrompt dispatch to thread failed"
        );
        send_dispatch_turn_error(workspace, target_key, &err);
        answer_delivery(respond, Err(format!("the thread's session did not take it ({err:?})")));
        return;
    }
    answer_delivery(respond, Ok(()));
}

/// Answer a delivery's `respond` channel, if the caller asked for one:
/// `Ok(())` once the prompt was accepted - handed to the target's session
/// queue, held for a successor's swap, or parked for its connect - and
/// `Err(reason)` when nothing could take it. The sender's ack is built from
/// this answer alone, so it never claims a delivery that did not happen.
fn answer_delivery(
    respond: Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
    outcome: Result<(), String>,
) {
    if let Some(tx) = respond {
        let _ = tx.send(outcome);
    }
}

/// Handle a `Command::DeliverThreadPromptToOrchestrator`: route a wrapped
/// peer-style prompt from a thread back to its orchestrator, addressed by
/// the orchestrator's `SessionSlot` (resolved at Tool dispatch from the
/// thread's `spawned_by_session_id`). Same wire shape as
/// `DeliverThreadPrompt` - PeerEnvelopeAppended update + Command::PromptUnder
/// dispatch - so a view renders the orchestrator's message identically to
/// a sibling-thread delivery.
///
/// Drops with a warn log when the target orchestrator session is no longer
/// in the pool (orchestrator closed since the thread captured its
/// `spawned_by_session_id`). The orchestrator can't be auto-respawned from
/// this path: that's a project-level decision the thread isn't
/// authorized to make.
pub(crate) fn handle_deliver_thread_prompt_to_orchestrator(
    workspace: &Arc<Workspace>,
    caller: &SessionSlot,
    target_orchestrator_key: &SessionSlot,
    wrapped: WrappedPrompt,
    respond: Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
) {
    // Defensive: confirm the orchestrator session is still in the pool. If it
    // closed since the thread captured its `spawned_by_session_id`,
    // drop the prompt with a warn - same shape as `DeliverThreadPrompt`
    // does for a thread that vanished between dispatch and handler.
    if !workspace.pool.lock().contains_key(target_orchestrator_key) {
        tracing::warn!(
            target: "forge_workspace::spawn",
            slot = %target_orchestrator_key.display(),
            "deliver_thread_prompt_to_orchestrator: orchestrator session not in pool (closed since dispatch)"
        );
        answer_delivery(respond, Err("the orchestrator's session is no longer running".to_owned()));
        return;
    }

    // Same pre-Connect guard as the sibling-thread path: if the orchestrator
    // hasn't stamped its session_id yet, buffer for its Connected drain
    // rather than dispatching a Command::Prompt that would be dropped.
    let Some(wrapped) =
        buffer_prompt_until_connected(workspace, caller, target_orchestrator_key, wrapped)
    else {
        // Parked for the orchestrator's connect, whose drain delivers it.
        answer_delivery(respond, Ok(()));
        return;
    };

    // Written to the CLI now, mid-turn or not, the same as the sibling-thread
    // path: the CLI's queue and its `started` frame are the whole account.
    let text = wrapped.to_prose();
    let uuid = forge_sdk::request_id::next_prompt_id();
    push_peer_user_turn_into_chat(workspace, target_orchestrator_key, &wrapped, &uuid);
    drop(wrapped);
    if let Err(err) = workspace.dispatch_workspace_prompt_under(
        target_orchestrator_key,
        text,
        PromptSource::Peer,
        &uuid,
    ) {
        tracing::warn!(
            target: "forge_workspace::spawn",
            slot = %target_orchestrator_key.display(),
            error = ?err,
            "DeliverThreadPromptToOrchestrator dispatch to orchestrator failed"
        );
        send_dispatch_turn_error(workspace, target_orchestrator_key.clone(), &err);
        answer_delivery(
            respond,
            Err(format!("the orchestrator's session did not take it ({err:?})")),
        );
        return;
    }
    answer_delivery(respond, Ok(()));
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::SeatUpdate;
    use crate::Workspace;
    use std::fmt::Write as _;
    use std::fs;
    use tempfile::tempdir;

    /// Ensure `forge/` exists and return the production `forge/forge.toml`
    /// path, so tests write where forge reads (not the legacy fallback).
    fn forge_toml_path(config_dir: &std::path::Path) -> std::path::PathBuf {
        crate::config::ensure_forge_data_dir(config_dir).expect("forge/ dir").join("forge.toml")
    }

    /// The project path the shared fixture points at. The maintainer's own
    /// checkout, which is a git repo, so the gitness probe answers true for
    /// it; a fixture that needs a different answer writes its own.
    const FIXTURE_PROJECT_PATH: &str = "~/Projects/forge";

    fn write_forge_toml(dir: &std::path::Path, project_path: &str) {
        fs::write(
            forge_toml_path(dir),
            format!(
                r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "{project_path}"
model = "claude-sonnet-5"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#
            ),
        )
        .expect("write forge.toml");
    }

    #[test]
    fn project_permission_mode_stamps_into_settings() {
        let mut absent = SessionLaunchSettings::default();
        stamp_permission_mode(
            &mut absent,
            forge_primitives::permission::PermissionMode::BypassPermissions,
        );
        let mode = absent
            .settings
            .as_ref()
            .and_then(|s| s.get("permissions"))
            .and_then(|p| p.get("defaultMode"))
            .and_then(serde_json::Value::as_str);
        assert_eq!(
            mode,
            Some("bypassPermissions"),
            "the project mode reaches the settings JSON the thread's applied_permission_mode arm reads",
        );

        let mut seeded = SessionLaunchSettings {
            settings: Some(serde_json::json!({
                "permissions": { "defaultMode": "default" },
                "model": "haiku",
            })),
            ..SessionLaunchSettings::default()
        };
        stamp_permission_mode(
            &mut seeded,
            forge_primitives::permission::PermissionMode::BypassPermissions,
        );
        let record = seeded.settings.as_ref().expect("settings kept");
        assert_eq!(
            record
                .get("permissions")
                .and_then(|p| p.get("defaultMode"))
                .and_then(serde_json::Value::as_str),
            Some("bypassPermissions"),
            "the project mode wins over the launcher's session default",
        );
        assert_eq!(
            record.get("model").and_then(serde_json::Value::as_str),
            Some("haiku"),
            "sibling settings keys survive the stamp",
        );
    }

    /// `handle_spawn_project` for an unknown project name must not
    /// panic, must not emit a `SessionUpdate::Spawning`, and must
    /// log a warning. Important for the user-input boundary - a
    /// click on a stale row shouldn't crash forge.
    #[tokio::test]
    async fn spawn_project_unknown_project_emits_no_update() {
        let dir = tempdir().expect("tempdir");
        write_forge_toml(dir.path(), FIXTURE_PROJECT_PATH);
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        let mut rx = workspace.subscribe_answerer();

        assert!(
            handle_spawn_project(&workspace, "no-such-project", SessionLaunchSettings::default())
                .is_err(),
            "an unknown project is refused rather than ignored",
        );

        // The user sees a typed notice naming the unknown project.
        assert!(
            matches!(
                rx.try_recv(),
                Ok(frame)
                    if matches!(&*frame.update, SessionUpdate::ServiceStatus { message, .. } if message.contains("no-such-project"))
            ),
            "unknown project surfaces a ServiceStatus notice"
        );
        assert!(rx.try_recv().is_err(), "nothing beyond the notice");
    }

    /// `handle_spawn_project` for a known project must emit a
    /// `SessionUpdate::Spawning` under the id the orchestrator will run under,
    /// so a view can show a Waking placeholder before the agent reaches
    /// Connected and the bucket it draws is the one that connects.
    #[tokio::test]
    async fn spawn_project_known_project_announces_the_id_it_will_run_under() {
        let dir = tempdir().expect("tempdir");
        write_forge_toml(dir.path(), FIXTURE_PROJECT_PATH);
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        let mut rx = workspace.subscribe_answerer();

        let _ = handle_spawn_project(&workspace, "forge", SessionLaunchSettings::default());

        let update = rx.try_recv().expect("Spawning emit");
        match std::sync::Arc::unwrap_or_clone(update.update) {
            SessionUpdate::Spawning { key } => {
                assert_eq!(
                    key,
                    SessionSlot::orchestrator("Default", "forge"),
                    "the announced key is the project's orchestrator slot",
                );
            }
            other => panic!("expected Spawning update; got {other:?}"),
        }
    }

    /// A spawn that fails before a `SessionTask` exists records the failure
    /// where a view reads it. The `ConnectionFailed` arm that would
    /// normally record it runs inside that task, so this path has to do it
    /// itself; a view rebuilding later reads the slot, and the record is
    /// the only thing left to say why the row reads failed.
    #[tokio::test]
    async fn spawn_project_records_the_failure_it_announces() {
        let dir = tempdir().expect("tempdir");
        write_forge_toml(dir.path(), FIXTURE_PROJECT_PATH);
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        // A shut boot gate is the cheapest way to a spawn that never
        // builds a task: the slot resolves and is announced, then the
        // handle construction refuses.
        workspace.seed_test_gateway_ready(false);
        let mut rx = workspace.subscribe_answerer();

        let _ = handle_spawn_project(&workspace, "forge", SessionLaunchSettings::default());

        assert!(
            matches!(
                rx.try_recv(),
                Ok(frame) if matches!(&*frame.update, SessionUpdate::Spawning { .. })
            ),
            "the spawn is announced before the handle is built",
        );
        let key = match std::sync::Arc::unwrap_or_clone(
            rx.try_recv().expect("ConnectionFailed emit").update,
        ) {
            SessionUpdate::ConnectionFailed { key, .. } => key,
            other => panic!("expected ConnectionFailed; got {other:?}"),
        };
        assert_eq!(key, SessionSlot::orchestrator("Default", "forge"));
        let record = workspace
            .spawn_failure(&key)
            .expect("the announced failure is recorded against the key the envelope carried");
        assert!(
            record.contains("agent spawn failed"),
            "the record carries the reason the envelope announced: {record}",
        );
    }

    /// The thread counterpart of `spawn_project_records_the_failure_it_announces`:
    /// a synchronous thread spawn failure records the reason on the thread's
    /// slot and carries it on the rollback's `Removed` event, so a view says
    /// why instead of drawing the rollback as a close.
    #[tokio::test]
    async fn a_synchronous_thread_spawn_failure_names_its_cause() {
        let dir = tempdir().expect("tempdir");
        write_forge_toml(dir.path(), FIXTURE_PROJECT_PATH);
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        // A shut boot gate is the cheapest way to a spawn that never
        // builds a task: the entry is written and then the handle
        // construction refuses.
        workspace.seed_test_gateway_ready(false);
        let project =
            workspace.list_projects().into_iter().next().expect("fixture project present").key;
        let mut rx = workspace.subscribe_answerer();
        let (tx, reply) = tokio::sync::oneshot::channel();

        handle_spawn_thread(
            &workspace,
            project,
            ThreadSpawnArgs {
                label: "builder".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );

        let reason = reply.await.expect("reply channel").expect_err("the shut gate refuses");
        assert!(
            reason.contains("agent spawn failed") && reason.contains("boot gate is shut"),
            "the caller is told the cause, not just that it failed: {reason}",
        );
        let slot = SessionSlot::thread("Default", "forge", "builder");
        let record = workspace.spawn_failure(&slot).expect("the failure is recorded on the slot");
        assert!(
            record.contains("boot gate is shut"),
            "the record carries the cause itself: {record}",
        );

        let mut removed_diagnostic = None;
        while let Ok(frame) = rx.try_recv() {
            if let SessionUpdate::ThreadStatusChanged {
                action: ThreadStatusAction::Removed,
                status,
                ..
            } = &*frame.update
            {
                removed_diagnostic = status.diagnostic.clone();
            }
        }
        assert!(
            removed_diagnostic
                .as_ref()
                .is_some_and(|diagnostic| diagnostic.contains("agent spawn failed")),
            "the rollback event carries the cause a view shows: {removed_diagnostic:?}",
        );
    }

    /// The label rules are the spawn handler's, not only the MCP tool's:
    /// the command bus and the socket pass-through reach this handler
    /// directly. A `orchestrator` label there collides with the orchestrator's slot (#1682),
    /// and a slash desynchronises forge's worktree path and branch from
    /// claude's rewritten pair (#1603). Neither may mint anything.
    #[tokio::test]
    async fn the_spawn_handler_refuses_a_reserved_or_path_shaped_label() {
        let (workspace, _rx) = Workspace::testing_stub();
        workspace.seed_test_project("forge", "/tmp/forge");
        let project = workspace
            .list_projects()
            .into_iter()
            .find(|view| view.name == "forge")
            .expect("seeded project")
            .key;

        for (label, expected) in [("orchestrator", "reserved"), ("a/b", "slash")] {
            let (tx, reply) = tokio::sync::oneshot::channel();
            handle_spawn_thread(
                &workspace,
                project.clone(),
                ThreadSpawnArgs {
                    label: label.to_owned(),
                    charter: "charter".to_owned(),
                    kick: None,
                    resume_kick: None,
                    interactive: false,
                    mcp_families: None,
                    cwd: None,
                    engine: None,
                },
                SessionSlot::from_str_for_test("orchestrator"),
                None,
                false,
                tx,
            );
            let refusal = reply.await.expect("reply channel").expect_err("the label is refused");
            assert!(
                refusal.contains(expected),
                "the refusal names the rule '{expected}' for '{label}': {refusal}",
            );
        }
        assert!(
            workspace.list_live_threads(&project).is_empty(),
            "a refused label mints no thread entry",
        );
    }

    /// A pooled handle whose session task is gone is not a session: the
    /// spawn fast path handed it back as a success, so no child started,
    /// the client read "no session task registered", and every later spawn
    /// repeated it (#2683). The spawn must rebuild the task instead.
    #[tokio::test]
    async fn a_spawn_rebuilds_a_pooled_handle_whose_task_is_gone() {
        let dir = tempdir().expect("tempdir");
        write_forge_toml(dir.path(), FIXTURE_PROJECT_PATH);
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        workspace.seed_test_ready_account("Stargate");
        let view = workspace.list_projects().into_iter().next().expect("fixture project");
        let key = SessionSlot::orchestrator(&view.org, &view.name);
        // The poison is the shape a dropped task leaves: an ANSWERED
        // teardown signal (a presence check passes it) and a command sender
        // whose task has gone.
        let (stale, _stale_commands) = Workspace::testing_stub_handle();
        let stale = Arc::new(stale);
        let teardown = workspace.mint_session_teardown(&key).expect("a teardown for the dead task");
        teardown.send_replace(true);
        let (stale_tx, mut stale_rx) = tokio::sync::mpsc::unbounded_channel();
        workspace.command_senders.lock().insert(key.clone(), stale_tx);
        workspace.pool.lock().insert(
            key.clone(),
            crate::workspace::PooledAgent {
                handle: Arc::clone(&stale),
                account: forge_gateway::AccountKey("Stargate".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "stale-id".to_owned(),
            },
        );
        // The cold path's stand-in, so the rebuild launches no real child.
        let (fresh, _fresh_commands) = Workspace::testing_stub_handle();
        workspace.install_test_spawn_handle(fresh);

        let handle = workspace
            .get_agent_handle_at_key(
                crate::target::SessionTarget::Named(view.name.clone()),
                SessionLaunchSettings::default(),
                Some(key.clone()),
                &crate::protocol::SpawnRole::Orchestrator,
                true,
                crate::workspace::SpawnFreshness::Inferred,
            )
            .expect("the spawn rebuilds rather than handing back a dead handle");

        assert!(!Arc::ptr_eq(&handle, &stale), "the stale handle is not the answer");
        assert!(
            workspace.session_is_live(&key),
            "and a session task now consumes the slot the stale handle held",
        );
        assert!(
            matches!(
                stale_rx.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
            ),
            "the stale sender was replaced, so the command channel its old task reads is closed",
        );
    }

    fn fixture_wrapped() -> WrappedPrompt {
        WrappedPrompt {
            id: crate::peers::MessageId::mint(),
            kind: crate::peers::WrappedKind::Message,
            sender_name: "forge".to_owned(),
            sender_org: "Default".to_owned(),
            body: "fyi".to_owned(),
        }
    }

    /// I3 - `handle_deliver_peer_prompt` for an unknown target must not
    /// panic, and its answer must be an error naming the target: the tool's
    /// ack is this handler's own, so a delivery that went nowhere cannot
    /// read as sent (#2342).
    #[tokio::test]
    async fn handle_deliver_peer_prompt_unknown_target_is_an_error() {
        let dir = tempdir().expect("tempdir");
        write_forge_toml(dir.path(), FIXTURE_PROJECT_PATH);
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));

        let caller = SessionSlot::from_str_for_test("caller-1");
        let outcome = handle_deliver_peer_prompt(
            &workspace,
            &caller,
            "no-such-project".to_owned(),
            fixture_wrapped(),
        );

        let refusal = outcome.expect_err("an unknown target is not a delivery");
        assert!(
            refusal.contains("no-such-project"),
            "the refusal names the target that went nowhere: {refusal}",
        );
    }

    /// A wake whose spawn fails inline is not an accepted delivery: the
    /// project handler's own arm expires the parked message, and the ack
    /// says so rather than reading the dispatch's Ok as the wake working
    /// (#2342).
    #[tokio::test]
    async fn a_delivery_whose_wake_fails_is_an_error() {
        let dir = tempdir().expect("tempdir");
        write_forge_toml(dir.path(), FIXTURE_PROJECT_PATH);
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        // A shut boot gate is the cheapest wake that fails with no child.
        workspace.seed_test_gateway_ready(false);
        let caller = SessionSlot::from_str_for_test("caller-wake");
        let wrapped = fixture_wrapped();
        let message_id = wrapped.id.clone();
        let orchestrator = SessionSlot::orchestrator("Default", "forge");

        let outcome = handle_deliver_peer_prompt(&workspace, &caller, "forge".to_owned(), wrapped);

        let refusal = outcome.expect_err("a wake that never started is not a delivery");
        assert!(
            refusal.contains("parked message was returned to you"),
            "the refusal is the parked-bucket read, not the dispatch error arm: {refusal}",
        );
        assert!(
            !workspace.peer_prompt_is_parked(&orchestrator, &message_id),
            "the failed wake's arm expired the parked message",
        );
    }

    /// The running branch's own acceptance: a live orchestrator takes the prompt and
    /// the handler answers Ok, routing a `PromptUnder` to its session. A
    /// branch that answered Err unconditionally would read every peer
    /// message to a live orchestrator as failed.
    #[tokio::test]
    async fn a_delivery_a_running_orchestrator_takes_is_ok() {
        let (workspace, _updates) = Workspace::testing_stub();
        workspace.seed_test_project("forge", "/tmp/forge");
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        // The two facts the running branch resolves on: a pooled handle and
        // a live command sender behind it.
        let (handle, _commands) = Workspace::testing_stub_handle();
        workspace.pool.lock().insert(
            orchestrator.clone(),
            crate::workspace::PooledAgent {
                handle: Arc::new(handle),
                account: forge_gateway::AccountKey("acct-a".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "orchestrator-session".to_owned(),
            },
        );
        let (commands, mut routed) = tokio::sync::mpsc::unbounded_channel();
        workspace.command_senders.lock().insert(orchestrator.clone(), commands);

        let outcome = handle_deliver_peer_prompt(
            &workspace,
            &SessionSlot::from_str_for_test("caller-running"),
            "forge".to_owned(),
            fixture_wrapped(),
        );

        assert!(outcome.is_ok(), "a live session takes the prompt: {outcome:?}");
        match routed.try_recv().expect("the prompt is routed to the orchestrator's session") {
            Command::PromptUnder { text, .. } => {
                assert!(text.contains("fyi"), "the routed prose is the wrapped body: {text}");
            }
            other => panic!("expected PromptUnder; got {other:?}"),
        }
    }

    /// I3 - `handle_deliver_peer_prompt` against a sleeping known
    /// project parks the prompt for that project's orchestrator and triggers a
    /// SpawnProject. The bucket is addressed by `(org, project, label)`,
    /// so no synthetic key is anywhere in the path; the drain side is
    /// pinned in `session_task`, which delivers a parked prompt on the
    /// owner's first `Connected`.
    #[tokio::test]
    async fn handle_deliver_peer_prompt_sleeping_target_parks_for_the_projects_orchestrator() {
        let dir = tempdir().expect("tempdir");
        fs::write(
            forge_toml_path(dir.path()),
            r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "~/Projects/forge"

[[orgs.projects]]
name = "gateway-backend"
path = "~/Projects/gateway-backend"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
        )
        .expect("write forge.toml");
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        // Intercept dispatch so the spawn this delivery triggers does not
        // run inline and expire the park it just made: with no `claude`
        // binary the spawn's failure arm releases the slot, which is the
        // production behaviour but hides the parking under test.
        workspace.enable_test_dispatch_intercept();
        let caller = SessionSlot::from_str_for_test("caller-sleep");
        let w = fixture_wrapped();

        handle_deliver_peer_prompt(&workspace, &caller, "gateway-backend".to_owned(), w.clone())
            .expect("a sleeping target's parked message is an accepted delivery");

        // The sleeping branch parks the envelope for the project's orchestrator
        // under `(org, project, None)`. EXACTLY ONE bucket holds our
        // wrapped prompt - assert on the id as well, so a mis-keyed
        // parking cannot pass by parking twice.
        let parked = workspace.parked_by_slot.lock();
        let bucket = parked
            .get(&crate::SessionSlot::orchestrator("Default", "gateway-backend"))
            .expect("the project's orchestrator bucket");
        assert_eq!(
            bucket.peer.len(),
            1,
            "the project's orchestrator bucket holds the wrapped prompt"
        );
        assert_eq!(
            bucket.peer[0].wrapped.id, w.id,
            "and it is the payload that was handed to the delivery",
        );
        assert_eq!(
            bucket.peer[0].sender, caller,
            "with the SENDER beside it, which is the seat the ack goes back to when the spawn \
             fails - the bucket's own key is the target, so a mutant that parked the target \
             there would pass every other assertion here",
        );
    }

    fn fake_thread_entry(label: &str, key: &str) -> crate::threads::ThreadEntry {
        crate::threads::ThreadEntry {
            label: label.into(),
            charter: "c".into(),
            slot: SessionSlot::from_str_for_test(key),
            session_id: None,
            spawn_nonce: crate::threads::test_spawn_nonce(),
            status: forge_primitives::ThreadLiveness::Running,
            spawned_at: std::time::SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::from_str_for_test("orchestrator-uuid"),
            needs_tag: false,
            is_git_repo_at_spawn: false,
            cwd: None,
            diagnostic: None,
            kick: None,
        }
    }

    /// Buffer tracing output so the delivery path's record can be read back.
    #[derive(Clone, Default)]
    struct LogCapture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for LogCapture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("the capture is not poisoned").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
        type Writer = Self;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn slack_msg(text: &str) -> SlackMessage {
        SlackMessage {
            workspace: "acme".to_owned(),
            conversation: "D1".to_owned(),
            conversation_label: "U9".to_owned(),
            ts: "100.000001".to_owned(),
            thread_ts: None,
            user: Some("U9".to_owned()),
            author: None,
            text: text.to_owned(),
            parent_user_id: None,
            latest_reply: None,
            edited: None,
            files: Vec::new(),
            deleted: false,
            reaction: None,
        }
    }

    fn slack_msg_at(ts: &str, user: &str, text: &str) -> SlackMessage {
        SlackMessage { ts: ts.to_owned(), user: Some(user.to_owned()), ..slack_msg(text) }
    }

    #[test]
    fn a_slack_message_for_a_thread_targets_the_thread_not_the_orchestrator() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/slack-forge");
        let key = ws.list_projects().into_iter().find(|v| v.name == "forge").expect("seeded").key;
        // Delivery routes by the live entry's slot, so the fixture carries
        // the one production derives for this thread.
        let thread_key = crate::SessionSlot::thread("TestOrg", "forge", "tester");
        let mut entry = fake_thread_entry("tester", "thread-uuid");
        entry.slot = thread_key.clone();
        ws.insert_live_thread(&key, entry);

        deliver_slack_message(&ws, "forge", Some("tester"), vec![slack_msg("hello")]);

        let parked =
            ws.parked_by_slot.lock().get(&thread_key).map_or(0, |parked| parked.slack.len());
        assert_eq!(parked, 1, "the message is parked for the thread that subscribed");
        assert_eq!(
            ws.parked_by_slot
                .lock()
                .get(&crate::SessionSlot::orchestrator("TestOrg", "forge"))
                .map_or(0, |parked| parked.slack.len()),
            0,
            "a thread-owned subscription never falls through to the orchestrator",
        );
    }

    /// **A park keeps its marks in flight, never committed.** The block is
    /// buffered for a destination that has not started it, and a park that
    /// commits advances the pump's cursor over messages nothing has run: a
    /// failed or expired park releases the mark, but the cursor has already
    /// moved and the message is lost (#3284). The park answers `Held`, so
    /// the sweep waits, and the expiry gives the claim back for a re-offer.
    #[test]
    fn a_park_expiry_releases_the_parked_batchs_marks() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/slack-park-expiry");
        let key = ws.list_projects().into_iter().find(|v| v.name == "forge").expect("seeded").key;
        let worker_key = crate::SessionSlot::thread("TestOrg", "forge", "tester");
        let mut entry = fake_thread_entry("tester", "worker-uuid");
        entry.slot = worker_key.clone();
        ws.insert_live_thread(&key, entry);

        match deliver_slack_block(
            &ws,
            "forge",
            Some("tester"),
            vec![slack_msg("hello")],
            forge_tools::slack::DeliveryClass::EveryReply,
        ) {
            SlackDelivery::Held { dispatched, held } => {
                assert!(dispatched.is_empty(), "the park dispatched nothing yet");
                assert_eq!(
                    held,
                    vec!["100.000001".to_owned()],
                    "the cursor holds over the parked message",
                );
            }
            _ => panic!("a park answers Held until its prompt starts"),
        }
        let message = slack_msg("hello");
        // Parked and in flight: a claim hands nothing out and the sweep holds.
        let (pending, held) =
            ws.slack.slack_delivery_claim("forge", Some("tester"), vec![message.clone()]);
        assert!(pending.is_empty(), "the park holds the mark");
        assert_eq!(
            held,
            vec!["100.000001".to_owned()],
            "and a re-sweep is told it is in flight rather than skipping it",
        );

        ws.expire_parked_for_slot(
            &worker_key,
            crate::peers::PeerFailureReason::TargetConnectionFailed,
        );
        let (pending, held) = ws.slack.slack_delivery_claim("forge", Some("tester"), vec![message]);
        assert_eq!(pending.len(), 1, "the dropped park gives the mark back to the next sweep");
        assert!(held.is_empty(), "and leaves nothing in flight");
    }

    /// A `Failed` entry is kept by design (its tombstone row stays visible),
    /// but it is NOT live: the thread has no session to drain a bucket and no
    /// spawn coming to make one. So it must not be a delivery target - the
    /// batch would park forever and land as fresh user turns whenever the
    /// thread is next opened, however long that takes (#1208). Routing as if
    /// the thread were gone sends the message to the orchestrator, which wakes the
    /// project the way the orchestrator path always has.
    #[test]
    fn a_slack_message_for_a_failed_thread_goes_to_the_orchestrator_not_a_frozen_bucket() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("forge", "/tmp/slack-failed-thread");
        let project_key =
            ws.list_projects().into_iter().find(|v| v.name == "forge").expect("seeded").key;
        // Delivery resolves the target through the live entry's slot, so the
        // fixture carries the one production derives for this thread.
        let thread_key = crate::SessionSlot::thread("TestOrg", "forge", "tester");
        let mut failed = fake_thread_entry("tester", "thread-uuid");
        failed.slot = thread_key.clone();
        failed.status = forge_primitives::ThreadLiveness::Failed;
        failed.diagnostic = Some("connection closed".to_owned());
        ws.insert_live_thread(&project_key, failed);
        ws.enable_test_dispatch_intercept();

        deliver_slack_message(&ws, "forge", Some("tester"), vec![slack_msg("hello")]);

        assert_eq!(
            ws.parked_by_slot.lock().get(&thread_key).map_or(0, |parked| parked.slack.len()),
            0,
            "a failed thread's slot is not a destination: nothing parks for a bucket nothing \
             will drain",
        );
        let dispatched = ws.drain_test_dispatch_buffer();
        assert!(
            dispatched.iter().any(|c| matches!(
                c,
                crate::protocol::Command::SpawnProject { project_name, .. }
                    if project_name == "forge"
            )),
            "the message wakes the project: {dispatched:?}",
        );
        assert_eq!(
            ws.parked_by_slot
                .lock()
                .get(&crate::SessionSlot::orchestrator("TestOrg", "forge"))
                .map_or(0, |parked| parked.slack.len()),
            1,
            "and waits for the orchestrator the spawn brings up",
        );
    }

    /// **A claim another hand-off holds in flight answers Held.** The block
    /// may contain messages this call never owned, and the caller must learn
    /// which ts it may not advance past.
    #[test]
    fn an_in_flight_claim_answers_held_with_the_held_ts() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/slack-held-claim");
        let message = slack_msg("held elsewhere");
        let (claimed, held) =
            ws.slack.slack_delivery_claim("forge", Some("tester"), vec![message.clone()]);
        assert_eq!(claimed.len(), 1, "another hand-off holds the ts");
        assert!(held.is_empty(), "and this claim is the one taken");

        match deliver_slack_block(
            &ws,
            "forge",
            Some("tester"),
            vec![message.clone()],
            forge_tools::slack::DeliveryClass::EveryReply,
        ) {
            SlackDelivery::Held { dispatched, held } => {
                assert!(dispatched.is_empty(), "this call handed nothing over");
                assert_eq!(held, vec![message.ts.clone()], "and learns the ts it must not pass");
            }
            SlackDelivery::Committed { .. } => panic!("an in-flight claim must answer Held"),
            SlackDelivery::Failed => panic!("an in-flight claim is not a failure"),
        }
    }

    /// **The delivery path emits its class record.** The line is the only
    /// trace of a block that stamped no thread high-water - the duplicate
    /// after a restart it explains - and the emitter's own logging test
    /// drives the lib.rs fixture, not a delivery, so deleting the call from
    /// the path left every suite green.
    #[test]
    fn the_delivery_path_records_the_blocks_class() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/slack-class-record");
        ws.enable_test_dispatch_intercept();

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let delivery = deliver_slack_block(
            &ws,
            "forge",
            Some("tester"),
            vec![slack_msg("the class record")],
            forge_tools::slack::DeliveryClass::MixedBlock,
        );
        assert!(
            matches!(delivery, SlackDelivery::Committed { .. } | SlackDelivery::Held { .. }),
            "the block is handed over rather than failed",
        );

        let log = String::from_utf8_lossy(&capture.0.lock().expect("the capture")).into_owned();
        let line = log
            .lines()
            .find(|line| line.contains("slack_delivery_class"))
            .expect("the delivery path records the block's class");
        assert!(line.contains("MixedBlock"), "and the class the block carried: {line}");
        assert!(line.contains("acme"), "and the workspace the block came from: {line}");
    }

    /// **A partially held block holds both sets in flight.** A claim
    /// another hand-off holds must keep this call's block from counting as
    /// committed, and this call's own routed message is accepted but not
    /// started: the free message still lands, while the cursor waits for
    /// both - on a team thread and on a pooled orchestrator alike.
    #[test]
    fn a_partially_held_block_answers_held_with_what_it_took_in_flight() {
        for (label, team_role, target) in [
            ("thread", Some("tester"), SessionSlot::from_str_for_test("thread-uuid")),
            ("orchestrator", None, SessionSlot::orchestrator("TestOrg", "forge")),
        ] {
            let (ws, _rx) = Workspace::testing_stub();
            ws.seed_test_project("forge", "/tmp/slack-half-held");
            if team_role.is_some() {
                let key =
                    ws.list_projects().into_iter().find(|v| v.name == "forge").expect("seeded").key;
                ws.insert_live_thread(&key, fake_thread_entry("tester", "thread-uuid"));
                ws.mark_session_connected_for_test(&target, "thread-uuid");
            } else {
                // The pooled handle is what the running-orchestrator branch resolves on.
                let (handle, _commands) = Workspace::testing_stub_handle();
                ws.pool.lock().insert(
                    target.clone(),
                    crate::workspace::PooledAgent {
                        handle: Arc::new(handle),
                        account: forge_gateway::AccountKey("acct-a".to_owned()),
                        permission_mode: None,
                        registration: None,
                        session_id: "orchestrator-session".to_owned(),
                    },
                );
            }
            ws.enable_test_dispatch_intercept();

            let taken = slack_msg_at("100.000001", "U9", "held elsewhere");
            let free = slack_msg_at("100.000002", "U9", "free");
            // Another hand-off already holds the first ts.
            let (claimed, _) =
                ws.slack.slack_delivery_claim("forge", team_role, vec![taken.clone()]);
            assert_eq!(claimed.len(), 1, "the claim is taken ({label})");

            match deliver_slack_block(
                &ws,
                "forge",
                team_role,
                vec![taken.clone(), free.clone()],
                forge_tools::slack::DeliveryClass::EveryReply,
            ) {
                SlackDelivery::Held { dispatched, held } => {
                    assert!(
                        dispatched.is_empty(),
                        "accepted is not done: the routed prompt has not started ({label})"
                    );
                    assert_eq!(
                        held,
                        vec![free.ts.clone(), taken.ts.clone()],
                        "this call's routed message and the other claim both hold the cursor \
                         ({label})",
                    );
                }
                SlackDelivery::Committed { .. } => {
                    panic!("a routed delivery must answer Held ({label})")
                }
                SlackDelivery::Failed => panic!("a partial hold is not a failure ({label})"),
            }
            let dispatched = ws.drain_test_dispatch_buffer();
            assert!(
                dispatched.iter().any(|c| matches!(
                    c, crate::protocol::Command::PromptUnder { key, text, .. }
                        if *key == target && text.contains("free")
                )),
                "the free message still reached the {label}: {dispatched:?}",
            );
        }
    }

    /// A live delivery to a connected team thread dispatches the prose AND
    /// echoes the block into that thread's chat. The CLI never echoes a
    /// stdin-injected prompt back, so without the echo the agent works the
    /// message and the user sees nothing; asserting only the echo would let a
    /// regression through where the block paints and the agent never receives it.
    #[test]
    fn deliver_slack_message_to_a_connected_thread_dispatches_and_echoes() {
        let (ws, mut update_rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/slack-thread-echo");
        let key = ws.list_projects().into_iter().find(|v| v.name == "forge").expect("seeded").key;
        ws.insert_live_thread(&key, fake_thread_entry("tester", "thread-uuid"));
        let thread_key = SessionSlot::from_str_for_test("thread-uuid");
        ws.mark_session_connected_for_test(&thread_key, "thread-uuid");
        ws.enable_test_dispatch_intercept();

        deliver_slack_message(&ws, "forge", Some("tester"), vec![slack_msg("hello")]);

        let dispatched = ws.drain_test_dispatch_buffer();
        assert!(
            dispatched.iter().any(|c| matches!(
                c, crate::protocol::Command::Prompt { key, text, .. }
                    | crate::protocol::Command::PromptUnder { key, text, .. }
                    if *key == thread_key && text.contains("hello")
            )),
            "the thread receives the message as a prompt: {dispatched:?}",
        );

        let mut echoed = false;
        while let Ok(frame) = update_rx.try_recv() {
            if matches!(
                &*frame.update,
                crate::protocol::SessionUpdate::SlackMessageAppended { key, prose, .. }
                    if key == &thread_key
                        && prose.starts_with("[Slack")
                        && prose.contains("hello")
            ) {
                echoed = true;
            }
        }
        assert!(
            echoed,
            "a connected thread's delivery emits a SlackMessageAppended echo with the body",
        );
    }

    /// **A routed delivery is accepted, not done.** Its claim stays in
    /// flight until the CLI starts the prompt, and the sweep's cursor holds:
    /// a re-hold or a session that dies before the start can then give the
    /// message back rather than passing over it (#3237).
    #[test]
    fn a_routed_slack_delivery_holds_its_cursor_until_it_starts() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/slack-routed-held");
        let key = ws.list_projects().into_iter().find(|v| v.name == "forge").expect("seeded").key;
        ws.insert_live_thread(&key, fake_thread_entry("tester", "thread-uuid"));
        let thread_key = SessionSlot::from_str_for_test("thread-uuid");
        ws.mark_session_connected_for_test(&thread_key, "thread-uuid");
        ws.enable_test_dispatch_intercept();

        match deliver_slack_block(
            &ws,
            "forge",
            Some("tester"),
            vec![slack_msg("hello")],
            forge_tools::slack::DeliveryClass::EveryReply,
        ) {
            SlackDelivery::Held { dispatched, held } => {
                assert!(dispatched.is_empty(), "nothing is done at the route");
                assert_eq!(
                    held,
                    vec!["100.000001".to_owned()],
                    "the cursor waits for the prompt's start",
                );
            }
            _ => panic!("a routed delivery answers Held until it starts"),
        }
        // The store mark is in flight: a re-sweep keeps waiting rather than
        // skipping the message or re-delivering it.
        let (pending, held) =
            ws.slack.slack_delivery_claim("forge", Some("tester"), vec![slack_msg("hello")]);
        assert!(pending.is_empty(), "the mark is claimed, so a re-run takes nothing");
        assert_eq!(held, vec!["100.000001".to_owned()], "and the sweep holds its cursor");
    }

    /// **A failed route gives its claim back.** The claim is recorded in the
    /// domain before the command is routed, so the task can settle it from
    /// its first sight; a route that never reaches a task takes the record
    /// back with it, or a retry would find the message in flight with
    /// nothing running it (#3225, R1).
    #[test]
    fn a_failed_route_takes_its_recorded_claim_back() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/slack-route-fail");
        let key = ws.list_projects().into_iter().find(|v| v.name == "forge").expect("seeded").key;
        ws.insert_live_thread(&key, fake_thread_entry("tester", "thread-uuid"));
        let thread_key = SessionSlot::from_str_for_test("thread-uuid");
        // The seat reads as connected, but no command sender exists and the
        // dispatch intercept is unarmed: the route has nowhere to land.
        ws.mark_session_connected_for_test(&thread_key, "thread-uuid");
        let (claimed, _) =
            ws.slack.slack_delivery_claim("forge", Some("tester"), vec![slack_msg("hello")]);
        let claim = crate::handoff::SlackHeldDelivery {
            project: "forge".to_owned(),
            team_role: Some("tester".to_owned()),
            messages: claimed,
            thread_stamp: crate::handoff::ThreadStamp::recording(),
        };
        let result = ws.dispatch_workspace_prompt_claiming(
            &thread_key,
            "a slack delivery".to_owned(),
            PromptSource::Slack,
            "slack-1",
            Some(claim),
        );
        assert!(result.is_err(), "the route has no task to reach: {result:?}");

        let (pending, held) =
            ws.slack.slack_delivery_claim("forge", Some("tester"), vec![slack_msg("hello")]);
        assert_eq!(pending.len(), 1, "the failed route frees the claim for a retry");
        assert!(held.is_empty(), "and the retry is not told to wait on a route that never ran");
    }

    /// **A delivery that arrives during a `/new` or `/resume` respawn is
    /// carried, and says so.** The window holds it for the successor rather
    /// than writing it into the process on its way out, the block answers
    /// `Held` so the sweep's cursor waits instead of advancing past a
    /// message that has not run, and the claim travels with the prompt so
    /// the window's close settles it (#3190).
    #[test]
    fn a_slack_delivery_during_a_respawn_is_held_for_the_successor() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/slack-respawn");
        let key = ws.list_projects().into_iter().find(|v| v.name == "forge").expect("seeded").key;
        ws.insert_live_thread(&key, fake_thread_entry("tester", "thread-uuid"));
        let thread_key = SessionSlot::from_str_for_test("thread-uuid");
        ws.mark_session_connected_for_test(&thread_key, "thread-uuid");
        let attempt = ws.begin_respawn(&thread_key, "thread-successor").expect("the seat is free");

        match deliver_slack_block(
            &ws,
            "forge",
            Some("tester"),
            vec![slack_msg("hello")],
            forge_tools::slack::DeliveryClass::EveryReply,
        ) {
            SlackDelivery::Held { dispatched, held } => {
                assert!(dispatched.is_empty(), "nothing reached the occupant on its way out");
                assert_eq!(held, vec!["100.000001".to_owned()], "the ts waits for the successor");
            }
            _ => panic!("a window-held delivery answers Held, not Committed"),
        }
        let closed = ws.close_owned_window(&thread_key, attempt, "test").expect("the window");
        assert_eq!(closed.kind, crate::handoff::WindowKind::Respawn, "the respawn closed");
        let held = closed.held;
        assert_eq!(held.len(), 1, "the delivery waits for the successor: {held:?}");
        assert_eq!(held[0].source, crate::protocol::PromptSource::Slack, "and keeps its source");
        assert!(held[0].text.contains("hello"), "and its words: {held:?}");
        assert!(
            held[0].slack_delivery.as_ref().is_some_and(|claim| claim.thread_stamp.records),
            "the held prompt carries its claim, with the class the delivery records",
        );
        // The release-on-failure half is driven through the real settle in
        // `workspace::tests::a_settled_window_is_closed_by_its_own_attempt`,
        // which frees the claim and ends the press under its reason; a
        // hand-rolled release here would only duplicate it.
    }

    /// **The claim records the class the pass matched, never the live set.**
    /// A destination holding a mentions watch beside the DM class: a reply
    /// the DM block carried records a high-water, and the mentions row must
    /// not poison it. A mention delivered under `MentionsOnly` records none,
    /// even with an all-replies watch live on the destination - the pass's
    /// snapshot decides, not a second read at claim time (#3229).
    #[test]
    fn a_held_claims_class_is_the_passed_one_not_the_live_set() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/slack-class-seam");
        let key = ws.list_projects().into_iter().find(|v| v.name == "forge").expect("seeded").key;
        ws.insert_live_thread(&key, fake_thread_entry("tester", "thread-uuid"));
        let thread_key = SessionSlot::from_str_for_test("thread-uuid");
        ws.mark_session_connected_for_test(&thread_key, "thread-uuid");
        let watch = |target: forge_primitives::slack::SlackSubscriptionTarget| {
            forge_primitives::slack::SlackSubscription {
                id: uuid::Uuid::new_v4(),
                workspace: "acme".to_owned(),
                project: "forge".to_owned(),
                team_role: Some("tester".to_owned()),
                target,
                created_at: std::time::SystemTime::UNIX_EPOCH,
            }
        };
        // The DM class and a mentions watch live on the destination: a DM
        // reply's block is the DM class's, and must record.
        ws.slack.add_slack_subscription(
            watch(forge_primitives::slack::SlackSubscriptionTarget::DirectMessages),
            false,
        );
        ws.slack.add_slack_subscription(
            watch(forge_primitives::slack::SlackSubscriptionTarget::Conversation {
                id: "D1".to_owned(),
                name: None,
                mode: forge_primitives::slack::SlackWatchMode::MentionsOnly,
            }),
            false,
        );

        let attempt = ws.begin_respawn(&thread_key, "thread-successor").expect("the seat is free");
        let delivery = deliver_slack_block(
            &ws,
            "forge",
            Some("tester"),
            vec![slack_msg("hello")],
            forge_tools::slack::DeliveryClass::EveryReply,
        );
        assert!(matches!(delivery, SlackDelivery::Held { .. }), "the window holds it");
        let closed = ws.close_owned_window(&thread_key, attempt, "test").expect("the window");
        let claim = closed.held[0].slack_delivery.as_ref().expect("the held claim");
        assert!(
            claim.thread_stamp.records,
            "the DM class's delivery records beside the mentions watch",
        );

        // An all-replies watch now lives on the destination too; a mention's
        // delivery still records none, because its own class carried none.
        ws.slack.add_slack_subscription(
            watch(forge_primitives::slack::SlackSubscriptionTarget::Conversation {
                id: "D1".to_owned(),
                name: None,
                mode: forge_primitives::slack::SlackWatchMode::All,
            }),
            false,
        );
        let attempt = ws.begin_respawn(&thread_key, "thread-successor").expect("the seat is free");
        let delivery = deliver_slack_block(
            &ws,
            "forge",
            Some("tester"),
            vec![slack_msg_at("100.000002", "U9", "a mention")],
            forge_tools::slack::DeliveryClass::MentionsOnly,
        );
        assert!(matches!(delivery, SlackDelivery::Held { .. }), "the window holds it");
        let closed = ws.close_owned_window(&thread_key, attempt, "test").expect("the window");
        let claim = closed.held[0].slack_delivery.as_ref().expect("the held claim");
        assert!(
            !claim.thread_stamp.records,
            "a mention's delivery records none, whatever the live set holds",
        );

        // A single-message socket event carries no thread read, so its class
        // records none even with an all-replies watch live on the row.
        let attempt = ws.begin_respawn(&thread_key, "thread-successor").expect("the seat is free");
        let delivery = deliver_slack_block(
            &ws,
            "forge",
            Some("tester"),
            vec![slack_msg_at("100.000003", "U9", "one event message")],
            forge_tools::slack::DeliveryClass::Single,
        );
        assert!(matches!(delivery, SlackDelivery::Held { .. }), "the window holds it");
        let closed = ws.close_owned_window(&thread_key, attempt, "test").expect("the window");
        let claim = closed.held[0].slack_delivery.as_ref().expect("the held claim");
        assert!(!claim.thread_stamp.records, "a single event message is not a whole-thread read");

        // **A MixedBlock records nothing either**: the pump could not prove
        // its whole-replies claim, so a stamp would sit above replies the
        // block never carried.
        let attempt = ws.begin_respawn(&thread_key, "thread-successor").expect("the seat is free");
        let delivery = deliver_slack_block(
            &ws,
            "forge",
            Some("tester"),
            vec![slack_msg_at("100.000004", "U9", "a mixed block")],
            forge_tools::slack::DeliveryClass::MixedBlock,
        );
        assert!(matches!(delivery, SlackDelivery::Held { .. }), "the window holds it");
        let closed = ws.close_owned_window(&thread_key, attempt, "test").expect("the window");
        let claim = closed.held[0].slack_delivery.as_ref().expect("the held claim");
        assert!(
            !claim.thread_stamp.records,
            "a block whose whole-replies claim was not proved records no high-water",
        );
    }

    /// **A failed dispatch to a connected thread releases its claim too.**
    /// The thread arm's failure is the one a live-but-wedged session takes;
    /// the sweep's retry must deliver the message rather than read it as
    /// already handed over.
    #[test]
    fn a_failed_thread_dispatch_releases_its_claim_for_the_retry() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/slack-thread-doomed");
        let key = ws.list_projects().into_iter().find(|v| v.name == "forge").expect("seeded").key;
        ws.insert_live_thread(&key, fake_thread_entry("tester", "thread-uuid"));
        let thread_key = SessionSlot::from_str_for_test("thread-uuid");
        ws.mark_session_connected_for_test(&thread_key, "thread-uuid");
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<crate::protocol::Command>();
        drop(rx);
        ws.command_senders.lock().insert(thread_key.clone(), tx);

        assert!(
            !deliver_slack_message(&ws, "forge", Some("tester"), vec![slack_msg("hello")]),
            "a failed thread dispatch tells the sweep to re-run",
        );

        ws.command_senders.lock().remove(&thread_key);
        ws.enable_test_dispatch_intercept();
        // A routed delivery answers Held by design - its claim stays in
        // flight until the prompt starts - so the buffer below carries the
        // proof that the retry was not deduped.
        deliver_slack_message(&ws, "forge", Some("tester"), vec![slack_msg("hello")]);
        let dispatched = ws.drain_test_dispatch_buffer();
        assert!(
            dispatched.iter().any(|c| matches!(
                c, crate::protocol::Command::Prompt { key, text, .. }
                    | crate::protocol::Command::PromptUnder { key, text, .. }
                    if *key == thread_key && text.contains("hello")
            )),
            "and reaches the thread as a prompt: {dispatched:?}",
        );
    }

    /// **A failed dispatch to a running lead releases its claim too.** The
    /// lead arm's release carries the same promise as the worker's: a sweep
    /// must re-offer a message whose hand-off never landed (#3190).
    #[test]
    fn a_failed_lead_dispatch_releases_its_claim_for_the_retry() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/slack-lead-doomed");
        let lead = SessionSlot::orchestrator("TestOrg", "forge");
        // The pool entry is what the running-lead branch resolves on.
        let (handle, _commands) = Workspace::testing_stub_handle();
        ws.pool.lock().insert(
            lead.clone(),
            crate::workspace::PooledAgent {
                handle: Arc::new(handle),
                account: forge_gateway::AccountKey("acct-a".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "lead-session".to_owned(),
            },
        );
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<crate::protocol::Command>();
        drop(rx);
        ws.command_senders.lock().insert(lead.clone(), tx);

        assert!(
            !deliver_slack_message(&ws, "forge", None, vec![slack_msg("hello")]),
            "a failed lead dispatch tells the sweep to re-run",
        );

        ws.command_senders.lock().remove(&lead);
        ws.enable_test_dispatch_intercept();
        // A routed delivery answers Held by design; the buffer below proves
        // the retry was not deduped.
        deliver_slack_message(&ws, "forge", None, vec![slack_msg("hello")]);
        let dispatched = ws.drain_test_dispatch_buffer();
        assert!(
            dispatched.iter().any(|c| matches!(
                c, crate::protocol::Command::PromptUnder { key, text, .. }
                    if *key == lead && text.contains("hello")
            )),
            "and reaches the lead as a prompt: {dispatched:?}",
        );
    }

    /// The delivery path reads the workspace's own threshold, in both
    /// directions: a million-hour threshold leaves the 1970 fixture unmarked
    /// where a wrong key would fall back to 24 hours and mark it, and a
    /// one-hour threshold marks a two-hour-old message where a zero (the
    /// feature off) would not.
    #[test]
    fn a_workspace_threshold_bounds_what_delivery_marks() {
        let dir = tempdir().expect("tempdir");
        let mut config = crate::config::LoadedConfig::empty_for_test();
        config.slack = vec![
            forge_primitives::slack::SlackConfig {
                workspace: "acme".to_owned(),
                token: "xoxp-test".to_owned(),
                app_token: None,
                poll_seconds: 30,
                dm_poll_seconds: 150,
                thread_idle_days: 14,
                stale_after_hours: 1_000_000_000,
            },
            forge_primitives::slack::SlackConfig {
                workspace: "live".to_owned(),
                token: "xoxp-test".to_owned(),
                app_token: None,
                poll_seconds: 30,
                dm_poll_seconds: 150,
                thread_idle_days: 14,
                stale_after_hours: 1,
            },
        ];
        let (ws, mut update_rx) =
            Workspace::testing_stub_with_config(dir.path().to_path_buf(), config)
                .expect("the stub config's [[slack]] entries are well-formed");
        ws.seed_test_project("forge", "/tmp/slack-stale-threshold");
        let key = ws.list_projects().into_iter().find(|v| v.name == "forge").expect("seeded").key;
        ws.insert_live_thread(&key, fake_thread_entry("tester", "thread-uuid"));
        let thread_key = SessionSlot::from_str_for_test("thread-uuid");
        ws.mark_session_connected_for_test(&thread_key, "thread-uuid");
        ws.enable_test_dispatch_intercept();

        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("the clock is past the epoch")
            .as_secs();
        let mut recent = slack_msg_at(&format!("{}.000000", now - 2 * 3_600), "U9", "recent");
        recent.workspace = "live".to_owned();

        deliver_slack_message(&ws, "forge", Some("tester"), vec![slack_msg("hello")]);
        deliver_slack_message(&ws, "forge", Some("tester"), vec![recent]);

        let mut echoes = Vec::new();
        while let Ok(frame) = update_rx.try_recv() {
            if let crate::protocol::SessionUpdate::SlackMessageAppended { key, prose, .. } =
                std::sync::Arc::unwrap_or_clone(frame.update)
                && key == thread_key
            {
                echoes.push(prose);
            }
        }
        let unmarked = echoes
            .iter()
            .find(|prose| prose.contains("hello"))
            .expect("the huge-threshold delivery echoes its block");
        assert!(
            !unmarked.contains(" old"),
            "a million-hour threshold leaves the header unmarked: {unmarked}",
        );
        let marked = echoes
            .iter()
            .find(|prose| prose.contains("recent"))
            .expect("the small-threshold delivery echoes its block");
        assert!(
            marked.contains(", 2h old"),
            "a one-hour threshold marks a two-hour-old message: {marked}",
        );
    }

    /// A thread spawn that fails rolls its live entry back, so no live row
    /// lingers with no session behind it. The failure is the same
    /// `FreshInProject` miss the project-spawn arm hits: the overlay satisfies
    /// `list_projects` but not the config lookup inside the spawn.
    /// A fresh thread is keyed by the id it will run under: minted and
    /// recorded before the child starts, so the registry entry, the pool
    /// and the child's `--session-id` all name one string and `Connected`
    /// has nothing to move. Verified on a thread rather than an orchestrator,
    /// because the thread used to be the path that spawned under a
    /// placeholder and rekeyed later.
    #[tokio::test]
    async fn a_fresh_thread_is_keyed_by_the_id_it_runs_under() {
        let dir = tempdir().expect("tempdir");
        // A repo of this test's own, because it reads the worktree the reply
        // names: the fixture project's gitness must not depend on where the
        // suite runs, and a fixed home path is a git repo on one machine and
        // a plain directory on a runner.
        let repo = tempdir().expect("repo tempdir");
        run_git(repo.path(), &["init", "-q"]);
        run_git(repo.path(), &["config", "user.email", "t@example.com"]);
        run_git(repo.path(), &["config", "user.name", "Test"]);
        run_git(repo.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.path().join("README.md"), "seed").expect("write seed");
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "-q", "-m", "init"]);
        write_forge_toml(dir.path(), &repo.path().to_string_lossy());
        let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
        ws.seed_test_ready_account("Stargate");
        ws.seed_test_gateway_ready(true);
        let key = ws
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("fixture project")
            .key;
        let (tx, rx) = tokio::sync::oneshot::channel();

        handle_spawn_thread(
            &ws,
            key,
            ThreadSpawnArgs {
                label: "tester".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );

        let reply = rx.await.expect("spawn replies").expect("spawn succeeds");
        assert!(
            uuid::Uuid::parse_str(&reply.session_id).is_ok(),
            "the thread is told the id it runs under, not a placeholder: {}",
            reply.session_id,
        );
        // The fixture project is a git repo, so this thread runs in its own
        // worktree and the reply names it: the path an orchestrator uses to find the
        // thread's work has to be the directory the thread actually runs in.
        // Canonical like the CLI's own root: a fixture under `/var` (a
        // symlink to `/private/var` on macOS) would otherwise compare a
        // spelling claude never uses.
        let expected_worktree = std::fs::canonicalize(
            ws.list_projects()
                .into_iter()
                .find(|v| v.name == "forge")
                .expect("fixture project")
                .path,
        )
        .expect("canonical fixture project")
        .join(".claude/worktrees/tester");
        assert_eq!(
            reply.worktree.as_deref(),
            Some(expected_worktree.to_string_lossy().into_owned().as_str()),
            "the reply names the worktree the thread was spawned into",
        );
        let entry = ws
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .and_then(|view| ws.list_live_threads(&view.key).into_iter().next())
            .expect("the thread is registered");
        assert_eq!(
            entry.slot,
            SessionSlot::thread("Default", "forge", "tester"),
            "the registry entry is keyed by the thread's slot",
        );
        assert!(ws.pool.lock().contains_key(&entry.slot), "and so is the pool");
        let stored = {
            let db = ws.db.lock();
            let db = db.as_ref().expect("db");
            crate::store::sessions::get(db, "Default", "forge", "tester")
                .expect("read")
                .and_then(|row| row.session_id)
        };
        assert_eq!(stored.as_deref(), Some(reply.session_id.as_str()), "and the store row");
    }

    /// Drive a spawn that fails at dispatch and return the durable row it
    /// left behind. The project is in the test overlay but not in
    /// `forge.toml`, and the config lookup inside the spawn is what misses.
    ///
    /// A row is seeded first, under the same `(org, project, label)` the
    /// spawn will write, so a missing row afterwards means one was removed
    /// rather than that none was ever written - without it, `is_none()`
    /// passes just as well against a `record_thread_row` that never ran.
    async fn failed_spawn_leftover_row(
        resume_existing: Option<&str>,
        from_boot_respawn: bool,
        seeded_is_git: Option<bool>,
    ) -> Option<crate::store::sessions::SessionRecord> {
        let dir = tempdir().expect("tempdir");
        write_forge_toml(dir.path(), FIXTURE_PROJECT_PATH);
        let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
        ws.seed_test_project("overlayonly", "/tmp/slack-thread-rollback");
        let key = ws
            .list_projects()
            .into_iter()
            .find(|v| v.name == "overlayonly")
            .expect("seeded project present")
            .key;
        {
            let db = ws.db.lock();
            crate::store::sessions::put(
                db.as_ref().expect("db"),
                &crate::store::sessions::SessionRecord {
                    org: "TestOrg".to_owned(),
                    project: "overlayonly".to_owned(),
                    label: "tester".to_owned(),
                    session_id: Some("tester-id".to_owned()),
                    charter: None,
                    kick: None,
                    resume_kick: None,
                    interactive: None,
                    seat_state: None,
                    is_git_repo: seeded_is_git,
                    mcp_families: None,
                    cwd: None,
                    engine: None,
                },
            )
            .expect("seed the row the spawn will write");
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &ws,
            key.clone(),
            ThreadSpawnArgs {
                label: "tester".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            resume_existing,
            from_boot_respawn,
            tx,
        );

        assert!(matches!(rx.await, Ok(Err(_))), "the spawn reports the failure to its caller");
        assert!(
            ws.list_live_threads(&key).is_empty(),
            "and the placeholder entry is rolled back, not left live",
        );
        let db = ws.db.lock();
        crate::store::sessions::get(db.as_ref().expect("db"), "TestOrg", "overlayonly", "tester")
            .expect("read")
    }

    #[tokio::test]
    async fn a_failed_thread_spawn_rolls_the_live_entry_back() {
        let row = failed_spawn_leftover_row(None, false, None).await;
        assert!(
            row.is_none(),
            "the durable row goes with the rollback: left behind, the next boot re-spawns a \
             thread the caller was told had failed",
        );
    }

    /// A RESUME whose dispatch fails keeps its row, because that row is the
    /// only durable handle on the id being resumed - deleting it loses the
    /// thread rather than letting it retry. Nothing else reaches this arm
    /// with the flag set, so without this the guard's negative half is
    /// pinned by nothing.
    #[tokio::test]
    async fn a_failed_resume_spawn_keeps_the_row_holding_the_id() {
        let row = failed_spawn_leftover_row(Some("tester-id"), false, None).await;
        assert_eq!(
            row.and_then(|row| row.session_id).as_deref(),
            Some("tester-id"),
            "the rollback leaves the row that names the id being resumed",
        );
    }

    /// The same for a boot re-spawn, which carries no `resume_existing` when
    /// it comes up fresh under `--new` - so the resume flag alone does not
    /// separate it from a spawn a caller asked for, and the boot flag is
    /// what keeps its row.
    ///
    /// That path mints a new id and writes it over the row, so what the
    /// guard protects here is the row's survival rather than this id: the
    /// boot wave owns the thread, and deleting the row on a failure would
    /// drop it from every later restart.
    #[tokio::test]
    async fn a_failed_boot_respawn_keeps_its_row() {
        let row = failed_spawn_leftover_row(None, true, None).await;
        assert!(row.is_some(), "the boot re-spawn keeps the row a later restart re-spawns from");
    }

    /// A resume may deliver the restart note (or the row's `resume_kick`)
    /// as this connection's kick - the re-spawn decider above hands one
    /// only to a seat that was working, and this test states one
    /// directly to prove it - and that text must not land in the row's
    /// `kick`: that field is the thread's original first turn, and it is
    /// what a later `--new` re-spawn opens the thread with. Written, the
    /// resume text becomes the thread's opening turn for the rest of its
    /// life.
    #[tokio::test]
    async fn a_resume_spawn_leaves_the_stored_kick_alone() {
        let (ws, key, _dir) = spawn_scaffold();
        // The row a real first spawn writes, non-git so the resume runs in
        // the project root rather than a worktree that is not there.
        ws.record_thread_row(
            &key,
            "tester",
            "tester-id",
            "charter",
            Some("original kick"),
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
            None,
        )
        .expect("seed the row the resume re-writes");

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &ws,
            key.clone(),
            ThreadSpawnArgs {
                label: "tester".to_owned(),
                charter: "charter".to_owned(),
                // What `dispatch_thread_respawns` hands a resuming thread.
                kick: Some("This session was restarted by forge; continue.".to_owned()),
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            Some("tester-id"),
            true,
            tx,
        );
        let reply = rx.await.expect("spawn replies");
        assert!(reply.is_ok(), "the resume spawn succeeds: {reply:?}");

        assert_eq!(
            ws.list_live_threads(&key).into_iter().next().and_then(|entry| entry.kick).as_deref(),
            Some("This session was restarted by forge; continue."),
            "the resuming connection is kicked with the resume text",
        );
        let stored = ws
            .thread_rows_for_project(&key)
            .into_iter()
            .find(|row| row.label == "tester")
            .expect("the row survives the resume");
        assert_eq!(
            stored.kick.as_deref(),
            Some("original kick"),
            "the row keeps the thread's original first turn; overwriting it makes the restart \
             note the thread's opening turn on every later --new re-spawn",
        );
    }

    fn spawn_scaffold() -> (Arc<Workspace>, crate::ProjectKey, tempfile::TempDir) {
        let dir = tempdir().expect("tempdir");
        write_forge_toml(dir.path(), FIXTURE_PROJECT_PATH);
        let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
        ws.seed_test_ready_account("Stargate");
        ws.seed_test_gateway_ready(true);
        let key = ws
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("fixture project")
            .key;
        (ws, key, dir)
    }

    /// A spawn whose tree is inside a project `forge.toml` declares is
    /// refused (D3): that project is driven by its own agent, so the
    /// door is a message to it. The refusal comes BEFORE the label is
    /// reserved, the obstruction probed or the row written, so a refused
    /// spawn leaves nothing at all behind.
    ///
    /// The tree is fed in canonical, the way the facade resolves one,
    /// while the declared path is the alias a tempdir hands out - the
    /// shape `/tmp` and a symlinked parent both take - so the refusal has
    /// to resolve both sides rather than compare strings.
    #[tokio::test]
    async fn a_cwd_inside_a_declared_project_is_refused() {
        let (workspace, (_config, projects_dir)) = stub_with_project_cap(5);
        let project = seeded_project(&workspace);
        let inside = std::fs::canonicalize(projects_dir.path().join("notes"))
            .expect("canonical notes path")
            .join("crates");
        std::fs::create_dir_all(&inside).expect("create the nested dir");

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            project.clone(),
            ThreadSpawnArgs {
                label: "trespasser".to_owned(),
                charter: "c".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: Some(inside.to_string_lossy().into_owned()),
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );

        let error = rx.await.expect("reply").expect_err("a declared project's tree is refused");
        assert!(
            error.contains("'notes'") && error.contains("which forge.toml declares"),
            "the refusal names the project and the reason, not merely a path the fixture \
             happens to spell: {error}",
        );
        assert!(
            error.contains("message that project's agent"),
            "and points at the door - a different project's agent: {error}",
        );
        assert!(
            !error.contains("worktree"),
            "the word routes the spawn failure classifier to a worktree-creation failure, \
             which this is not: {error}",
        );
        assert!(
            workspace.list_live_threads(&project).is_empty(),
            "a refused spawn leaves no live thread",
        );
        assert!(
            workspace.thread_rows_for_project(&project).is_empty(),
            "and no durable row, so nothing comes back on the next boot",
        );
    }

    /// The despawn acts on the tree the ROW records, not the project's:
    /// a thread the spawn pointed at another repository keeps its
    /// worktree there, so the dirty probe and the removal have to read
    /// that tree. Composing them against the project path probes a
    /// directory the thread never ran in - today's code would read the
    /// project's tree, find it clean, and block on the dirty one under
    /// the thread's own root instead.
    #[tokio::test]
    async fn a_despawn_reads_the_tree_the_row_records() {
        let (workspace, project_key, project_wt, repo, _config) = git_despawn_fixture("traveller");
        let dir = tempfile::tempdir().expect("store dir");
        workspace.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );

        // The thread's own tree: a sibling repo the spawn pointed it at,
        // with the worktree claude's `--worktree` would have forked.
        let sibling = tempfile::tempdir().expect("sibling repo");
        run_git(sibling.path(), &["init", "-q"]);
        run_git(sibling.path(), &["config", "user.email", "t@example.com"]);
        run_git(sibling.path(), &["config", "user.name", "Test"]);
        run_git(sibling.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(sibling.path().join("README.md"), "seed").expect("write seed");
        run_git(sibling.path(), &["add", "."]);
        run_git(sibling.path(), &["commit", "-q", "-m", "init"]);
        let sibling_root = std::fs::canonicalize(sibling.path()).expect("canonical sibling");
        let thread_wt = sibling_root.join(".claude").join("worktrees").join("traveller");
        std::fs::create_dir_all(thread_wt.parent().expect("wt parent")).expect("mkdir worktrees");
        run_git(
            &sibling_root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "worktree-traveller",
                thread_wt.to_str().expect("utf8 path"),
            ],
        );

        // What the spawn writes: the row names the sibling tree, and the
        // live entry carries the same root.
        workspace
            .record_thread_row(
                &project_key,
                "traveller",
                "traveller-id",
                "charter",
                None,
                None,
                false,
                crate::threads::ThreadTree {
                    is_git_repo: true,
                    cwd: Some(sibling_root.to_string_lossy().into_owned()),
                },
                None,
                None,
            )
            .expect("record the row the despawn reads");
        workspace.remove_latest_thread(&project_key, "traveller");
        let mut entry = fake_git_thread_entry("traveller", "thread-1");
        entry.cwd = Some(sibling_root.clone());
        workspace.insert_live_thread(&project_key, entry);

        // Dirty in the THREAD's tree, clean in the project's: the probe
        // must block on the thread's.
        std::fs::write(thread_wt.join("dirty.txt"), "uncommitted").expect("write dirty file");
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "traveller", false, tx);
        let blocked = rx.await.expect("despawn result");
        let crate::protocol::DespawnResult::Blocked { reason } = blocked else {
            panic!("a dirty worktree in the thread's own tree must block the despawn: {blocked:?}");
        };
        assert!(
            reason.contains("uncommitted or untracked changes"),
            "the reason is the thread's tree's own verdict, not the project's: {reason}",
        );

        // Clean: the despawn removes the worktree under the thread's own
        // tree, not one under the project.
        std::fs::remove_file(thread_wt.join("dirty.txt")).expect("clean the worktree");
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "traveller", false, tx);
        let result = rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "a clean despawn lands: {result:?}",
        );
        assert!(!thread_wt.exists(), "the thread's own worktree is the one removed");
        let reaped = std::process::Command::new("git")
            .args(["branch", "--list", "worktree-traveller"])
            .current_dir(&sibling_root)
            .output()
            .expect("git branch");
        assert!(
            String::from_utf8_lossy(&reaped.stdout).trim().is_empty(),
            "the thread's own tree is where the branch reap aimed: {:?}",
            String::from_utf8_lossy(&reaped.stdout),
        );
        let decoy = std::process::Command::new("git")
            .args(["branch", "--list", "worktree-traveller"])
            .current_dir(repo.path())
            .output()
            .expect("git branch");
        assert!(
            String::from_utf8_lossy(&decoy.stdout).contains("worktree-traveller"),
            "and the project's same-named branch is untouched: {:?}",
            String::from_utf8_lossy(&decoy.stdout),
        );
        assert!(
            project_wt.exists(),
            "as is the worktree the project forked for its own thread of that name: the \
             despawn acted on the thread's tree, not the project's",
        );
    }

    /// A project that is itself a linked worktree: `--worktree <label>`
    /// creates the worktree under the MAIN checkout's `.claude/worktrees`,
    /// because the CLI composes it from the repository's canonical root
    /// (measured on 2.1.280), not from the project path. Recording it
    /// under the project path leaves the despawn's dirty probe reading a
    /// directory nothing created, so the probe answers "could not
    /// determine" and blocks, and a forced despawn leaves the real
    /// worktree and branch behind (#2460).
    #[tokio::test]
    async fn a_linked_worktree_project_records_its_thread_where_the_cli_creates_it() {
        let _binary = MOCK_BINARY.lock().await;
        let main = tempdir().expect("main repo tempdir");
        run_git(main.path(), &["init", "-q"]);
        run_git(main.path(), &["config", "user.email", "t@example.com"]);
        run_git(main.path(), &["config", "user.name", "Test"]);
        run_git(main.path(), &["config", "commit.gpgsign", "false"]);
        fs::write(main.path().join("README.md"), "seed").expect("write seed");
        run_git(main.path(), &["add", "."]);
        run_git(main.path(), &["commit", "-q", "-m", "init"]);
        let main_root = std::fs::canonicalize(main.path()).expect("canonical main");

        // The project path is a linked worktree of that repo, the shape the
        // dev stack builds.
        let holder = tempdir().expect("linked holder");
        let linked = holder.path().join("linked");
        run_git(
            &main_root,
            &["worktree", "add", "-q", "-b", "linked-project", linked.to_str().expect("utf8")],
        );

        let dir = tempdir().expect("config tempdir");
        write_forge_toml(dir.path(), &linked.to_string_lossy());
        let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
        ws.seed_test_ready_account("Stargate");
        ws.seed_test_gateway_ready(true);
        // **The thread's spawn is a warm too**, not only the orchestrator's: the
        // fleet hears the seat before the thread's first browser call.
        let (calls, mut heard) = tokio::sync::mpsc::unbounded_channel();
        ws.install_browser_host(Arc::new(crate::browser::testing::StubHost { calls }));
        let key = ws
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("fixture project")
            .key;

        // Where the CLI creates it: the fixture forks it there itself, so
        // the assertion below compares forge's composition against the
        // CLI's own root rather than against the code under test.
        let created = main_root.join(".claude").join("worktrees").join("labourer");
        fs::create_dir_all(created.parent().expect("wt parent")).expect("mkdir worktrees");
        run_git(
            &main_root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "worktree-labourer",
                created.to_str().expect("utf8 path"),
            ],
        );

        forge_agent::set_test_sdk_binary(Some(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../forge-sdk/tests/fixtures/mock_claude.sh")
                .to_owned(),
        ));
        let mut updates = ws.subscribe_mirror();
        let reply = spawn_reply(&ws, &key, "labourer", false)
            .await
            .expect("reply channel")
            .expect("the spawn is admitted");
        assert_eq!(
            reply.worktree.as_deref(),
            Some(created.to_string_lossy().as_ref()),
            "the recorded worktree must be the directory the CLI creates",
        );
        let slot = SessionSlot::thread("Default", "forge", "labourer");
        let mut warmed = None;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let Ok(Some((what, args))) = tokio::time::timeout(left, heard.recv()).await else {
                break;
            };
            if what == "warm" {
                warmed = Some(args);
                break;
            }
        }
        assert_eq!(
            warmed,
            Some(serde_json::json!(slot)),
            "the thread's spawn path warms its own seat",
        );
        assert_eq!(
            ws.cwd_for_session(&slot),
            Some(created.to_string_lossy().into_owned()),
            "and every read-back composes the same directory",
        );
        // The despawn waits for the thread's child to die, so the session
        // has to be up before it is asked.
        tokio::time::timeout(spawn_wait(), async {
            while let Some(seat) = updates.recv().await {
                if matches!(&*seat.update, SessionUpdate::Connected { key, .. } if *key == slot) {
                    return;
                }
            }
            panic!("the update stream closed before the thread's session connected");
        })
        .await
        .expect("the thread's session reaches Connected");

        // Dirty in the worktree the CLI created: the probe must find it and
        // block for the worktree's own reason, not "could not determine".
        fs::write(created.join("dirty.txt"), "uncommitted").expect("write dirty file");
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&ws, &key, "labourer", false, tx);
        let blocked = rx.await.expect("despawn result");
        let crate::protocol::DespawnResult::Blocked { reason } = blocked else {
            panic!("the dirty probe must find the worktree the CLI created: {blocked:?}");
        };
        assert!(
            reason.contains("uncommitted or untracked changes"),
            "the verdict is the created worktree's own: {reason}",
        );

        fs::remove_file(created.join("dirty.txt")).expect("clean the worktree");
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&ws, &key, "labourer", false, tx);
        let result = rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "a clean despawn lands: {result:?}",
        );
        assert!(!created.exists(), "the worktree the CLI created is the one removed");
        let branches = std::process::Command::new("git")
            .args(["branch", "--list", "worktree-labourer"])
            .current_dir(&main_root)
            .output()
            .expect("git branch");
        assert!(
            String::from_utf8_lossy(&branches.stdout).trim().is_empty(),
            "and the branch behind it is reaped: {:?}",
            String::from_utf8_lossy(&branches.stdout),
        );
        forge_agent::set_test_sdk_binary(None);
    }

    /// A main repo with one linked worktree per name, each declared as a
    /// project of that name. Every one of them composes its threads'
    /// worktrees under the main checkout (#2460), so they share one
    /// `<main>/.claude/worktrees/<label>` namespace. No project declares a
    /// model, so a spawn that gets past the worktree checks dies at the
    /// account walk instead of starting a child.
    fn linked_projects_fixture(
        names: &[&str],
    ) -> (Arc<Workspace>, std::path::PathBuf, Vec<tempfile::TempDir>) {
        let holder = tempdir().expect("holder");
        let main = holder.path().join("main");
        fs::create_dir_all(&main).expect("main dir");
        run_git(&main, &["init", "-q"]);
        run_git(&main, &["config", "user.email", "t@example.com"]);
        run_git(&main, &["config", "user.name", "Test"]);
        run_git(&main, &["config", "commit.gpgsign", "false"]);
        fs::write(main.join("README.md"), "seed").expect("write seed");
        run_git(&main, &["add", "."]);
        run_git(&main, &["commit", "-q", "-m", "init"]);
        let main = std::fs::canonicalize(&main).expect("canonical main");

        let mut projects = String::new();
        for name in names {
            let linked = holder.path().join(name);
            run_git(&main, &["worktree", "add", "-q", "-b", name, linked.to_str().expect("utf8")]);
            let _ = writeln!(
                projects,
                "[[orgs.projects]]\nname = \"{name}\"\npath = \"{}\"\n",
                linked.display()
            );
        }
        let config = tempdir().expect("config tempdir");
        fs::write(
            forge_toml_path(config.path()),
            format!(
                "[[orgs]]\nname = \"Default\"\naccounts = [\"Stargate\"]\n\n{projects}\
                 [[accounts]]\ndisplay_name = \"Stargate\"\ntoken = \"t\"\n\
                 models = [\"claude-sonnet-5\"]\nprovider = \"anthropic\"\n"
            ),
        )
        .expect("write forge.toml");
        let workspace =
            Arc::new(Workspace::new_for_test(config.path().to_owned()).expect("workspace"));
        (workspace, main, vec![holder, config])
    }

    /// The base is repository-global, so two projects of one repo compose
    /// the same worktree path for one label. The one-live-thread guard is
    /// per project, so without this a second spawn would run in the first
    /// thread's tree - and its despawn would delete it. A label that names
    /// a project parked under `.claude/worktrees` is the same collision
    /// against that project's own checkout.
    #[tokio::test]
    async fn a_spawn_refuses_a_worktree_another_project_holds() {
        let (ws, main, _keep) = linked_projects_fixture(&["proj-a", "proj-b"]);
        let key_of = |name: &str| {
            ws.list_projects().into_iter().find(|v| v.name == name).expect("declared project").key
        };
        ws.insert_live_thread(&key_of("proj-a"), fake_git_thread_entry("shared", "thread-1"));

        let err = spawn_reply(&ws, &key_of("proj-b"), "shared", false)
            .await
            .expect("reply channel")
            .expect_err("the shared worktree is refused");
        assert!(err.contains("thread 'shared'"), "the refusal names the holder: {err}");
        assert!(err.contains("proj-a"), "and the project it belongs to: {err}");
        assert!(
            ws.list_live_threads(&key_of("proj-b")).is_empty(),
            "the refused spawn mints nothing",
        );

        // A crashed thread's row still claims its path until the row is
        // closed: refusing is the safe direction.
        let mut failed = fake_git_thread_entry("ghost", "thread-2");
        failed.status = forge_primitives::ThreadLiveness::Failed;
        ws.insert_live_thread(&key_of("proj-b"), failed);
        let err = spawn_reply(&ws, &key_of("proj-a"), "ghost", false)
            .await
            .expect("reply channel")
            .expect_err("the crashed thread's row still claims its tree");
        assert!(
            err.contains("thread 'ghost'") && err.contains("proj-b"),
            "the refusal names the crashed thread and its project: {err}",
        );

        // A seat still spawning holds its tree too: every state counts,
        // not only Running.
        let mut spawning = fake_git_thread_entry("launching", "thread-3");
        spawning.status = forge_primitives::ThreadLiveness::Spawning;
        ws.insert_live_thread(&key_of("proj-b"), spawning);
        let err = spawn_reply(&ws, &key_of("proj-a"), "launching", false)
            .await
            .expect("reply channel")
            .expect_err("a spawning thread's tree is claimed");
        assert!(
            err.contains("thread 'launching'") && err.contains("proj-b"),
            "the refusal names the spawning thread and its project: {err}",
        );

        // A durable row claims the tree even with no in-memory entry:
        // after a restart, before that project's orchestrator connects.
        ws.record_thread_row(
            &key_of("proj-b"),
            "parked",
            "550e8400-e29b-41d4-a716-446655440083",
            "charter",
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: true, cwd: None },
            None,
            None,
        )
        .expect("record proj-b's parked row");
        let err = spawn_reply(&ws, &key_of("proj-a"), "parked", false)
            .await
            .expect("reply channel")
            .expect_err("the durable row claims the composed path");
        assert!(
            err.contains("thread 'parked'") && err.contains("proj-b"),
            "the durable row names its project: {err}",
        );

        // An in-flight claim in another project refuses the spawn even
        // with no entry or row yet: the check and the insert are one step.
        let owner = ws.project_root_for_key(&key_of("proj-a")).expect("proj-a root");
        let claimed = crate::threads::thread_tag_dir(&owner, "held", true);
        let claim = ws
            .claim_worktree(
                &claimed,
                &key_of("proj-a"),
                "held",
                crate::workspace::WorktreeOp::Spawn,
            )
            .expect("claim");
        let err = spawn_reply(&ws, &key_of("proj-b"), "held", false)
            .await
            .expect("reply channel")
            .expect_err("another project's claim refuses the spawn");
        assert!(
            err.contains("in use by the thread 'held'") && err.contains("proj-a"),
            "the refusal names the claim holder: {err}",
        );
        drop(claim);

        // A row from before `is_git_repo` existed still claims its
        // base+label path: refusing on that name is the safe direction.
        let store = tempdir().expect("store dir");
        let db = crate::store::Db::open(&store.path().join("db.redb")).expect("open db");
        crate::store::sessions::put(
            &db,
            &crate::store::sessions::SessionRecord {
                org: "Default".to_owned(),
                project: "proj-b".to_owned(),
                label: "old".to_owned(),
                session_id: None,
                charter: None,
                kick: None,
                resume_kick: None,
                interactive: None,
                seat_state: None,
                is_git_repo: None,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
        )
        .expect("write a row with no recorded gitness");
        ws.install_db_for_test(db);
        let err = spawn_reply(&ws, &key_of("proj-a"), "old", false)
            .await
            .expect("reply channel")
            .expect_err("a gitness-less row still claims the composed path");
        assert!(
            err.contains("thread 'old'") && err.contains("proj-b"),
            "the old row names its project: {err}",
        );

        // A project declared at the path a thread label would compose is
        // its own checkout, not a worktree anyone may reuse or remove.
        let checkout = main.join(".claude").join("worktrees").join("dev");
        fs::create_dir_all(checkout.parent().expect("worktrees root")).expect("mkdir worktrees");
        run_git(
            &main,
            &["worktree", "add", "-q", "-b", "dev-project", checkout.to_str().expect("utf8")],
        );
        ws.seed_test_project("proj-dev", &checkout.to_string_lossy());
        let err = spawn_reply(&ws, &key_of("proj-b"), "dev", false)
            .await
            .expect("reply channel")
            .expect_err("a project's own checkout is refused");
        assert!(err.contains("checkout of project 'proj-dev'"), "the refusal names it: {err}");
    }

    /// The collision check compares real paths: the shared tree reached
    /// through a symlinked spelling is the same tree a live thread holds.
    #[test]
    fn the_collision_check_reads_a_symlinked_spelling_as_the_same_tree() {
        let (ws, main, _keep) = linked_projects_fixture(&["proj-a", "proj-b"]);
        let key_of = |name: &str| {
            ws.list_projects().into_iter().find(|v| v.name == name).expect("declared project").key
        };
        let shared = main.join(".claude").join("worktrees").join("shared");
        fs::create_dir_all(shared.parent().expect("worktrees root")).expect("mkdir worktrees");
        run_git(
            &main,
            &["worktree", "add", "-q", "-b", "worktree-shared", shared.to_str().expect("utf8")],
        );
        ws.insert_live_thread(&key_of("proj-a"), fake_git_thread_entry("shared", "thread-1"));
        let holder = tempdir().expect("alias holder");
        let alias = holder.path().join("shared-alias");
        std::os::unix::fs::symlink(&shared, &alias).expect("symlink");

        let collision = ws.worktree_collision(
            &alias,
            &key_of("proj-b"),
            "shared",
            crate::workspace::WorktreeOp::Spawn,
        );

        assert!(
            collision.as_deref().is_some_and(|reason| reason.contains("thread 'shared'")),
            "the canonical comparison finds the holder through the alias: {collision:?}",
        );
    }

    /// The despawn end of the same collision: removing the shared tree
    /// would delete the other project's live thread's cwd, so it refuses
    /// even when forced and leaves the tree standing.
    #[tokio::test]
    async fn a_despawn_refuses_a_worktree_another_project_holds() {
        let (ws, main, _keep) = linked_projects_fixture(&["proj-a", "proj-b"]);
        let key_of = |name: &str| {
            ws.list_projects().into_iter().find(|v| v.name == name).expect("declared project").key
        };
        let shared = main.join(".claude").join("worktrees").join("shared");
        fs::create_dir_all(shared.parent().expect("worktrees root")).expect("mkdir worktrees");
        run_git(
            &main,
            &["worktree", "add", "-q", "-b", "worktree-shared", shared.to_str().expect("utf8")],
        );
        ws.insert_live_thread(&key_of("proj-a"), fake_git_thread_entry("shared", "a-thread"));
        ws.insert_live_thread(&key_of("proj-b"), fake_git_thread_entry("shared", "b-thread"));

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&ws, &key_of("proj-a"), "shared", true, tx);
        let result = rx.await.expect("despawn result");
        let crate::protocol::DespawnResult::Failed { reason } = result else {
            panic!("a shared worktree must refuse the despawn even when forced: {result:?}");
        };
        assert!(reason.contains("thread 'shared'"), "the reason names the holder: {reason}");
        assert!(reason.contains("proj-b"), "and its project: {reason}");
        assert!(shared.exists(), "the shared tree was not removed");
        assert_eq!(ws.list_live_threads(&key_of("proj-a")).len(), 1, "and the thread stays live");
    }

    /// A despawn consults the same repository-wide claims: while another
    /// project's spawn or cleanup holds the path, it refuses.
    #[tokio::test]
    async fn a_despawn_refuses_a_worktree_another_project_claims() {
        let (ws, main, _keep) = linked_projects_fixture(&["proj-a", "proj-b"]);
        let key_of = |name: &str| {
            ws.list_projects().into_iter().find(|v| v.name == name).expect("declared project").key
        };
        let shared = main.join(".claude").join("worktrees").join("shared");
        fs::create_dir_all(shared.parent().expect("worktrees root")).expect("mkdir worktrees");
        run_git(
            &main,
            &["worktree", "add", "-q", "-b", "worktree-shared", shared.to_str().expect("utf8")],
        );
        ws.insert_live_thread(&key_of("proj-b"), fake_git_thread_entry("shared", "b-thread"));
        let claim = ws
            .claim_worktree(
                &shared,
                &key_of("proj-a"),
                "shared",
                crate::workspace::WorktreeOp::Spawn,
            )
            .expect("proj-a holds the path");

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&ws, &key_of("proj-b"), "shared", true, tx);
        let result = rx.await.expect("despawn result");
        let crate::protocol::DespawnResult::Failed { reason } = result else {
            panic!("a claimed worktree refuses the despawn: {result:?}");
        };
        assert!(
            reason.contains("in use by the thread 'shared'") && reason.contains("proj-a"),
            "the reason names the claim holder: {reason}",
        );
        assert!(shared.exists(), "the claimed tree was not removed");
        drop(claim);
    }

    /// A linked project's worktree sits under the MAIN checkout, and the
    /// despawn-side conversion is what lets the leftover fallback aim
    /// there: composing against the project path refuses a directory that
    /// is not under its `.claude/worktrees` and leaves it behind.
    #[tokio::test]
    async fn despawn_removes_a_deregistered_leftover_in_a_linked_project() {
        let (ws, main, _keep) = linked_projects_fixture(&["proj-a"]);
        let key = ws.list_projects().into_iter().next().expect("declared project").key;
        let leftover = main.join(".claude").join("worktrees").join("leftover");
        fs::create_dir_all(leftover.parent().expect("worktrees root")).expect("mkdir worktrees");
        run_git(
            &main,
            &["worktree", "add", "-q", "-b", "worktree-leftover", leftover.to_str().expect("utf8")],
        );
        // The state a failed delete leaves: deregistered, directory on
        // disk.
        fs::remove_dir_all(main.join(".git").join("worktrees").join("leftover"))
            .expect("deregister the worktree");
        let refused = std::process::Command::new("git")
            .args(["worktree", "remove", "--force", leftover.to_str().expect("utf8 path")])
            .current_dir(leftover.parent().expect("wt parent"))
            .output()
            .expect("spawn git");
        assert!(
            !refused.status.success(),
            "fixture precondition: git refuses the deregistered leftover outright"
        );
        ws.insert_live_thread(&key, fake_git_thread_entry("leftover", "thread-1"));

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&ws, &key, "leftover", true, tx);
        let result = rx.await.expect("despawn result");
        assert!(
            matches!(
                result,
                crate::protocol::DespawnResult::Despawned {
                    worktree_cleanup_warning: None,
                    branch_cleanup_warning: None,
                }
            ),
            "the leftover is removed under the main checkout: {result:?}"
        );
        assert!(!leftover.exists(), "the leftover directory is gone");
    }

    /// The one handle on the process-wide mock-binary slot below: the case
    /// that drives it holds this for its span, so no sibling case can spawn
    /// against a mock it did not ask for (or against the clearing of one).
    static MOCK_BINARY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// How long a case waits for a spawn's first event: the SDK's own
    /// handshake budget plus a settle margin - a wait shorter than the
    /// budget under it fails a machine that is merely slow.
    fn spawn_wait() -> std::time::Duration {
        forge_sdk::INIT_HANDSHAKE_TIMEOUT + std::time::Duration::from_secs(5)
    }

    /// The real mock wrapped so the child's death throes write into the
    /// worktree: after its stdin closes (the despawn's first teardown act)
    /// it waits `throes`, recreates the path and writes, then exits. The
    /// path is baked in because nothing tells the child where its worktree
    /// is - the real CLI derives it from `--worktree`, which the mock
    /// ignores. The write also lands a marker OUTSIDE the worktree, which
    /// is what lets the case prove the throes really ran: inside, the
    /// removal erases the evidence along with the write.
    ///
    /// The wrapper ignores TERM because close SIGTERMs a child still alive
    /// at the 1 s EOF grace, and its throes model a child that lives past
    /// the grace until they finish.
    fn death_throes_mock(
        dir: &std::path::Path,
        worktree: &std::path::Path,
        throes: std::time::Duration,
    ) -> String {
        use std::os::unix::fs::PermissionsExt as _;
        let real =
            concat!(env!("CARGO_MANIFEST_DIR"), "/../forge-sdk/tests/fixtures/mock_claude.sh");
        let wrapper = dir.join("death-throes-mock");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/bash\n\
                 if [ \"${{FORGE_TEST_SIGNALS_RESET:-}}\" != \"1\" ]; then\n\
                 \x20   export FORGE_TEST_SIGNALS_RESET=1\n\
                 \x20   exec python3 -c 'import os, signal, sys; signal.signal(signal.SIGTERM, signal.SIG_DFL); signal.signal(signal.SIGHUP, signal.SIG_DFL); os.execvp(sys.argv[1], sys.argv[1:])' \"$0\" \"$@\"\n\
                 fi\n\
                 trap '' TERM\n\
                 {real} \"$@\"\n\
                 /bin/sleep {throes}\n\
                 mkdir -p {wt} && printf 'wrote while dying\\n' > {wt}/late-write.txt\n\
                 printf 'throes ran\\n' > {marker}\n",
                real = real,
                throes = throes.as_secs_f64(),
                wt = worktree.display(),
                marker = death_throes_marker(dir).display(),
            ),
        )
        .expect("write the death-throes mock");
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).expect("+x");
        wrapper.to_string_lossy().into_owned()
    }

    /// Where the death-throes mock records that its dying write ran.
    fn death_throes_marker(dir: &std::path::Path) -> std::path::PathBuf {
        dir.join("death-throes-ran")
    }

    /// **The despawn must take the thread's session down before the
    /// worktree.** The incident (#1767): the worktree came out at 15:47:08
    /// while the session's child was still alive for five seconds more,
    /// and in that gap the dying vite wrote its cache back into the path
    /// the removal had already taken. The despawn used to overlap them -
    /// teardown released the session and returned, the disconnect reaped
    /// the child asynchronously, and `DespawnCleanup` removed the worktree
    /// immediately.
    ///
    /// This drives exactly that shape: a real thread session over a mock
    /// child that, once its stdin closes, waits and then writes into the
    /// worktree before it exits. The despawn must not come back - and so
    /// must not remove anything - before that child is dead.
    #[tokio::test]
    async fn a_despawn_holds_the_removal_until_the_thread_child_has_died() {
        let _binary = MOCK_BINARY.lock().await;
        let dir = tempdir().expect("config tempdir");
        let repo = tempdir().expect("repo tempdir");
        run_git(repo.path(), &["init", "-q"]);
        run_git(repo.path(), &["config", "user.email", "t@example.com"]);
        run_git(repo.path(), &["config", "user.name", "Test"]);
        run_git(repo.path(), &["config", "commit.gpgsign", "false"]);
        fs::write(repo.path().join("README.md"), "seed").expect("write seed");
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "-q", "-m", "init"]);
        let repo_root = std::fs::canonicalize(repo.path()).expect("canonical repo");
        write_forge_toml(dir.path(), &repo_root.to_string_lossy());
        let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
        ws.seed_test_ready_account("Stargate");
        ws.seed_test_gateway_ready(true);
        let key = ws
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("fixture project")
            .key;

        // The worktree `--worktree dying` would fork (the mock ignores the
        // flag, so the fixture forks it).
        let wt = repo_root.join(".claude").join("worktrees").join("dying");
        std::fs::create_dir_all(wt.parent().expect("wt parent")).expect("mkdir worktrees");
        run_git(
            &repo_root,
            &["worktree", "add", "-q", "-b", "worktree-dying", wt.to_str().expect("utf8")],
        );
        // The dying child's write is a build artifact git ignores - the
        // incident's vite cache - so the removal it races is the ordinary
        // one, not the dirty-worktree refusal.
        let excludes = dir.path().join("excludes");
        fs::write(&excludes, "late-write.txt\n").expect("write excludes");
        run_git(&repo_root, &["config", "core.excludesFile", excludes.to_str().expect("utf8")]);

        let throes = std::time::Duration::from_secs(2);
        forge_agent::set_test_sdk_binary(Some(death_throes_mock(dir.path(), &wt, throes)));

        let mut updates = ws.subscribe_mirror();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &ws,
            key.clone(),
            ThreadSpawnArgs {
                label: "dying".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        rx.await.expect("spawn replies").expect("spawn succeeds");
        // The despawn has an ordering to enforce only once the child is up
        // and holding its stdin; Connected is that moment. A stream that
        // ends first is a failure too - the wait must not read as settled
        // on a closed channel.
        let slot = SessionSlot::thread("Default", "forge", "dying");
        tokio::time::timeout(spawn_wait(), async {
            while let Some(seat) = updates.recv().await {
                if matches!(&*seat.update, SessionUpdate::Connected { key, .. } if *key == slot) {
                    return;
                }
            }
            panic!("the update stream closed before the thread's session connected");
        })
        .await
        .expect("the thread's session reaches Connected");

        let started = std::time::Instant::now();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&ws, &key, "dying", false, tx);
        let result = rx.await.expect("despawn result");
        let elapsed = started.elapsed();

        assert!(
            matches!(
                result,
                crate::protocol::DespawnResult::Despawned {
                    worktree_cleanup_warning: None,
                    branch_cleanup_warning: None,
                }
            ),
            "the despawn lands clean: {result:?}",
        );
        assert!(
            elapsed >= throes,
            "the despawn must not report the thread gone before its child is dead: it came back \
             after {elapsed:?}, while the child was still alive for {throes:?} of its death",
        );
        assert!(
            death_throes_marker(dir.path()).exists(),
            "the child's dying write really ran before the despawn came back",
        );
        assert!(
            !wt.exists(),
            "and the removal must come after the child's last write: a write landing in the \
             already-removed path is exactly the leftover this ordering exists to prevent",
        );
        forge_agent::set_test_sdk_binary(None);
    }

    // ---- auto-heal over the mock child -------------------------------------

    /// `forge.toml` with the `[sessions]` backoff the heal tests run on:
    /// real seconds would make a three-restart case wait out 5+30+120 s.
    fn write_heal_toml(dir: &std::path::Path, project_path: &str) {
        fs::write(
            forge_toml_path(dir),
            format!(
                r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "{project_path}"
model = "claude-sonnet-5"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[sessions]
heal_backoff = ["150ms", "200ms", "300ms"]
heal_stable = "30s"
"#
            ),
        )
        .expect("write forge.toml");
    }

    /// The real mock wrapped so runs `die_from..=die_through` die of their
    /// own accord shortly after the handshake, which is what forge sees as
    /// a subprocess that closed mid-run. Every later run stays up. The run
    /// count is left on disk, which is how a case proves how many children
    /// ever started.
    fn heal_mock(dir: &std::path::Path, die_from: u32, die_through: u32) -> String {
        use std::os::unix::fs::PermissionsExt as _;
        let real =
            concat!(env!("CARGO_MANIFEST_DIR"), "/../forge-sdk/tests/fixtures/mock_claude.sh");
        let wrapper = dir.join("heal-mock");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/bash\n\
                 runs={runs}\n\
                 n=$(( $(cat \"$runs\" 2>/dev/null || echo 0) + 1 ))\n\
                 echo \"$n\" > \"$runs\"\n\
                 {real} \"$@\" <&0 & child=$!\n\
                 if [[ \"$n\" -ge {die_from} && \"$n\" -le {die_through} ]]; then\n\
                   ( /bin/sleep 0.6; kill -9 \"$child\" 2>/dev/null ) &\n\
                 fi\n\
                 wait \"$child\"\n",
                real = real,
                runs = dir.join("heal-mock-runs").display(),
                die_from = die_from,
                die_through = die_through,
            ),
        )
        .expect("write the heal mock");
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).expect("+x");
        wrapper.to_string_lossy().into_owned()
    }

    /// How many mock children have started.
    fn mock_runs(dir: &std::path::Path) -> u32 {
        fs::read_to_string(dir.join("heal-mock-runs"))
            .ok()
            .and_then(|raw| raw.trim().parse().ok())
            .unwrap_or(0)
    }

    /// Every update up to and including the one that satisfies `done`, before
    /// `spawn_wait` runs out. The frames are kept rather than matched one by
    /// one, because a case that waits for two things cannot know which
    /// arrives first.
    async fn await_updates(
        updates: &mut tokio::sync::mpsc::UnboundedReceiver<crate::update_fanout::SeatUpdate>,
        what: &str,
        mut done: impl FnMut(&[std::sync::Arc<SessionUpdate>]) -> bool,
    ) -> Vec<std::sync::Arc<SessionUpdate>> {
        let mut seen = Vec::new();
        tokio::time::timeout(spawn_wait(), async {
            while let Some(seat) = updates.recv().await {
                seen.push(std::sync::Arc::clone(&seat.update));
                if done(&seen) {
                    return;
                }
            }
            panic!("the update stream closed before {what}");
        })
        .await
        .unwrap_or_else(|_| {
            let shapes: Vec<String> = seen.iter().map(|update| shape(update)).collect();
            panic!("timed out waiting for {what}; saw {shapes:?}")
        });
        seen
    }

    /// An update's variant and, where it has one, the seat it names: enough
    /// to read a timeout without the payloads.
    fn shape(update: &SessionUpdate) -> String {
        let debug = format!("{update:?}");
        let head = debug.split_whitespace().next().unwrap_or("?");
        let at = update.slot().map_or_else(String::new, |slot| format!("@{}", slot.display()));
        match update {
            SessionUpdate::ChatAppended { msg, .. } => {
                let text = user_text(msg);
                format!("{head}{at}({}..)", text.chars().take(40).collect::<String>())
            }
            _ => format!("{head}{at}"),
        }
    }

    /// The next update `wants` accepts, before `spawn_wait` runs out.
    async fn await_update(
        updates: &mut tokio::sync::mpsc::UnboundedReceiver<crate::update_fanout::SeatUpdate>,
        what: &str,
        mut wants: impl FnMut(&SessionUpdate) -> bool,
    ) -> std::sync::Arc<SessionUpdate> {
        await_updates(updates, what, |seen| seen.iter().any(|update| wants(update)))
            .await
            .pop()
            .expect("a matched update")
    }

    /// **The budget is the bound**: a child that keeps dying gets three
    /// restarts and then one escalation, and no fourth child is ever
    /// started. Catches a supervisor that spins past its cap.
    #[tokio::test]
    async fn a_crash_loop_stops_after_three_restarts_and_escalates() {
        let _binary = MOCK_BINARY.lock().await;
        let (dir, _project, ws) = heal_fixture();
        // Run 1 is the orchestrator; runs 2..=5 are the thread's four deaths.
        forge_agent::set_test_sdk_binary(Some(heal_mock(dir.path(), 2, 5)));
        let mut updates = ws.subscribe_mirror();
        let orchestrator = start_orchestrator(&ws, &mut updates).await;
        let slot = SessionSlot::thread("Default", "forge", "probe-heal");
        spawn_mock_thread(&ws, &orchestrator, "probe-heal").await;

        let seen = await_updates(&mut updates, "the escalation", |seen| {
            seen.iter().any(|update| {
                matches!(
                    update.as_ref(),
                    SessionUpdate::PeerEnvelopeAppended { key, wrapped, .. }
                        if *key == orchestrator && wrapped.body.contains("Left Failed after 3 restarts")
                )
            })
        })
        .await;
        assert_eq!(
            mock_runs(dir.path()),
            5,
            "the orchestrator, the first thread and its three resumes"
        );
        assert_eq!(connects(&seen, &slot), 4, "the first connect and three restarts");

        // Nothing starts a fourth child once the budget is spent.
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        assert_eq!(mock_runs(dir.path()), 5, "no fourth restart after the escalation");
        assert!(ws.heal_progress(&slot).is_none(), "the seat is left failed, not restarting");

        // Every death was reported, the escalation last.
        let notices: Vec<String> = seen
            .iter()
            .filter_map(|update| match update.as_ref() {
                SessionUpdate::PeerEnvelopeAppended { key, wrapped, .. }
                    if *key == orchestrator =>
                {
                    Some(wrapped.body.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(notices.len(), 4, "one notice per death: {notices:?}");
        assert!(
            notices.last().is_some_and(|body| body.contains("Left Failed after 3 restarts")),
            "and the last is the escalation: {notices:?}",
        );
        forge_agent::set_test_sdk_binary(None);
    }

    /// **A despawn never heals.** The stop owns the seat, so the death its
    /// own teardown causes must not bring the thread back.
    #[tokio::test]
    async fn a_despawned_thread_does_not_heal() {
        let _binary = MOCK_BINARY.lock().await;
        let (dir, _project, ws) = heal_fixture();
        forge_agent::set_test_sdk_binary(Some(heal_mock(dir.path(), 2, 2)));
        let mut updates = ws.subscribe_mirror();
        let orchestrator = start_orchestrator(&ws, &mut updates).await;
        let key = forge_key(&ws);
        let slot = SessionSlot::thread("Default", "forge", "probe-heal");
        spawn_mock_thread(&ws, &orchestrator, "probe-heal").await;
        await_update(
            &mut updates,
            "the thread's first connect",
            |update| matches!(update, SessionUpdate::Connected { key, .. } if *key == slot),
        )
        .await;

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&ws, &key, "probe-heal", false, tx);
        rx.await.expect("despawn result");

        // The child dies 0.6 s in; a heal that wrongly fired would start a
        // new one 150 ms after that.
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert_eq!(mock_runs(dir.path()), 2, "nothing was started for the stop's own death");
        assert!(ws.heal_progress(&slot).is_none(), "the seat is not restarting");
        forge_agent::set_test_sdk_binary(None);
    }

    /// **A seat with no durable row is not forge's to bring back**: a row
    /// deleted under a live seat leaves a death with nothing a resume could
    /// return, and it stays dead until a person starts it.
    #[tokio::test]
    async fn an_ad_hoc_seats_death_does_not_heal() {
        let _binary = MOCK_BINARY.lock().await;
        let (dir, _project, ws) = heal_fixture();
        forge_agent::set_test_sdk_binary(Some(heal_mock(dir.path(), 2, 2)));
        let mut updates = ws.subscribe_mirror();
        let orchestrator = start_orchestrator(&ws, &mut updates).await;
        let key = forge_key(&ws);
        let slot = SessionSlot::thread("Default", "forge", "probe-heal");
        spawn_mock_thread(&ws, &orchestrator, "probe-heal").await;
        await_update(
            &mut updates,
            "the thread's first connect",
            |update| matches!(update, SessionUpdate::Connected { key, .. } if *key == slot),
        )
        .await;

        assert!(
            ws.delete_thread_row(&key, "probe-heal").expect("the row is deleted"),
            "precondition: the row existed",
        );

        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert_eq!(mock_runs(dir.path()), 2, "no child was started for the ad-hoc death");
        assert!(ws.heal_progress(&slot).is_none(), "the seat is not restarting");
        forge_agent::set_test_sdk_binary(None);
    }

    /// Wait until `done` holds, polling every 20 ms, up to `spawn_wait`.
    async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        tokio::time::timeout(spawn_wait(), async {
            while !done() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    /// **An orchestrator whose project tree is gone fails every attempt with the
    /// tree's own reason and escalates at the cap**, rather than reporting a
    /// generic failure or resting as if it had come back.
    #[tokio::test]
    async fn an_orchestrator_whose_project_tree_is_gone_escalates_at_the_cap() {
        let _binary = MOCK_BINARY.lock().await;
        let (dir, project, ws) = heal_fixture();
        // Run 1 is the orchestrator, which then dies; its resumes never start.
        forge_agent::set_test_sdk_binary(Some(heal_mock(dir.path(), 1, 1)));
        let mut updates = ws.subscribe_mirror();
        let orchestrator = start_orchestrator(&ws, &mut updates).await;
        let root = std::fs::canonicalize(project.path()).expect("canonical tree");
        fs::remove_dir_all(&root).expect("remove the tree");

        // The orchestrator's child dies of its own accord, the first attempt is
        // scheduled, and then every attempt is refused by the gone tree
        // until the budget runs out.
        wait_until("the first attempt", || ws.heal_progress(&orchestrator).is_some()).await;
        wait_until("the budget to run out", || ws.heal_progress(&orchestrator).is_none()).await;

        let reason =
            ws.spawn_failure(&orchestrator).expect("the last attempt's reason stays on the row");
        assert!(reason.contains("spawn failed"), "the refusal's own words: {reason}");
        assert!(
            reason.contains(root.to_string_lossy().as_ref()),
            "the tree the attempt could not enter: {reason}",
        );
        // The first spawn's Spawning frame went with the connect; every
        // frame left on the stream is one heal attempt taking the tree on.
        let mut attempts = 0;
        while let Ok(seat) = updates.try_recv() {
            if matches!(&*seat.update, SessionUpdate::Spawning { key, .. } if *key == orchestrator)
            {
                attempts += 1;
            }
        }
        assert_eq!(attempts, 3, "the cap's three attempts were each made, then it escalated");
        assert_eq!(mock_runs(dir.path()), 1, "no resume ever started a child");
        forge_agent::set_test_sdk_binary(None);
    }

    /// **A thread whose worktree is gone comes back anyway**: the heal
    /// resumes through the boot re-spawn path, which re-creates the tree the
    /// thread needs rather than refusing to start. This is the
    /// inference-shop death's shape.
    #[tokio::test]
    async fn a_dead_threads_missing_worktree_is_recreated_by_the_heal() {
        let _binary = MOCK_BINARY.lock().await;
        let dir = tempdir().expect("config tempdir");
        let repo = tempdir().expect("repo tempdir");
        run_git(repo.path(), &["init", "-q"]);
        run_git(repo.path(), &["config", "user.email", "t@example.com"]);
        run_git(repo.path(), &["config", "user.name", "Test"]);
        run_git(repo.path(), &["config", "commit.gpgsign", "false"]);
        fs::write(repo.path().join("README.md"), "seed").expect("write seed");
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "-q", "-m", "init"]);
        let repo_root = std::fs::canonicalize(repo.path()).expect("canonical repo");
        // The worktree `--worktree probe-heal` names: the mock ignores the
        // flag, so the fixture forks it the way the CLI would.
        let worktree = repo_root.join(".claude/worktrees/probe-heal");
        std::fs::create_dir_all(worktree.parent().expect("worktrees dir")).expect("mkdir");
        run_git(
            &repo_root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "worktree-probe-heal",
                worktree.to_str().expect("utf8"),
            ],
        );
        write_heal_toml(dir.path(), &repo_root.to_string_lossy());
        let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
        ws.seed_test_ready_account("Stargate");
        ws.seed_test_gateway_ready(true);
        ws.start_kick_dispatcher();
        forge_agent::set_test_sdk_binary(Some(heal_mock(dir.path(), 2, 2)));

        let mut updates = ws.subscribe_mirror();
        let orchestrator = start_orchestrator(&ws, &mut updates).await;
        let slot = SessionSlot::thread("Default", "forge", "probe-heal");
        spawn_mock_thread(&ws, &orchestrator, "probe-heal").await;
        await_update(
            &mut updates,
            "the thread's first connect",
            |update| matches!(update, SessionUpdate::Connected { key, .. } if *key == slot),
        )
        .await;
        // Working when the tree goes, so the heal's resume carries the
        // restart note this test waits on. The domain's own predicate holds
        // the state, so no later event sync can park the row first.
        ws.domain_session_for(&slot).expect("domain").lock().background_work = true;
        ws.record_seat_state(&slot, crate::store::sessions::SeatState::Working);

        // The tree the thread needs disappears while it is up; the resume
        // is what must put it back. The registration goes with it, so the
        // re-create is a fresh `git worktree add` rather than a repair.
        fs::remove_dir_all(&worktree).expect("remove the worktree");
        run_git(&repo_root, &["worktree", "prune"]);
        assert!(!worktree.is_dir(), "precondition: the worktree is gone");

        // The scan starts after the first connect, so the restart is one
        // more connect on the same seat.
        let seen = await_updates(&mut updates, "the restart and its note", |seen| {
            connects(seen, &slot) >= 1 && heard(seen, &slot, "This session was restarted by forge")
        })
        .await;
        assert_eq!(connects(&seen, &slot), 1, "the seat came back despite the missing tree");
        assert!(worktree.is_dir(), "the resume re-created the worktree the thread needs");
        forge_agent::set_test_sdk_binary(None);
    }

    fn user_text(msg: &forge_primitives::Message) -> String {
        let forge_primitives::Message::User { message, .. } = msg else {
            return String::new();
        };
        message
            .content
            .iter()
            .filter_map(|block| match block {
                forge_primitives::ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Whether `seen` holds a chat row on `slot` whose user text contains
    /// `needle`.
    fn heard(seen: &[std::sync::Arc<SessionUpdate>], slot: &SessionSlot, needle: &str) -> bool {
        seen.iter().any(|update| match update.as_ref() {
            SessionUpdate::ChatAppended { key, msg, .. } => {
                key == slot && user_text(msg).contains(needle)
            }
            _ => false,
        })
    }

    /// How many connects on `slot` `seen` holds.
    fn connects(seen: &[std::sync::Arc<SessionUpdate>], slot: &SessionSlot) -> usize {
        seen.iter()
            .filter(|update| matches!(update.as_ref(), SessionUpdate::Connected { key, .. } if key == slot))
            .count()
    }

    /// A project the mock can be spawned into, with the heal `[sessions]`
    /// table. The project is not a git repo, so its threads run in the
    /// project root and forge's first-connect worktree check stays out of
    /// the way - a git thread needs the worktree the mock never creates,
    /// which the worktree case builds for itself.
    fn heal_fixture() -> (tempfile::TempDir, tempfile::TempDir, Arc<Workspace>) {
        let dir = tempdir().expect("config tempdir");
        let project = tempdir().expect("project tempdir");
        let root = std::fs::canonicalize(project.path()).expect("canonical project");
        write_heal_toml(dir.path(), &root.to_string_lossy());
        let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
        ws.seed_test_ready_account("Stargate");
        ws.seed_test_gateway_ready(true);
        // The server starts this at boot; a kick a thread is meant to
        // continue on would otherwise sit in the queue forever.
        ws.start_kick_dispatcher();
        (dir, project, ws)
    }

    /// Start the project's orchestrator over the mock and wait for it, so a thread's
    /// notice lands in a running chat rather than spawning the orchestrator in the
    /// middle of the case.
    async fn start_orchestrator(
        ws: &Arc<Workspace>,
        updates: &mut tokio::sync::mpsc::UnboundedReceiver<crate::update_fanout::SeatUpdate>,
    ) -> SessionSlot {
        let orchestrator = SessionSlot::orchestrator("Default", "forge");
        crate::spawn::handle_spawn_project(
            ws,
            "forge",
            forge_agent::client::SessionLaunchSettings::default(),
        )
        .expect("the orchestrator spawns");
        await_update(
            updates,
            "the orchestrator's connect",
            |update| matches!(update, SessionUpdate::Connected { key, .. } if *key == orchestrator),
        )
        .await;
        orchestrator
    }

    /// The fixture's project key.
    fn forge_key(ws: &Workspace) -> crate::ProjectKey {
        ws.list_projects()
            .into_iter()
            .find(|view| view.name == "forge")
            .expect("fixture project")
            .key
    }

    /// Spawn one thread over the mock and answer its spawn reply.
    async fn spawn_mock_thread(ws: &Arc<Workspace>, orchestrator: &SessionSlot, label: &str) {
        let key = forge_key(ws);
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            ws,
            key,
            ThreadSpawnArgs {
                label: label.to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            orchestrator.clone(),
            None,
            false,
            tx,
        );
        rx.await.expect("spawn replies").expect("spawn succeeds");
    }

    /// **A thread whose child closes while it is up comes back by itself**,
    /// on its own seat, with the restart note, and its project's orchestrator hears
    /// the death and the outcome. Catches a death path that records the seat
    /// dead and leaves it there.
    #[tokio::test]
    async fn a_dead_thread_comes_back_and_its_orchestrator_hears() {
        let _binary = MOCK_BINARY.lock().await;
        let (dir, _project, ws) = heal_fixture();
        // Run 1 is the orchestrator, run 2 the thread that dies, run 3 its restart.
        forge_agent::set_test_sdk_binary(Some(heal_mock(dir.path(), 2, 2)));

        let mut updates = ws.subscribe_mirror();
        let orchestrator = start_orchestrator(&ws, &mut updates).await;
        let slot = SessionSlot::thread("Default", "forge", "probe-heal");
        let mut first_connect = ws.subscribe_mirror();
        spawn_mock_thread(&ws, &orchestrator, "probe-heal").await;
        // **After the connect**: the new occupant's own event syncs the row
        // Idle, so the Working this test states must land after it - the
        // same order the work itself takes when the seat was working.
        await_update(
            &mut first_connect,
            "the thread's first connect",
            |update| matches!(update, SessionUpdate::Connected { key, .. } if *key == slot),
        )
        .await;
        // The thread is working when its child dies, which is the state
        // that earns the heal's restart note; a thread found parked comes
        // back silent. The domain's own predicate holds the state, so no
        // later event sync can park the row first.
        ws.domain_session_for(&slot).expect("domain").lock().background_work = true;
        ws.record_seat_state(&slot, crate::store::sessions::SeatState::Working);

        // The first connect, then the child dies of its own accord 0.6 s in;
        // the supervisor's 150 ms wait brings the same seat back with the
        // restart note, and the orchestrator hears the death and the outcome.
        let seen = await_updates(
            &mut updates,
            "the restart, its note and the orchestrator's notice",
            |seen| {
                connects(seen, &slot) >= 2
                    && heard(seen, &slot, "This session was restarted by forge")
                    && seen.iter().any(|update| {
                        matches!(
                            update.as_ref(),
                            SessionUpdate::PeerEnvelopeAppended { key, .. } if *key == orchestrator
                        )
                    })
            },
        )
        .await;
        assert_eq!(mock_runs(dir.path()), 3, "the orchestrator, the dead thread, and its resume");
        assert_eq!(connects(&seen, &slot), 2, "the same seat came back once");

        let told = seen
            .iter()
            .find_map(|update| match update.as_ref() {
                SessionUpdate::PeerEnvelopeAppended { key, wrapped, .. }
                    if *key == orchestrator =>
                {
                    Some(wrapped.body.clone())
                }
                _ => None,
            })
            .expect("the orchestrator's notice");
        assert!(told.contains("died at"), "the time: {told}");
        assert!(told.contains(" IST ("), "IST first, UTC after: {told}");
        assert!(told.contains("probe-heal"), "the seat the orchestrator must act on: {told}");
        assert!(told.contains("attempt 1 of 3"), "the attempt and the cap: {told}");
        assert!(told.contains("Restarted"), "the outcome, even on success: {told}");
        forge_agent::set_test_sdk_binary(None);
    }

    /// A despawn racing the spawn itself: the live entry is registered
    /// before the session task (and its teardown signal) is minted, so a
    /// despawn in that window would remove the worktree under a child that
    /// is only starting - #1767's own overlap, for that window. It refuses
    /// instead, and leaves the entry alone so the caller's retry finds a
    /// live thread.
    #[tokio::test]
    async fn a_despawn_refuses_a_thread_that_is_still_spawning() {
        let (workspace, _rx) = Workspace::testing_stub();
        let project = ProjectKey::new("forge");
        let mut entry = fake_git_thread_entry("mid-spawn", "thread-1");
        entry.status = forge_primitives::ThreadLiveness::Spawning;
        workspace.insert_live_thread(&project, entry);
        // No teardown signal registered: the spawn has not minted it yet.

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "mid-spawn", false, tx);
        let result = rx.await.expect("despawn result");

        let crate::protocol::DespawnResult::Blocked { reason } = result else {
            panic!("a mid-spawn thread must be refused, not despawned: {result:?}");
        };
        assert!(reason.contains("still spawning"), "the reason says what to wait for: {reason}");
        assert_eq!(
            workspace.list_live_threads(&project).len(),
            1,
            "the thread is left alone for the caller's retry",
        );
    }

    /// The same refusal after a re-spawn: the map still holds the previous
    /// occupant's answered entry while the new child starts, and handing
    /// that stale answer back would let the removal run over a child that
    /// is only starting.
    #[tokio::test]
    async fn a_respawns_mid_spawn_window_is_refused_despite_the_previous_answer() {
        let (workspace, _rx) = Workspace::testing_stub();
        let project = ProjectKey::new("forge");
        let mut entry = fake_git_thread_entry("mid-spawn", "thread-1");
        let slot = entry.slot.clone();
        // The previous occupant finished: its entry is still there, answered.
        let previous = workspace.mint_session_teardown(&slot).expect("a mint before shutdown");
        let _ = previous.send_replace(true);
        entry.status = forge_primitives::ThreadLiveness::Spawning;
        workspace.insert_live_thread(&project, entry);

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "mid-spawn", false, tx);
        let result = rx.await.expect("despawn result");

        let crate::protocol::DespawnResult::Blocked { reason } = result else {
            panic!("a stale answer must not wave the removal through: {result:?}");
        };
        assert!(reason.contains("still spawning"), "the reason says what to wait for: {reason}");
    }

    /// A session teardown that never answers must not wedge the despawn:
    /// after the wait expires (injected small here) the removal goes ahead
    /// and the reply lands, rather than the label staying cleanup-pending
    /// forever.
    #[tokio::test]
    async fn a_despawn_whose_teardown_never_answers_removes_anyway() {
        let (workspace, project_key, wt, _repo, _config) = git_despawn_fixture("mute");
        // A registered session whose task never drops: the test holds the
        // sender and never fires it.
        let _mute = workspace.mint_session_teardown(&SessionSlot::from_str_for_test("thread-1"));

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread_within(
            &workspace,
            &project_key,
            "mute",
            false,
            std::time::Duration::from_millis(100),
            tx,
        );
        let result = rx.await.expect("despawn result");

        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "the despawn answers once its wait expires: {result:?}",
        );
        assert!(!wt.exists(), "and the removal went ahead after the wait expired");
    }

    /// A non-git thread's despawn removes no worktree, so it waits on no
    /// teardown signal: with a signal registered that never fires and a
    /// wait budget far larger than the work, the reply must land
    /// immediately rather than sit out the wait.
    #[tokio::test]
    async fn a_non_git_thread_despawn_waits_on_no_teardown_signal() {
        let (workspace, _rx) = Workspace::testing_stub();
        let project = ProjectKey::new("forge");
        workspace.insert_live_thread(&project, fake_thread_entry("plain", "thread-1"));
        // A session that never dies: if the despawn waited for it, the
        // reply would arrive only when the budget below expired.
        let _mute = workspace.mint_session_teardown(&SessionSlot::from_str_for_test("thread-1"));

        let started = std::time::Instant::now();
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread_within(
            &workspace,
            &project,
            "plain",
            false,
            std::time::Duration::from_secs(15),
            tx,
        );
        let result = rx.await.expect("despawn result");
        let elapsed = started.elapsed();

        let despawned = matches!(result, crate::protocol::DespawnResult::Despawned { .. });
        assert!(despawned, "{result:?}");
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "a thread with no worktree has no removal to order, so its despawn must not sit on \
             the teardown wait: it took {elapsed:?} against a 15s budget",
        );
    }

    /// The boot wave carries a persisted row's tree into the spawn it
    /// dispatches, so a thread pointed at another directory comes back in
    /// it after a restart.
    #[tokio::test]
    async fn the_boot_wave_carries_the_rows_tree() {
        let dir = tempdir().expect("tempdir");
        let sibling = tempdir().expect("sibling repo");
        std::fs::create_dir_all(&sibling).expect("sibling dir");
        write_forge_toml(dir.path(), FIXTURE_PROJECT_PATH);
        let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
        ws.seed_test_ready_account("Stargate");
        let key = ws
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("fixture project")
            .key;
        let store = tempdir().expect("store dir");
        ws.install_db_for_test(
            crate::store::Db::open(&store.path().join("db.redb")).expect("open db"),
        );
        let root = std::fs::canonicalize(sibling.path()).expect("canonical sibling");
        ws.seed_test_thread_row_at(&key, "traveller", &root.to_string_lossy(), false);
        ws.enable_test_dispatch_intercept();

        ws.dispatch_thread_respawns(
            &SessionSlot::orchestrator("Default", "forge"),
            &key,
            &ws.thread_rows_for_project(&key),
            false,
        );

        let dispatched = ws.drain_test_dispatch_buffer();
        let spawn = dispatched
            .iter()
            .find_map(|cmd| match cmd {
                crate::protocol::Command::SpawnThread { cwd, .. } => Some(cwd.clone()),
                _ => None,
            })
            .expect("the wave dispatches the persisted row");
        assert_eq!(
            spawn.as_deref(),
            Some(root.to_string_lossy().as_ref()),
            "the re-spawn carries the row's tree, so the thread comes back in it",
        );
    }

    /// A fresh spawn that omits `mcp_families` states "every family", so
    /// a stale stored selection must not survive it: reply, running
    /// surface and row have to agree.
    #[tokio::test]
    async fn a_fresh_spawn_without_families_clears_a_stale_selection() {
        let (ws, key, _dir) = spawn_scaffold();
        ws.record_thread_row(
            &key,
            "tester",
            "tester-id",
            "charter",
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            Some(&["cron".to_owned()]),
            None,
        )
        .expect("seed a stale selection");

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &ws,
            key.clone(),
            ThreadSpawnArgs {
                label: "tester".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let reply = rx.await.expect("spawn replies");
        assert!(reply.is_ok(), "the fresh spawn succeeds: {reply:?}");
        assert_eq!(reply.expect("ok").mcp_families, None, "the reply says every family");

        let stored = ws
            .thread_rows_for_project(&key)
            .into_iter()
            .find(|row| row.label == "tester")
            .expect("the row the spawn wrote");
        assert_eq!(
            stored.mcp_families, None,
            "the row cannot keep a selection the running surface does not have; a restart \
             would silently narrow the thread",
        );
    }

    /// A spawn that states a tree writes it to the row AND the live
    /// entry. The row is the durable handle every read-back composes
    /// from - resume, the boot wave, the launchpad, the cron wake and
    /// the despawn - and the entry is what a seat read answers from, so
    /// a regression writing `None` (or carrying a stale tree forward,
    /// the way the row's kick and family fields deliberately do) leaves
    /// the feature half-working with the suite green.
    #[tokio::test]
    async fn a_stated_cwd_is_recorded_on_the_row_and_the_entry() {
        let (ws, key, _dir) = spawn_scaffold();
        let tree = tempdir().expect("thread tree");
        let root = std::fs::canonicalize(tree.path()).expect("canonical tree");

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &ws,
            key.clone(),
            ThreadSpawnArgs {
                label: "traveller".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: Some(root.to_string_lossy().into_owned()),
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let reply = rx.await.expect("spawn replies");
        assert!(reply.is_ok(), "the spawn succeeds: {reply:?}");

        let stored = ws
            .thread_rows_for_project(&key)
            .into_iter()
            .find(|row| row.label == "traveller")
            .expect("the row the spawn wrote");
        assert_eq!(
            stored.cwd.as_deref(),
            Some(root.to_string_lossy().as_ref()),
            "the row records the tree the spawn resolved",
        );
        let entry = ws
            .list_live_threads(&key)
            .into_iter()
            .find(|entry| entry.label == "traveller")
            .expect("the live entry the spawn inserted");
        assert_eq!(
            entry.cwd.as_deref(),
            Some(root.as_path()),
            "and the live entry carries it, which is what a seat read answers from",
        );
    }

    /// A fresh spawn that states no tree clears one an older row
    /// recorded: a fresh spawn runs in the project's own path, and the
    /// row's other re-spawn fields carry forward only where the contract
    /// says so.
    #[tokio::test]
    async fn a_fresh_spawn_without_a_cwd_clears_a_stale_tree() {
        let (ws, key, _dir) = spawn_scaffold();
        let tree = tempdir().expect("thread tree");
        let root = std::fs::canonicalize(tree.path()).expect("canonical tree");
        ws.seed_test_thread_row_at(&key, "tester", &root.to_string_lossy(), true);

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &ws,
            key.clone(),
            ThreadSpawnArgs {
                label: "tester".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let reply = rx.await.expect("spawn replies");
        assert!(reply.is_ok(), "the fresh spawn succeeds: {reply:?}");

        let stored = ws
            .thread_rows_for_project(&key)
            .into_iter()
            .find(|row| row.label == "tester")
            .expect("the row the spawn wrote");
        assert_eq!(
            stored.cwd, None,
            "a spawn that states no tree records none; carrying the old one forward would \
             run the thread somewhere the caller never asked for",
        );
    }

    /// A re-spawn that states no selection adopts the row's; one that
    /// states a selection is a revision and both the reply and the row
    /// carry it.
    #[tokio::test]
    async fn a_respawn_adopts_the_rows_selection_or_honours_a_stated_one() {
        let (ws, key, _dir) = spawn_scaffold();
        ws.record_thread_row(
            &key,
            "tester",
            "tester-id",
            "charter",
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            Some(&["cron".to_owned()]),
            None,
        )
        .expect("seed the stored selection");

        // Adopt: no argument, boot re-spawn reads the row.
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &ws,
            key.clone(),
            ThreadSpawnArgs {
                label: "tester".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            true,
            tx,
        );
        let reply = rx.await.expect("spawn replies");
        assert_eq!(
            reply.expect("ok").mcp_families,
            Some(vec!["review".to_owned(), "cron".to_owned()]),
            "a re-spawn with nothing stated adopts the row's selection, plus the always-on review",
        );

        // State one: it wins, and the row is revised. Clear the live
        // entry the first re-spawn left, or the one-live-thread guard
        // refuses this second spawn for a reason unrelated to families.
        ws.remove_latest_thread(&key, "tester");
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &ws,
            key.clone(),
            ThreadSpawnArgs {
                label: "tester".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: Some(vec!["tasks".to_owned()]),
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            true,
            tx,
        );
        let reply = rx.await.expect("spawn replies");
        assert_eq!(
            reply.expect("ok").mcp_families,
            Some(vec!["review".to_owned(), "tasks".to_owned()]),
            "a stated selection wins on a re-spawn, and the reply says review came with it",
        );
        let stored = ws
            .thread_rows_for_project(&key)
            .into_iter()
            .find(|row| row.label == "tester")
            .expect("the row");
        assert_eq!(stored.mcp_families, Some(vec!["tasks".to_owned()]), "and is written");
    }

    /// The prompt charter carries one line per withheld family; the ROW
    /// keeps the raw charter, so the lines are recomposed per spawn and
    /// can neither duplicate nor outlive a revision.
    #[tokio::test]
    async fn a_narrowed_spawn_keeps_its_rows_charter_raw() {
        let (ws, key, _dir) = spawn_scaffold();

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &ws,
            key.clone(),
            ThreadSpawnArgs {
                label: "tester".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: Some(vec!["slack".to_owned()]),
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let reply = rx.await.expect("spawn replies");
        assert!(reply.is_ok(), "the narrowed spawn succeeds: {reply:?}");

        let stored = ws
            .thread_rows_for_project(&key)
            .into_iter()
            .find(|row| row.label == "tester")
            .expect("the row the spawn wrote");
        assert_eq!(
            stored.charter.as_deref(),
            Some("charter"),
            "the row keeps the raw charter; a later revision compares against this text, \
             so composed lines here would compound on every re-spawn",
        );
        assert_eq!(stored.mcp_families, Some(vec!["slack".to_owned()]));
    }

    /// A narrowed spawn's own server build still carries the review tools.
    /// This drives the spawn path itself - the role match in
    /// `get_agent_handle_at_key` that resolves the stored selection - so a
    /// regression there fails here rather than only in the resolver's unit
    /// test.
    #[tokio::test]
    async fn a_narrowed_spawn_still_gets_the_review_tools() {
        let (ws, key, _dir) = spawn_scaffold();

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &ws,
            key,
            ThreadSpawnArgs {
                label: "narrowed".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: Some(vec!["tasks".to_owned()]),
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let reply = rx.await.expect("spawn replies");
        assert!(reply.is_ok(), "the narrowed spawn succeeds: {reply:?}");

        let server = ws.test_spawn_server().expect("the spawn composed its forge server");
        let names = server.tool_names();
        assert!(
            names.iter().any(|name| name.starts_with("review__")),
            "a narrowed spawn still carries the review family: {names:?}",
        );
        assert!(
            names.iter().any(|name| name.starts_with("tasks__")),
            "and the family its row did name: {names:?}",
        );
        assert!(
            !names.iter().any(|name| name.starts_with("cron__")),
            "while a family the row did not name stays withheld: {names:?}",
        );
    }

    /// The reply echoes what the thread got, not the row: a narrowed
    /// selection answers with review beside its own families, and a
    /// selection that means every family answers `None`.
    #[test]
    fn the_reply_names_review_beside_a_narrowed_selection() {
        assert_eq!(
            granted_families(Some(&["tasks".to_owned()])),
            Some(vec!["review".to_owned(), "tasks".to_owned()]),
            "the reply carries the always-on review beside the listed family",
        );
        assert_eq!(granted_families(None), None, "no selection means every family");
        let every: Vec<String> =
            crate::mcp::McpFamily::ALL.iter().map(|family| family.as_str().to_owned()).collect();
        assert_eq!(
            granted_families(Some(&every)),
            None,
            "listing every family reads as every family, not as a list",
        );
    }

    /// The prompt composer half of the rule: a thread narrowed to `tasks`
    /// is never told it lacks the review family, because it never does.
    #[test]
    fn a_narrowed_charter_never_withholds_review() {
        let text = spawn_prompt_charter("charter", Some(&["tasks".to_owned()]), true, true, true);
        assert!(
            !text.contains("This session has no `review__*` tools"),
            "a narrowed thread is never told review is absent: {text}",
        );
        assert!(
            text.contains("This session has no `cron__*` tools"),
            "while a family it really lacks is still named: {text}",
        );
    }

    /// The wiring the round-2 axis probed: an argument-less spawn on a
    /// systemone-less workspace composes the systemone withheld line,
    /// and the same spawn with the section on does not.
    #[test]
    fn the_spawn_prompt_charter_follows_the_config_gate() {
        let line = "This session has no `systemone__*` decision tools. When a decision is material and not obvious, route it to your orchestrator instead of guessing.";
        let without = spawn_prompt_charter("charter", None, false, true, true);
        assert!(without.contains(line), "[systemone] off composes the line: {without}");
        let with = spawn_prompt_charter("charter", None, true, true, true);
        assert!(!with.contains(line), "the section on composes none: {with}");
    }

    /// The composer's contract: nothing withheld means the charter is
    /// untouched; a withheld family appends its line exactly once; the
    /// present family appends nothing.
    #[test]
    fn the_prompt_charter_carries_only_the_withheld_lines() {
        let all = crate::mcp::McpFamily::all();
        assert_eq!(charter_with_withheld_families("charter", &all), "charter");

        let slack_only: std::collections::BTreeSet<crate::mcp::McpFamily> =
            [crate::mcp::McpFamily::Slack].into_iter().collect();
        let text = charter_with_withheld_families("charter", &slack_only);
        assert!(text.starts_with("charter\n"), "{text}");
        assert!(text.contains("no `systemone__*` decision tools"), "{text}");
        assert!(!text.contains("no `slack__*` tools"), "the present family gets no line: {text}");
    }

    /// A first spawn writes the kick it opened the thread with: the row's
    /// `kick` is the thread's first turn, and a later `--new` re-spawn
    /// delivers it. A row that never got it opens the thread with nothing.
    #[tokio::test]
    async fn a_first_spawn_writes_the_kick_it_was_given() {
        let (ws, key, _dir) = spawn_scaffold();

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &ws,
            key.clone(),
            ThreadSpawnArgs {
                label: "tester".to_owned(),
                charter: "charter".to_owned(),
                kick: Some("opening turn".to_owned()),
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let reply = rx.await.expect("spawn replies");
        assert!(reply.is_ok(), "the first spawn succeeds: {reply:?}");

        let stored = ws
            .thread_rows_for_project(&key)
            .into_iter()
            .find(|row| row.label == "tester")
            .expect("the row the spawn wrote");
        assert_eq!(
            stored.kick.as_deref(),
            Some("opening turn"),
            "the row keeps the kick the spawn opened the thread with; dropped, a later --new \
             re-spawn opens the thread with no first turn at all",
        );
    }

    /// The spawn composes the working directory from the gitness the ROW
    /// records, in preference to probing the project - that is what keeps
    /// it on the directory the launchpad already cleared. A fixture whose
    /// row agrees with the disk cannot tell the two apart, so this one
    /// disagrees: the row says worktree, the project path is not a repo.
    #[tokio::test]
    async fn a_spawn_keeps_the_rows_recorded_gitness_over_a_probe() {
        let row = failed_spawn_leftover_row(Some("tester-id"), false, Some(true)).await;
        assert_eq!(
            row.and_then(|row| row.is_git_repo),
            Some(true),
            "the spawn writes back the gitness the row recorded, not what a probe of the \
             project path would answer",
        );
    }

    /// The other direction of the row-over-probe preference: with no row to
    /// read, the probe is still the answer. A first spawn into a git
    /// project that recorded `false` here would pass no `--worktree`, and
    /// every later resume, the launchpad and the cron router would read
    /// that false record as the directory the thread runs in.
    ///
    /// The spawn has to succeed for the row to survive: a refused fresh
    /// spawn rolls its row back, so there would be nothing left to read.
    #[tokio::test]
    async fn a_first_spawn_probes_for_gitness_when_there_is_no_row() {
        let dir = tempdir().expect("tempdir");
        let repo = tempdir().expect("git project dir");
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo.path())
            .status()
            .expect("spawn git");
        assert!(status.success(), "fixture precondition: git init");
        write_forge_toml(dir.path(), &repo.path().to_string_lossy());
        let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
        ws.seed_test_ready_account("Stargate");
        ws.seed_test_gateway_ready(true);
        let key = ws
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("fixture project")
            .key;
        // Deliberately no row: this is the label's first spawn.

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &ws,
            key,
            ThreadSpawnArgs {
                label: "tester".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let admitted = rx.await.expect("reply").is_ok();
        assert!(admitted, "fixture precondition: the spawn is admitted, so its row survives");

        let db = ws.db.lock();
        let row =
            crate::store::sessions::get(db.as_ref().expect("db"), "Default", "forge", "tester")
                .expect("read")
                .expect("the spawn recorded its row");
        drop(db);
        assert_eq!(
            row.is_git_repo,
            Some(true),
            "with no row to read the probe is the answer; recording false here would send \
             every later resume, the launchpad and the cron router to the project root",
        );
    }

    /// A spawn refused before it reaches the project leaves the caller's
    /// parked payload where it is, so the caller's own expiry still reaches
    /// it rather than the workspace having consumed it on the way past.
    #[tokio::test]
    async fn a_refused_spawn_leaves_the_parked_payload_to_the_caller() {
        let dir = tempdir().expect("tempdir");
        write_forge_toml(dir.path(), FIXTURE_PROJECT_PATH);
        let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
        ws.seed_test_ready_account("Stargate");
        ws.park_slack_for_test(
            &crate::SessionSlot::orchestrator("Default", "missing"),
            vec![slack_msg("parked while asleep")],
        );

        let result = ws.get_agent_handle_at_key(
            crate::target::SessionTarget::FreshInProject {
                slot: SessionSlot::thread("TestOrg", "not-in-config", "minted-thread-id"),
                cwd: None,
            },
            forge_agent::client::SessionLaunchSettings::default(),
            None,
            &crate::protocol::SpawnRole::Thread {
                label: "reviewer".to_owned(),
                wrote_row: false,
                mcp_families: None,
                engine: None,
            },
            true,
            crate::workspace::SpawnFreshness::Inferred,
        );

        assert!(result.is_err(), "a target mapping to no project is refused");
        let owner = crate::SessionSlot::orchestrator("Default", "missing");
        assert_eq!(
            ws.parked_by_slot.lock().get(&owner).map_or(0, |parked| parked.slack.len()),
            1,
            "the refusal left the bucket alone, so the caller's expiry can still reach it",
        );

        ws.expire_parked_for_slot(&owner, crate::peers::PeerFailureReason::TargetConnectionFailed);
        assert_eq!(
            ws.parked_by_slot.lock().get(&owner).map_or(0, |parked| parked.slack.len()),
            0,
            "and the caller's expiry is what records the loss",
        );
    }

    /// The synchronous spawn-failure arm is reachable: a project present only
    /// in the test overlay resolves by name but not by target, so the spawn
    /// fails before any `SessionTask` exists. Everything a delivery parked for
    /// that project's orchestrator has to be recorded there, because nothing else will
    /// drain a bucket the session never reached.
    #[test]
    fn a_failed_project_spawn_expires_the_parked_payloads() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("overlayonly", "/tmp/slack-overlay-only");
        ws.park_slack_for_test(
            &crate::SessionSlot::orchestrator("TestOrg", "overlayonly"),
            vec![slack_msg("parked while asleep")],
        );

        let _ = crate::spawn::handle_spawn_project(
            &ws,
            "overlayonly",
            forge_agent::client::SessionLaunchSettings::default(),
        );

        assert_eq!(
            ws.parked_by_slot
                .lock()
                .get(&crate::SessionSlot::orchestrator("TestOrg", "overlayonly"))
                .map_or(0, |parked| parked.slack.len()),
            0,
            "the failed spawn records the messages parked for that project's orchestrator",
        );
    }

    /// **A fall-through park stores the subscription's team role through the
    /// production hand-off.** A team-role delivery whose worker is gone is
    /// parked on the project's lead slot by `deliver_slack_block`; a failed
    /// lead spawn releases it under the stored role, so the next sweep
    /// re-offers the message. A park that stored the parking slot's role
    /// (`None` for the lead) would leave the mark delivered and the message
    /// lost (#3225, F1).
    #[test]
    fn a_fall_through_delivery_park_releases_under_its_subscriptions_role() {
        let (ws, _rx) = Workspace::testing_stub();
        // A project the overlay knows by name but whose spawn fails, the same
        // shape as a lead whose tree or account is gone.
        ws.seed_test_project("overlayonly", "/tmp/slack-overlay-role");
        let message = slack_msg("parked for a gone worker");
        assert!(
            deliver_slack_message(&ws, "overlayonly", Some("reviewer"), vec![message.clone()]),
            "the batch is parked for the project's lead, not failed",
        );

        // The lead's spawn fails.
        let _ = crate::spawn::handle_spawn_project(
            &ws,
            "overlayonly",
            forge_agent::client::SessionLaunchSettings::default(),
        );

        let (pending, held) =
            ws.slack.slack_delivery_claim("overlayonly", Some("reviewer"), vec![message]);
        assert_eq!(
            pending.len(),
            1,
            "the park stored the subscription's role, so the expiry released its mark",
        );
        assert!(held.is_empty(), "and it is not left in flight");
    }

    /// **An asleep project's park answers Held, and its expiry re-offers.**
    /// The orchestrator arm parks through the same claim model as a spawning
    /// thread: the sweep's cursor waits over the messages and the failed
    /// spawn's expiry gives the mark back (#3284, judge L7 test 1).
    #[test]
    fn an_asleep_orchestrator_park_answers_held_and_its_expiry_reoffers() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("overlayonly", "/tmp/slack-asleep-park");
        // **The spawn the park fires is captured, not run.** Run inline, the
        // failed spawn would expire the bucket before the test can see the
        // mark in flight; the test drives the expiry itself below.
        ws.enable_test_dispatch_intercept();

        match deliver_slack_block(
            &ws,
            "overlayonly",
            Some("reviewer"),
            vec![slack_msg("hello")],
            forge_tools::slack::DeliveryClass::EveryReply,
        ) {
            SlackDelivery::Held { dispatched, held } => {
                assert!(dispatched.is_empty(), "the park dispatched nothing yet");
                assert_eq!(
                    held,
                    vec!["100.000001".to_owned()],
                    "the cursor holds over the parked message",
                );
            }
            _ => panic!("an asleep project's park answers Held"),
        }
        // **The mark is in flight, not committed.** A re-sweep is told to
        // wait on it, which is what lets the expiry's release re-offer the
        // message.
        let (pending, held) = ws.slack.slack_delivery_claim(
            "overlayonly",
            Some("reviewer"),
            vec![slack_msg("hello")],
        );
        assert!(pending.is_empty(), "the park holds the mark");
        assert_eq!(held, vec!["100.000001".to_owned()], "and the sweep waits on it");

        // No session is coming: the failed spawn's expiry gives the claim
        // back.
        let _ = crate::spawn::handle_spawn_project(
            &ws,
            "overlayonly",
            SessionLaunchSettings::default(),
        );
        let (pending, held) = ws.slack.slack_delivery_claim(
            "overlayonly",
            Some("reviewer"),
            vec![slack_msg("hello")],
        );
        assert_eq!(pending.len(), 1, "the expired park re-offers the message to the sweep");
        assert!(held.is_empty(), "and leaves nothing in flight");
    }

    /// **A spawn dispatch that never reaches the dispatcher releases its
    /// park.** The arm is defensive (the command bus accepts every
    /// `SpawnProject` today), so the release is driven directly here: no
    /// session is coming to drain the bucket (#3284).
    #[test]
    fn an_unsent_spawn_dispatch_releases_the_asleep_park() {
        let (ws, _rx) = Workspace::testing_stub();
        ws.seed_test_project("overlayonly", "/tmp/slack-unsent-spawn");
        let slot = crate::SessionSlot::orchestrator("TestOrg", "overlayonly");
        ws.park_slack_for_test(&slot, vec![slack_msg("hello")]);
        let (pending, held) =
            ws.slack.slack_delivery_claim("overlayonly", None, vec![slack_msg("hello")]);
        assert!(pending.is_empty(), "premise: the park holds the mark");
        assert_eq!(held, vec!["100.000001".to_owned()], "premise: the sweep waits on it");

        release_unspawned_park(&ws, "TestOrg", "overlayonly");

        let (pending, held) =
            ws.slack.slack_delivery_claim("overlayonly", None, vec![slack_msg("hello")]);
        assert_eq!(pending.len(), 1, "the unsent dispatch releases the park for re-offer");
        assert!(held.is_empty(), "and leaves nothing in flight");
    }

    /// **A park and a despawn cannot cross.** A close's teardown removes the
    /// live entry and expires the slot's bucket; a delivery that looked the
    /// thread up before the close but parked after it would leave a bucket
    /// nothing drains, its marks in flight and the sweep's cursor pinned.
    /// The park is conditional on the entry still standing under the
    /// registry's lock: refused, the claim goes back to the sweep
    /// (#3284, judge L3).
    #[test]
    fn a_park_refused_by_a_racing_close_goes_back_to_the_sweep() {
        let dir = tempdir().expect("tempdir");
        let (ws, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        ws.seed_test_project("forge", "/tmp/slack-park-close");
        let project_key = ws
            .list_projects()
            .into_iter()
            .find(|view| view.name == "forge")
            .expect("seeded project")
            .key;
        let thread_key = crate::SessionSlot::thread("TestOrg", "forge", "tester");
        let mut entry = fake_thread_entry("tester", "thread-uuid");
        entry.slot = thread_key.clone();
        ws.insert_live_thread(&project_key, entry);
        ws.register_domain_session(thread_key.clone(), None);
        // The close lands between the delivery's lookup and its park.
        let gate_ws = Arc::clone(&ws);
        let gate_project = project_key.clone();
        ws.set_slack_park_gate(Box::new(move || {
            handle_close_thread(&gate_ws, &gate_project, "tester");
        }));

        match deliver_slack_block(
            &ws,
            "forge",
            Some("tester"),
            vec![slack_msg("hello")],
            forge_tools::slack::DeliveryClass::EveryReply,
        ) {
            SlackDelivery::Failed => {}
            _ => panic!("a park refused by the close answers Failed so the sweep re-runs it"),
        }
        assert_eq!(
            ws.parked_by_slot.lock().get(&thread_key).map_or(0, |parked| parked.slack.len()),
            0,
            "no bucket stands with no drainer behind it",
        );
        let (pending, held) =
            ws.slack.slack_delivery_claim("forge", Some("tester"), vec![slack_msg("hello")]);
        assert_eq!(pending.len(), 1, "the refused park gives the claim back to the sweep");
        assert!(held.is_empty(), "and leaves nothing in flight");
    }

    /// A delivery whose dispatch fails must not echo: `false` tells the sweep
    /// to re-run the message, and an echo pushed first would paint the block a
    /// second time on that re-run, for a turn the LLM never received.
    #[test]
    fn a_failed_thread_dispatch_leaves_no_echo_for_the_sweep_to_duplicate() {
        let (ws, mut update_rx) = Workspace::testing_stub();
        ws.seed_test_project("forge", "/tmp/slack-thread-doomed");
        let key = ws.list_projects().into_iter().find(|v| v.name == "forge").expect("seeded").key;
        ws.insert_live_thread(&key, fake_thread_entry("tester", "thread-uuid"));
        let thread_key = SessionSlot::from_str_for_test("thread-uuid");
        // Connected, but with no pooled handle and no conn: the dispatch fails.
        ws.mark_session_connected_for_test(&thread_key, "thread-uuid");

        let delivered =
            deliver_slack_message(&ws, "forge", Some("tester"), vec![slack_msg("hello")]);

        assert!(!delivered, "a failed dispatch tells the sweep to re-run the message");
        let echoed = std::iter::from_fn(|| update_rx.try_recv().ok()).any(|frame| {
            matches!(&*frame.update, crate::protocol::SessionUpdate::SlackMessageAppended { .. })
        });
        assert!(!echoed, "a failed thread dispatch must not echo a SlackMessageAppended");
    }

    /// #1: the at-most-one-live-per-label guard lives in the shared
    /// `handle_spawn_thread` core, so a second dispatch for an
    /// already-live label - a boot re-spawn racing an MCP spawn for the
    /// same label - inserts no duplicate entry and never reaches the
    /// subprocess spawn.
    #[tokio::test]
    async fn handle_spawn_thread_dedups_already_live_label() {
        let (workspace, _rx) = Workspace::testing_stub();
        workspace.seed_test_project("forge", "/tmp/forge");
        let project = workspace
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("seeded project present")
            .key;
        // Simulate the first (e.g. static) reviewer already live.
        workspace.insert_live_thread(&project, fake_thread_entry("reviewer", "reviewer-1"));

        // A second dispatch for the same label (e.g. the dynamic reviewer)
        // hits the guard before any insert or spawn.
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            project.clone(),
            ThreadSpawnArgs {
                label: "reviewer".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );

        assert_eq!(
            workspace.list_live_threads(&project).len(),
            1,
            "the duplicate spawn must not add a second live thread",
        );
        let reply = rx.await.expect("reply channel");
        let err = reply.expect_err("a duplicate spawn replies an error");
        assert!(err.contains("already live"), "error names the collision: {err}");
    }

    /// A refused duplicate must leave the RUNNING thread's row exactly as
    /// it was. The row is written after the guard for this reason: written
    /// first, the refusal would have overwritten the live thread's id,
    /// charter and kick with the refused attempt's, and the next boot
    /// would resume an id no session ever ran under, orphaning the
    /// transcript it belongs to.
    ///
    /// The sibling test above cannot see this: it runs on a `testing_stub`
    /// with no DB, so the row write fails there and the ordering does not
    /// matter.
    #[tokio::test]
    async fn a_refused_duplicate_leaves_the_running_threads_row_alone() {
        let (ws, key, _dir) = spawn_scaffold();
        let spawn = |charter: &str| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            handle_spawn_thread(
                &ws,
                key.clone(),
                ThreadSpawnArgs {
                    label: "steward".to_owned(),
                    charter: charter.to_owned(),
                    kick: None,
                    resume_kick: None,
                    interactive: false,
                    mcp_families: None,
                    cwd: None,
                    engine: None,
                },
                SessionSlot::from_str_for_test("orchestrator"),
                None,
                false,
                tx,
            );
            rx
        };

        let first = spawn("mind the queues")
            .await
            .expect("reply channel")
            .expect("the first spawn is admitted")
            .session_id;

        let refused = spawn("a second, refused charter").await.expect("reply channel");
        let refusal = refused.expect_err("the second spawn for a live label is refused");
        assert!(
            refusal.contains("already live"),
            "and it is the duplicate arm that refused, not some other failure: {refusal}",
        );

        let rows = ws.thread_rows_for_project(&key);
        let row = rows.iter().find(|r| r.label == "steward").expect("the running thread's row");
        assert_eq!(
            row.session_id.as_deref(),
            Some(first.as_str()),
            "the row still names the id the running thread was admitted under",
        );
        assert_eq!(
            row.charter.as_deref(),
            Some("mind the queues"),
            "and keeps the args it was admitted with, not the refused attempt's",
        );
    }

    /// A one-commit git repo as the project, the workspace over it, and
    /// the label's derived worktree path. The project declares no model,
    /// so a spawn that gets past the worktree step dies at the account
    /// walk with no subprocess behind it - which is what makes the real
    /// spawn path callable from a test at all.
    fn git_spawn_fixture(
        label: &str,
    ) -> (Arc<Workspace>, ProjectKey, std::path::PathBuf, tempfile::TempDir, tempfile::TempDir)
    {
        let repo = tempdir().expect("repo tempdir");
        run_git(repo.path(), &["init", "-q"]);
        run_git(repo.path(), &["config", "user.email", "t@example.com"]);
        run_git(repo.path(), &["config", "user.name", "Test"]);
        run_git(repo.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.path().join("README.md"), "seed").expect("write seed");
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "-q", "-m", "init"]);

        let config = tempdir().expect("config tempdir");
        let repo_path_str = repo.path().to_string_lossy().replace('\\', "/");
        std::fs::write(
            forge_toml_path(config.path()),
            format!(
                "[[orgs]]\nname = \"Default\"\naccounts = [\"Stargate\"]\n\n[[orgs.projects]]\nname = \"forge\"\npath = \"{repo_path_str}\"\n\n[[accounts]]\ndisplay_name = \"Stargate\"\ntoken = \"t\"\nmodels = [\"claude-sonnet-5\"]\nprovider = \"anthropic\"\n"
            ),
        )
        .expect("write forge.toml");

        let workspace =
            Arc::new(Workspace::new_for_test(config.path().to_owned()).expect("workspace new"));
        let view = workspace.list_projects().into_iter().next().expect("one project");
        let project_key = view.key.clone();
        let derived = view.path.join(".claude").join("worktrees").join(label);
        (workspace, project_key, derived, repo, config)
    }

    /// Spawn `label` in the fixture workspace and hand back the reply.
    fn spawn_reply(
        workspace: &Arc<Workspace>,
        key: &ProjectKey,
        label: &str,
        from_boot_respawn: bool,
    ) -> tokio::sync::oneshot::Receiver<Result<ThreadSpawnReply, String>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            workspace,
            key.clone(),
            ThreadSpawnArgs {
                label: label.to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            from_boot_respawn,
            tx,
        );
        rx
    }

    /// A fresh spawn that cannot get its worktree must be refused rather
    /// than started. The measured case: the derived branch
    /// `worktree-<label>` is already checked out in another worktree, so
    /// nothing can be created at the path the thread is to run in - and
    /// unchecked, the session starts anyway and the thread reads live while
    /// having nowhere to work.
    #[tokio::test]
    async fn a_fresh_spawn_whose_branch_is_held_elsewhere_is_refused() {
        let (workspace, key, _derived, repo, _config) = git_spawn_fixture("reviewer");
        let elsewhere = tempdir().expect("elsewhere tempdir");
        run_git(
            repo.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "worktree-reviewer",
                elsewhere.path().to_str().expect("utf8 path"),
            ],
        );

        // A block parked while the thread was spawning has no drainer once
        // the spawn is refused: the refusal's expiry must release its claim
        // for the sweep to re-offer (#3284).
        let slot = crate::SessionSlot::thread("Default", "forge", "reviewer");
        workspace.park_slack_for_test(&slot, vec![slack_msg("parked while spawning")]);
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let other = crate::SessionSlot::orchestrator("Default", "forge");
        session.test_seed_item_approval(&slot, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        assert!(session.test_has_seat_approvals(&slot), "precondition: the seat is cached");

        let err = spawn_reply(&workspace, &key, "reviewer", false)
            .await
            .expect("reply channel")
            .expect_err("a spawn whose worktree cannot be created is refused");

        assert!(err.contains("already checked out"), "the refusal names the obstacle: {err}");
        assert!(err.contains("worktree-reviewer"), "and the branch it is about: {err}");
        assert!(
            workspace.list_live_threads(&key).is_empty(),
            "and no thread reads live off the refused spawn"
        );
        assert!(
            workspace.thread_rows_for_project(&key).is_empty(),
            "and nothing durable survives to re-spawn it on the next boot"
        );
        assert!(
            !session.test_has_seat_approvals(&slot),
            "the refused spawn clears the seat's cached vault approvals",
        );
        assert!(
            !session.test_has_item_approval(&slot, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its cached approvals");
        let (pending, held) = workspace.slack.slack_delivery_claim(
            "forge",
            Some("reviewer"),
            vec![slack_msg("parked while spawning")],
        );
        assert_eq!(pending.len(), 1, "the refused spawn's park is released for re-offer");
        assert!(held.is_empty(), "and is not left in flight");
    }

    /// A spawn refused after admission (worktree obstacle) restores the
    /// Failed tombstone D3 superseded, so the registry is unchanged.
    #[tokio::test]
    async fn a_refused_spawn_over_a_failed_tombstone_keeps_the_tombstone() {
        let (workspace, key, _derived, repo, _config) = git_spawn_fixture("reviewer");
        let elsewhere = tempdir().expect("elsewhere tempdir");
        run_git(
            repo.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "worktree-reviewer",
                elsewhere.path().to_str().expect("utf8 path"),
            ],
        );
        let mut failed = fake_thread_entry("reviewer", "reviewer-uuid");
        failed.slot = SessionSlot::thread("Default", "forge", "reviewer");
        failed.status = forge_primitives::ThreadLiveness::Failed;
        failed.diagnostic = Some("earlier spawn failed".to_owned());
        workspace.insert_live_thread(&key, failed);

        let err = spawn_reply(&workspace, &key, "reviewer", false)
            .await
            .expect("reply channel")
            .expect_err("the branch is held elsewhere, so the spawn is refused");
        assert!(err.contains("already checked out"), "the obstacle refusal: {err}");
        let entries = workspace.list_live_threads(&key);
        assert_eq!(entries.len(), 1, "the superseded tombstone is restored");
        assert_eq!(entries[0].status, forge_primitives::ThreadLiveness::Failed);
        assert_eq!(entries[0].diagnostic.as_deref(), Some("earlier spawn failed"));
    }

    /// D3: a synchronous spawn refusal - the account walk failing before any
    /// session task exists - restores the Failed tombstone it superseded, so
    /// the label keeps the failure a boot or `agents__list` reads.
    #[tokio::test]
    async fn a_sync_spawn_failure_over_a_failed_tombstone_keeps_the_tombstone() {
        let (workspace, key, _derived, _repo, _config) = git_spawn_fixture("reviewer");
        let mut failed = fake_thread_entry("reviewer", "reviewer-uuid");
        failed.slot = SessionSlot::thread("Default", "forge", "reviewer");
        failed.status = forge_primitives::ThreadLiveness::Failed;
        failed.diagnostic = Some("earlier spawn failed".to_owned());
        workspace.insert_live_thread(&key, failed);

        let err = spawn_reply(&workspace, &key, "reviewer", false)
            .await
            .expect("reply channel")
            .expect_err("the project declares no model, so the spawn fails synchronously");
        assert!(err.contains("declares no model"), "the synchronous refusal: {err}");
        assert!(
            err.contains("agent spawn failed"),
            "the refusal carries the spawn handler's own message: {err}",
        );
        let entries = workspace.list_live_threads(&key);
        assert_eq!(entries.len(), 1, "the superseded tombstone is restored");
        assert_eq!(entries[0].status, forge_primitives::ThreadLiveness::Failed);
        assert_eq!(entries[0].diagnostic.as_deref(), Some("earlier spawn failed"));
    }

    /// A Restarting tombstone superseded by an admitted spawn stays dropped
    /// when the spawn is refused: restoring it could outlive its heal timer
    /// and hold a cap slot with nothing bringing the seat back.
    #[tokio::test]
    async fn a_refused_spawn_over_a_restarting_tombstone_leaves_no_entry() {
        let (workspace, key, _derived, repo, _config) = git_spawn_fixture("reviewer");
        let elsewhere = tempdir().expect("elsewhere tempdir");
        run_git(
            repo.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "worktree-reviewer",
                elsewhere.path().to_str().expect("utf8 path"),
            ],
        );
        let mut tombstone = fake_thread_entry("reviewer", "reviewer-uuid");
        tombstone.slot = SessionSlot::thread("Default", "forge", "reviewer");
        tombstone.status = forge_primitives::ThreadLiveness::Restarting;
        workspace.insert_live_thread(&key, tombstone);

        let err = spawn_reply(&workspace, &key, "reviewer", false)
            .await
            .expect("reply channel")
            .expect_err("the branch is held elsewhere, so the spawn is refused");
        assert!(err.contains("already checked out"), "the obstacle refusal: {err}");
        assert!(
            workspace.list_live_threads(&key).is_empty(),
            "a Restarting tombstone is dropped at admission and not restored on refusal",
        );
    }

    /// Clear the process-wide mock SDK binary when the test leaves, however
    /// it leaves: a failing assertion must not leave the override set for
    /// the next test.
    struct ResetTestSdkBinary;

    impl Drop for ResetTestSdkBinary {
        fn drop(&mut self) {
            forge_agent::set_test_sdk_binary(None);
        }
    }

    /// A mock child that exits before the initialize handshake: the engine
    /// died before connecting, as the 27 Dec spawn failure did. The bridge
    /// error for that is "transport closed stdout before initialize
    /// control_response", which carries no "worktree" term, so the failure
    /// classifies DispatchFailed (the Failed-tombstone shape) regardless of
    /// what the mock writes to stderr.
    fn exits_before_init_mock(dir: &std::path::Path) -> String {
        use std::os::unix::fs::PermissionsExt as _;
        let script = dir.join("exits-before-init-mock");
        fs::write(
            &script,
            "#!/bin/sh\nprintf 'fatal: Unable to create index.lock: File exists\\n' >&2\nexit 1\n",
        )
        .expect("write the failing mock");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("+x");
        script.to_string_lossy().into_owned()
    }

    /// Row 36551242: a fresh spawn that dies before initialize leaves a
    /// Failed row; a resume on the same label with no transcript returns a
    /// clear error and leaves no Spawning entry; the Failed label takes a
    /// fresh spawn again and, with a transcript, a resume; agents__despawn
    /// succeeds without a restart.
    #[tokio::test]
    async fn failed_spawn_resume_on_the_same_label_leaves_no_spawning_row() {
        let _binary = MOCK_BINARY.lock().await;
        let repo = tempdir().expect("repo tempdir");
        run_git(repo.path(), &["init", "-q"]);
        run_git(repo.path(), &["config", "user.email", "t@example.com"]);
        run_git(repo.path(), &["config", "user.name", "Test"]);
        run_git(repo.path(), &["config", "commit.gpgsign", "false"]);
        fs::write(repo.path().join("README.md"), "seed").expect("write seed");
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "-q", "-m", "init"]);
        let repo_root = std::fs::canonicalize(repo.path()).expect("canonical repo");
        let dir = tempdir().expect("config tempdir");
        write_forge_toml(dir.path(), &repo_root.to_string_lossy());
        let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
        let store = tempdir().expect("store tempdir");
        ws.install_db_for_test(
            crate::store::Db::open(&store.path().join("db.redb")).expect("open db"),
        );
        ws.seed_test_ready_account("Stargate");
        ws.seed_test_gateway_ready(true);
        let key = ws.list_projects().into_iter().next().expect("one project").key;
        forge_agent::set_test_sdk_binary(Some(exits_before_init_mock(dir.path())));
        let _reset = ResetTestSdkBinary;
        let caller = SessionSlot::orchestrator("Default", "forge");
        let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&ws);

        // 1. A fresh spawn dies before initialize -> one Failed row, row keeps the id.
        let first = facade
            .spawn_thread(
                &caller,
                "repro".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                false,
                None,
                None,
                None,
            )
            .await
            .expect("the fresh spawn is admitted");
        let deadline = tokio::time::Instant::now() + spawn_wait();
        loop {
            if ws.list_live_threads(&key).iter().any(|entry| {
                entry.label == "repro" && entry.status == forge_primitives::ThreadLiveness::Failed
            }) {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "the failed spawn reaches Failed");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(ws.list_live_threads(&key).len(), 1, "one entry for the label");
        let row = ws.stored_thread_row(&key, "repro").expect("read").expect("durable row");
        assert_eq!(row.session_id.as_deref(), Some(first.session_id.as_str()));

        // 2. Resume with no transcript fails clearly; no dispatch, no Spawning row, no worktree.
        ws.enable_test_dispatch_intercept();
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            facade.spawn_thread(
                &caller,
                "repro".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            ),
        )
        .await
        .expect("a refusal returns instead of dispatching and waiting for a reply")
        .expect_err("a resume whose recorded session has no transcript is refused");
        assert!(
            ws.drain_test_dispatch_buffer().is_empty(),
            "the refused resume dispatched nothing"
        );
        ws.disable_test_dispatch_intercept();
        assert!(
            err.message().contains("no transcript"),
            "the error names the missing transcript: {}",
            err.message()
        );
        assert!(
            err.message().contains("spawn without resume_session"),
            "the error names the fresh-spawn route: {}",
            err.message()
        );
        let rows: Vec<_> =
            facade.list_threads(&caller).into_iter().filter(|r| r.label == "repro").collect();
        assert_eq!(rows.len(), 1, "no second row for the label");
        assert!(
            rows.iter().all(|r| !matches!(r.status, forge_primitives::ThreadLiveness::Spawning)),
            "no row stuck in Spawning: {:?}",
            rows.iter().map(|r| r.status).collect::<Vec<_>>()
        );
        assert!(
            !repo_root.join(".claude").join("worktrees").join("repro").exists(),
            "no worktree left"
        );

        // 3. A Failed label takes a fresh spawn again; its entry owns the next failure.
        let second = facade
            .spawn_thread(
                &caller,
                "repro".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                false,
                None,
                None,
                None,
            )
            .await
            .expect("a Failed label accepts a fresh spawn");
        let deadline = tokio::time::Instant::now() + spawn_wait();
        loop {
            let entries = ws.list_live_threads(&key);
            if entries.len() == 1
                && entries[0].status == forge_primitives::ThreadLiveness::Failed
                && entries[0].session_id.as_ref().is_some_and(|id| id.as_str() == second.session_id)
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the re-spawn fails into the single entry"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        // 3b. With a transcript for that session, a resume over the Failed
        // label is admitted and its own entry owns the failure.
        let run_dir = repo_root.join(".claude").join("worktrees").join("repro");
        let storage_key = forge_userdata::catalog::scan::project_key_for_directory(Some(
            &run_dir.to_string_lossy(),
        ));
        let transcripts = forge_sdk::projects_dir_for(dir.path()).join(storage_key);
        std::fs::create_dir_all(&transcripts).expect("transcript dir");
        std::fs::write(transcripts.join(format!("{}.jsonl", second.session_id)), "{}\n")
            .expect("write the session transcript");
        let resumed = facade
            .spawn_thread(
                &caller,
                "repro".to_owned(),
                "charter".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
            .expect("a Failed label with a transcript accepts a resume");
        assert_eq!(resumed.session_choice, crate::protocol::SessionChoice::Resumed);
        let deadline = tokio::time::Instant::now() + spawn_wait();
        loop {
            let entries = ws.list_live_threads(&key);
            if entries.len() == 1
                && entries[0].status == forge_primitives::ThreadLiveness::Failed
                && entries[0].session_id.as_ref().is_some_and(|id| id.as_str() == second.session_id)
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the resume fails into the single entry"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        // 4. Despawn succeeds without force; nothing for the label remains.
        let outcome = facade.despawn_thread(&caller, "repro", false).await.expect("despawn runs");
        assert!(
            matches!(outcome, crate::mcp::threads::facade::DespawnOutcome::Despawned { .. }),
            "the failed label despawns: {outcome:?}"
        );
        assert!(ws.list_live_threads(&key).is_empty(), "no live entry for the label");
        assert!(ws.thread_rows_for_project(&key).is_empty(), "the durable row is gone");
        assert!(facade.list_threads(&caller).iter().all(|r| r.label != "repro"));
    }

    /// A boot re-spawn's reply is dropped, so rolling the entry back would
    /// leave the row listed, nothing running, and the reason only in the
    /// log. The entry stays as the visible failure the async spawn
    /// failures already leave, carrying the reason.
    #[tokio::test]
    async fn a_refused_boot_respawn_leaves_a_failed_row_carrying_the_reason() {
        let (workspace, key, _derived, repo, _config) = git_spawn_fixture("reviewer");
        let elsewhere = tempdir().expect("elsewhere tempdir");
        run_git(
            repo.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "worktree-reviewer",
                elsewhere.path().to_str().expect("utf8 path"),
            ],
        );

        let err = spawn_reply(&workspace, &key, "reviewer", true)
            .await
            .expect("reply channel")
            .expect_err("the boot re-spawn is refused");

        let entry = workspace
            .list_live_threads(&key)
            .into_iter()
            .next()
            .expect("the entry stays, so the row reads as failed rather than vanishing");
        assert_eq!(
            entry.status,
            forge_primitives::ThreadLiveness::Failed,
            "the refused boot re-spawn is not live"
        );
        assert!(
            entry
                .diagnostic
                .as_deref()
                .is_some_and(|reason| reason.contains("already checked out")),
            "and the reason is on the row for a reader, not just some worktree word: {:?}",
            entry.diagnostic
        );
        assert!(err.contains("already checked out"), "the dropped reply still carries it: {err}");
    }

    /// A `--new` re-spawn lands on the worktree the thread already has:
    /// registered at the derived path, holding its own branch, there to be
    /// reused. Refusing that would take out every fresh re-spawn, so the
    /// path comparison has to read a symlinked repo root as one directory.
    #[tokio::test]
    async fn a_fresh_spawn_onto_the_threads_own_worktree_gets_past_the_step() {
        let (workspace, key, derived, repo, _config) = git_spawn_fixture("reviewer");
        std::fs::create_dir_all(derived.parent().expect("worktrees dir")).expect("mkdir worktrees");
        run_git(
            repo.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "worktree-reviewer",
                derived.to_str().expect("utf8 path"),
            ],
        );

        let err = spawn_reply(&workspace, &key, "reviewer", false)
            .await
            .expect("reply channel")
            .expect_err("the spawn still fails, at the account walk");

        assert!(
            err.contains("declares no model"),
            "the spawn is admitted onto the worktree it already has: {err}"
        );
    }

    /// Stub whose `forge.toml` caps the `forge` project at the given
    /// override via the entry's `max_threads`, loaded through the
    /// real config path because the full spawn below reads
    /// `config.projects`. The `notes` project stays at the default.
    /// Projects point at throwaway dirs: a real repo path would make
    /// `is_git` true and hang `--worktree <label>` spawns off the
    /// actual checkout.
    fn stub_with_project_cap(
        limit: usize,
    ) -> (Arc<Workspace>, (tempfile::TempDir, tempfile::TempDir)) {
        let dir = tempdir().expect("config tempdir");
        let projects_dir = tempdir().expect("projects tempdir");
        let forge_path = projects_dir.path().join("forge").display().to_string();
        let notes_path = projects_dir.path().join("notes").display().to_string();
        fs::create_dir_all(&forge_path).expect("create forge project dir");
        fs::create_dir_all(&notes_path).expect("create notes project dir");
        fs::write(
            forge_toml_path(dir.path()),
            format!(
                r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "{forge_path}"
max_threads = {limit}
model = "claude-sonnet-5"

[[orgs.projects]]
name = "notes"
path = "{notes_path}"
model = "claude-sonnet-5"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#
            ),
        )
        .expect("write forge.toml");
        let workspace =
            Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace new"));
        workspace.seed_test_ready_account("Stargate");
        (workspace, (dir, projects_dir))
    }

    fn seeded_project(workspace: &Arc<Workspace>) -> ProjectKey {
        workspace
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("seeded project present")
            .key
    }

    /// #976: an orchestrator-driven spawn at the project's thread cap
    /// replies a clean error naming the limit and inserts no entry.
    #[tokio::test]
    async fn spawn_thread_over_limit_refuses_and_creates_nothing() {
        let (workspace, _config_dir) = stub_with_project_cap(2);
        let project = seeded_project(&workspace);
        workspace.insert_live_thread(&project, fake_thread_entry("w1", "w1"));
        workspace.insert_live_thread(&project, fake_thread_entry("w2", "w2"));

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            project.clone(),
            ThreadSpawnArgs {
                label: "w3".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );

        let err = rx.await.expect("reply").expect_err("at-limit spawn must refuse");
        assert!(err.contains("thread limit reached"), "names the refusal: {err}");
        assert!(err.contains("cap is 2"), "names the cap: {err}");
        assert_eq!(
            workspace.list_live_threads(&project).len(),
            2,
            "the refused spawn creates no thread"
        );

        // Label precedence: at the cap, a DUPLICATE label reports the
        // collision, not the cap - the orchestrator is pointed at the remedy
        // that matches the actual problem.
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            project.clone(),
            ThreadSpawnArgs {
                label: "w1".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let err = rx.await.expect("reply").expect_err("a live label must refuse");
        assert!(
            err.contains("already live") && !err.contains("thread limit reached"),
            "the collision wins over the cap: {err}"
        );
    }

    /// **A fresh spawn refused at admission leaves the seat's cached vault
    /// approvals intact.** The refusal happens before any occupant registers,
    /// so an earlier occupant's approvals survive the refused attempt.
    #[tokio::test]
    async fn a_spawn_refused_at_the_cap_leaves_the_seats_cached_approvals() {
        let (workspace, _config_dir) = stub_with_project_cap(1);
        let project = seeded_project(&workspace);
        workspace.insert_live_thread(&project, fake_thread_entry("w1", "w1"));
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let seat = SessionSlot::thread("Default", "forge", "w2");
        let other = SessionSlot::orchestrator("Default", "forge");
        session.test_seed_item_approval(&seat, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        assert!(session.test_has_seat_approvals(&seat), "precondition: the seat is cached");

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            project,
            ThreadSpawnArgs {
                label: "w2".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let err = rx.await.expect("reply").expect_err("the at-cap fresh spawn is refused");
        assert!(err.contains("thread limit reached"), "names the refusal: {err}");
        assert!(
            session.test_has_seat_approvals(&seat),
            "a spawn refused before admission leaves the seat's cached approvals alone",
        );
        assert!(
            session.test_has_item_approval(&seat, "item-1", Some("password")),
            "including the item entry it holds",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its entries");
    }

    /// The cap is PER PROJECT: the gate counts only the spawning
    /// project's live threads, against that project's own
    /// `max_threads` override, else the default of
    /// 2. Threads live in other projects neither consume the budget
    /// nor raise it.
    #[tokio::test]
    async fn the_cap_is_per_project() {
        let (workspace, _config_dir) = stub_with_project_cap(1);
        let forge_project = seeded_project(&workspace);
        let notes_project = workspace
            .list_projects()
            .into_iter()
            .find(|v| v.name == "notes")
            .expect("seeded notes project present")
            .key;
        // forge sits at its own cap (override 1); notes still has its
        // full default budget of 2.
        workspace.insert_live_thread(&forge_project, fake_thread_entry("w1", "w1"));

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            notes_project.clone(),
            ThreadSpawnArgs {
                label: "w2".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let reply = rx.await.expect("reply");
        assert!(
            reply.is_ok(),
            "a thread in another project must not consume notes' budget: {:?}",
            reply.err()
        );
        if let Ok(reply) = reply {
            workspace.release_session(&SessionSlot::from_str_for_test(reply.session_id));
        }

        // notes fills to its own default cap of 2 and refuses past it.
        workspace.insert_live_thread(&notes_project, fake_thread_entry("w3", "w3"));
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            notes_project.clone(),
            ThreadSpawnArgs {
                label: "w4".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let err = rx.await.expect("reply").expect_err("notes at its cap must refuse");
        assert!(err.contains("thread limit reached"), "names the refusal: {err}");
        assert!(err.contains("cap is 2"), "names notes' own cap: {err}");
        assert!(
            err.contains(&format!("project '{}' has 2 threads live", notes_project.as_str())),
            "notes' refusal counts only notes' threads: {err}"
        );

        // forge's override still governs forge.
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            forge_project.clone(),
            ThreadSpawnArgs {
                label: "w5".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let err = rx.await.expect("reply").expect_err("forge at its cap must refuse");
        assert!(err.contains("cap is 1"), "names forge's override: {err}");
        assert!(
            err.contains(&format!("project '{}' has 1 thread live", forge_project.as_str())),
            "forge's refusal counts only forge's threads, singular: {err}"
        );
    }

    /// The override raises as well as lowers: a cap above the default
    /// admits past 2. Every other cap test also passes if the
    /// resolution clamps the override to the default, and the raise
    /// direction is the one the forge project's own config depends on.
    #[tokio::test]
    async fn a_cap_above_the_default_admits_past_two() {
        let (workspace, _config_dir) = stub_with_project_cap(3);
        let project = seeded_project(&workspace);
        workspace.insert_live_thread(&project, fake_thread_entry("w1", "w1"));
        workspace.insert_live_thread(&project, fake_thread_entry("w2", "w2"));

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            project.clone(),
            ThreadSpawnArgs {
                label: "w3".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let reply = rx.await.expect("reply");
        assert!(
            reply.is_ok(),
            "the override must raise the cap past the default: {:?}",
            reply.err()
        );
        assert_eq!(
            workspace.list_live_threads(&project).len(),
            3,
            "the admitted spawn creates its thread"
        );
        if let Ok(reply) = reply {
            workspace.release_session(&SessionSlot::from_str_for_test(reply.session_id));
        }
    }

    /// The notice the orchestrator reads: a thread spawned onto an account the
    /// walk had to take while it was bailed comes back named in the
    /// reply, so the orchestrator hears it at spawn rather than when the thread
    /// stalls. The join from the spawned handle's account to the reply
    /// is the whole mechanism, and a regression there would drop the
    /// notice silently.
    #[tokio::test]
    async fn a_thread_spawned_onto_a_degraded_account_reports_it() {
        let (workspace, _config_dir) = stub_with_project_cap(2);
        let project = seeded_project(&workspace);
        workspace.account_pool().set_loading(
            &forge_gateway::AccountKey("Stargate".to_owned()),
            forge_gateway::LoadingState::Bailed,
        );

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            project.clone(),
            ThreadSpawnArgs {
                label: "w1".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let reply = rx.await.expect("reply").expect("the spawn is admitted");
        assert_eq!(
            reply.rate_limited_account.as_deref(),
            Some("Stargate"),
            "the bailed account is named in the reply, which is what raises the notice",
        );
        // This fixture's projects are throwaway dirs, not git repos, so this
        // thread runs in the project root: the reply must not name a worktree
        // that was never created.
        assert_eq!(reply.worktree, None, "a non-git project's thread has no worktree");
        workspace.release_session(&SessionSlot::from_str_for_test(reply.session_id));
    }

    /// The atomicity pin, at the layer it lives: concurrent
    /// `insert_live_thread_if_label_absent` calls at cap 1 admit
    /// exactly one and refuse the rest, whatever order the lock grants.
    /// Direct inserts, so no spawn machinery can retire an entry
    /// mid-race. A barrier releases all callers at once; the count only
    /// stays at 1 if the cap check and the push share the lock.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_cap_gate_admits_exactly_one() {
        let (workspace, _config_dir) = stub_with_project_cap(1);
        let project = seeded_project(&workspace);
        let barrier = Arc::new(tokio::sync::Barrier::new(32));

        let mut handles = Vec::new();
        for n in 0..32 {
            let workspace = Arc::clone(&workspace);
            let project = project.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                let entry = fake_thread_entry(&format!("w{n}"), &format!("w{n}-session"));
                workspace.insert_live_thread_if_label_absent(&project, entry, Some(1))
            }));
        }

        let mut admitted = 0;
        let mut refused = 0;
        for handle in handles {
            match handle.await.expect("insert task joins") {
                Ok(_) => admitted += 1,
                Err(LiveThreadRefusal::AtCap { live, cap }) => {
                    refused += 1;
                    assert_eq!((live, cap), (1, 1), "the refusal names the count and the cap");
                }
                Err(other) => panic!("no label collisions at distinct labels: {other:?}"),
            }
        }
        assert_eq!(admitted, 1, "exactly one insert wins the cap");
        assert_eq!(refused, 31, "every other insert is refused by the cap");
        assert_eq!(
            workspace.list_live_threads(&project).len(),
            1,
            "the pool holds exactly the one admitted entry"
        );
    }

    /// The same gate through the full handler: eight concurrent
    /// orchestrator-driven spawns at cap 1, and the live (`Spawning`/`Running`)
    /// count never exceeds 1.
    ///
    /// Exactly one of the eight is admitted, which the stand-in is what
    /// makes assertable: with a real child the reply count is tolerant,
    /// because a winner whose subprocess dies asynchronously is
    /// transitioned to `Failed` by the spawn-failure handler, freeing
    /// its slot for a queued spawn.
    ///
    /// That stand-in is not only for determinism - a real child booted
    /// against this fixture's config directory outlives the test: the
    /// guard that removes the tree drops as soon as the assertions hold,
    /// and the child then writes the CLI's `.claude.json` layout back
    /// into the deleted path.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_spawns_keep_the_live_count_under_the_cap() {
        let (workspace, _config_dir) = stub_with_project_cap(1);
        // Held for the test's lifetime: the receiver IS the stand-in's
        // dispatcher, and dropping it fails the admitted spawn, which
        // rolls the entry back and hands the freed slot on.
        let (stand_in, _agent_rx) = Workspace::testing_stub_handle();
        workspace.install_test_spawn_handle(stand_in);

        let mut handles = Vec::new();
        for n in 0..8 {
            let workspace = Arc::clone(&workspace);
            handles.push(tokio::spawn(async move {
                let project = seeded_project(&workspace);
                let (tx, rx) = tokio::sync::oneshot::channel();
                handle_spawn_thread(
                    &workspace,
                    project,
                    ThreadSpawnArgs {
                        label: format!("w{n}"),
                        charter: "charter".to_owned(),
                        kick: None,
                        resume_kick: None,
                        interactive: false,
                        mcp_families: None,
                        cwd: None,
                        engine: None,
                    },
                    SessionSlot::from_str_for_test("orchestrator"),
                    None,
                    false,
                    tx,
                );
                rx.await.expect("reply")
            }));
        }

        let mut winners = 0;
        let mut winner_sessions = Vec::new();
        for handle in handles {
            match handle.await.expect("spawn task joins") {
                Ok(reply) => {
                    winners += 1;
                    winner_sessions.push(SessionSlot::from_str_for_test(reply.session_id));
                }
                Err(message) => {
                    assert!(
                        message.contains("thread limit reached"),
                        "the only refusal is the cap, never a collision or other error: {message}"
                    );
                }
            }
        }
        assert_eq!(winners, 1, "the cap admits the first arrival and refuses the other seven");
        let project = seeded_project(&workspace);
        let live = workspace.list_live_threads(&project).iter().filter(|w| w.is_live()).count();
        assert!(live <= 1, "no overshoot past the cap; got {live} live threads");
        // Release closes each winner's Command channel, so the
        // SessionTask's disconnect() reaps the client; kill_on_drop is
        // the backstop.
        for session in winner_sessions {
            workspace.release_session(&session);
        }
    }

    /// #976's open question, decided: the boot-time respawn wave is
    /// EXEMPT from the cap. Persisted threads are state the user
    /// already had, and the boot path drops the spawn reply, so an
    /// over-limit refusal there would strand rows silently with no
    /// retry. The exempt spawn proceeds past the cap.
    #[tokio::test]
    async fn boot_respawn_spawn_is_exempt_from_the_limit() {
        let (workspace, _config_dir) = stub_with_project_cap(2);
        let project = seeded_project(&workspace);
        workspace.insert_live_thread(&project, fake_thread_entry("w1", "w1"));
        workspace.insert_live_thread(&project, fake_thread_entry("w2", "w2"));

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            project.clone(),
            ThreadSpawnArgs {
                label: "w3".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            true,
            tx,
        );

        let reply = rx.await.expect("reply");
        assert!(reply.is_ok(), "boot respawn must not be refused by the cap: {:?}", reply.err());
        assert_eq!(
            workspace.list_live_threads(&project).len(),
            3,
            "the exempt spawn creates its thread"
        );
        if let Ok(reply) = reply {
            workspace.release_session(&SessionSlot::from_str_for_test(reply.session_id));
        }
    }

    /// #976: a despawn frees its slot; the next orchestrator-driven spawn
    /// succeeds.
    #[tokio::test]
    async fn despawn_frees_a_spawn_slot() {
        let (workspace, _config_dir) = stub_with_project_cap(1);
        let project = seeded_project(&workspace);
        workspace.insert_live_thread(&project, fake_thread_entry("w1", "w1"));

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            project.clone(),
            ThreadSpawnArgs {
                label: "w2".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let err = rx.await.expect("reply").expect_err("at-limit spawn must refuse");
        assert!(err.contains("thread limit reached"), "names the refusal: {err}");

        let (despawn_tx, despawn_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "w1", false, despawn_tx);
        let outcome = despawn_rx.await.expect("despawn reply");
        assert!(
            matches!(outcome, crate::protocol::DespawnResult::Despawned { .. }),
            "the thread despawns: {outcome:?}"
        );

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            project.clone(),
            ThreadSpawnArgs {
                label: "w2".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let reply = rx.await.expect("reply");
        assert!(reply.is_ok(), "the freed slot lets the next spawn through: {:?}", reply.err());
        if let Ok(reply) = reply {
            workspace.release_session(&SessionSlot::from_str_for_test(reply.session_id));
        }
    }

    /// A `Failed` thread holds no cap slot, matching the label-dedup
    /// which already treats `Failed` as not-live. One connection
    /// failure must not wedge every later spawn until a manual despawn.
    #[tokio::test]
    async fn a_failed_thread_does_not_consume_a_cap_slot() {
        let (workspace, _config_dir) = stub_with_project_cap(1);
        let project = seeded_project(&workspace);
        let mut failed = fake_thread_entry("dead", "dead-1");
        failed.status = forge_primitives::ThreadLiveness::Failed;
        workspace.insert_live_thread(&project, failed);

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            project,
            ThreadSpawnArgs {
                label: "fresh".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            None,
            false,
            tx,
        );
        let reply = rx.await.expect("reply");
        assert!(reply.is_ok(), "the Failed thread must not consume the slot: {:?}", reply.err());
        if let Ok(reply) = reply {
            workspace.release_session(&SessionSlot::from_str_for_test(reply.session_id));
        }
    }

    /// `handle_close_thread` removes the thread entry, releases the
    /// session, and emits `ThreadStatusChanged { Removed }`. The
    /// label-targeting picks the latest-spawned duplicate.
    #[tokio::test]
    async fn close_thread_removes_entry_and_emits_removed() {
        let (workspace, mut rx) = Workspace::testing_stub();
        let project = ProjectKey::new("forge");
        workspace.insert_live_thread(&project, fake_thread_entry("r1", "thread-1"));

        handle_close_thread(&workspace, &project, "r1");

        assert!(workspace.list_live_threads(&project).is_empty());
        let mut frames: Vec<(&str, SessionSlot)> = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            match std::sync::Arc::unwrap_or_clone(frame.update) {
                SessionUpdate::Releasing { key } => frames.push(("releasing", key)),
                SessionUpdate::ThreadStatusChanged {
                    action: ThreadStatusAction::Removed,
                    status,
                    ..
                } => {
                    frames.push(("removed", status.slot));
                }
                _ => {}
            }
        }
        // The release first, so other views' rows say where the seat is going
        // from the gesture; the removal follows it (#1930).
        assert_eq!(
            frames.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(),
            vec!["releasing", "removed"],
            "the close announces the release ahead of the removal: {frames:?}",
        );
        assert_eq!(frames[0].1, frames[1].1, "and both name the seat that closed");
    }

    /// **A live thread's despawn announces the release at the gesture**, not
    /// at its removal: the worktree cleanup can run for minutes and the
    /// removal frame only follows it, so without this every other view's row
    /// reads that thread as working for the whole cleanup (#1930).
    #[tokio::test]
    async fn a_live_despawn_announces_the_release_before_its_removal() {
        let (workspace, mut rx) = Workspace::testing_stub();
        let project = ProjectKey::new("forge");
        workspace.insert_live_thread(&project, fake_thread_entry("r1", "thread-1"));

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "r1", false, tx);
        let _ = resp_rx.await.expect("despawn result");

        let mut frames: Vec<(&str, SessionSlot)> = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            match std::sync::Arc::unwrap_or_clone(frame.update) {
                SessionUpdate::Releasing { key } => frames.push(("releasing", key)),
                SessionUpdate::ThreadStatusChanged {
                    action: ThreadStatusAction::Removed,
                    status,
                    ..
                } => {
                    frames.push(("removed", status.slot));
                }
                _ => {}
            }
        }
        assert_eq!(
            frames.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(),
            vec!["releasing", "removed"],
            "the despawn announces the release ahead of the removal: {frames:?}",
        );
        assert_eq!(frames[0].1, frames[1].1, "and both name the seat that went");
    }

    /// **A live despawn clears the despawning seat's cached vault approvals**
    /// and leaves every other seat's alone.
    #[tokio::test]
    async fn a_despawn_clears_the_threads_cached_approvals() {
        let (workspace, _rx) = Workspace::testing_stub();
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let project = ProjectKey::new("forge");
        let entry = fake_thread_entry("r1", "thread-1");
        let thread_seat = entry.slot.clone();
        let other = SessionSlot::orchestrator("Default", "forge");
        session.test_seed_item_approval(&thread_seat, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", Some("password"), "rev-2");
        workspace.insert_live_thread(&project, entry);

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "r1", false, tx);
        let result = resp_rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "the live despawn lands: {result:?}",
        );

        assert!(
            !session.test_has_seat_approvals(&thread_seat),
            "the despawned thread's cached approvals are gone",
        );
        assert!(
            !session.test_has_item_approval(&thread_seat, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its cached approvals");
        assert!(
            session.test_has_item_approval(&other, "item-2", Some("password")),
            "including the item entry it holds",
        );
    }

    /// **A stranded-row despawn clears the seat's cached vault approvals too**,
    /// even though no live entry was left to announce a release for.
    #[tokio::test]
    async fn a_stranded_despawn_clears_the_threads_cached_approvals() {
        let StoreBackedStub { workspace, project, .. } = store_backed_stub();
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let seat = SessionSlot::thread("TestOrg", "proj-x", "stranded");
        let other = SessionSlot::orchestrator("TestOrg", "proj-x");
        session.test_seed_item_approval(&seat, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        workspace
            .record_thread_row(
                &project,
                "stranded",
                "stranded-id",
                "charter",
                Some("kick"),
                None,
                false,
                crate::threads::ThreadTree { is_git_repo: false, cwd: None },
                None,
                None,
            )
            .expect("seed the row whose live thread is gone");

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "stranded", false, tx);
        let result = resp_rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "the stranded despawn lands: {result:?}",
        );

        assert!(
            !session.test_has_seat_approvals(&seat),
            "the stranded seat's cached approvals are cleared by the despawn",
        );
        assert!(
            !session.test_has_item_approval(&seat, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its cached approvals");
    }

    async fn await_slot_connected(
        updates: &mut tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>,
        slot: &SessionSlot,
    ) {
        tokio::time::timeout(spawn_wait(), async {
            while let Some(seat) = updates.recv().await {
                if matches!(&*seat.update, SessionUpdate::Connected { key, .. } if key == slot) {
                    return;
                }
            }
            panic!("the update stream closed before the thread's session connected");
        })
        .await
        .expect("the thread's session reaches Connected");
    }

    /// **A re-spawned label does not inherit cached approvals**: the despawn
    /// cleared the seat, and the new occupant starts with an empty cache.
    #[tokio::test]
    async fn a_respawned_label_does_not_inherit_cached_approvals() {
        let _binary = MOCK_BINARY.lock().await;
        let dir = tempdir().expect("config tempdir");
        let project_dir = tempdir().expect("project tempdir");
        write_forge_toml(dir.path(), &project_dir.path().to_string_lossy());
        let workspace =
            Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
        workspace.seed_test_ready_account("Stargate");
        workspace.seed_test_gateway_ready(true);
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let project = workspace
            .list_projects()
            .into_iter()
            .find(|view| view.name == "forge")
            .expect("fixture project")
            .key;
        let slot = SessionSlot::thread("Default", "forge", "tester");
        let other = SessionSlot::orchestrator("Default", "forge");
        forge_agent::set_test_sdk_binary(Some(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../forge-sdk/tests/fixtures/mock_claude.sh")
                .to_owned(),
        ));
        let mut updates = workspace.subscribe_mirror();

        spawn_reply(&workspace, &project, "tester", false)
            .await
            .expect("reply channel")
            .expect("the first spawn is admitted");
        await_slot_connected(&mut updates, &slot).await;
        session.test_seed_item_approval(&slot, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        assert!(session.test_has_seat_approvals(&slot), "precondition: the seat is cached");

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "tester", false, tx);
        let result = resp_rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "the first thread's despawn lands: {result:?}",
        );
        assert!(!session.test_has_seat_approvals(&slot), "the despawn cleared the seat");

        spawn_reply(&workspace, &project, "tester", false)
            .await
            .expect("reply channel")
            .expect("the same label spawns again");
        await_slot_connected(&mut updates, &slot).await;
        assert!(
            !session.test_has_seat_approvals(&slot),
            "the re-spawned label starts without the previous occupant's approvals",
        );
        assert!(
            !session.test_has_item_approval(&slot, "item-1", Some("password")),
            "and none of its cached item entries",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its entries");

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "tester", false, tx);
        let result = resp_rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "the respawned thread's despawn lands: {result:?}",
        );
        forge_agent::set_test_sdk_binary(None);
    }

    /// **A fresh same-label spawn admitted before a crashed seat's heal
    /// clears the seat's cached vault approvals.** The crash keeps them
    /// while the heal is pending; a fresh spawn is a replacement occupant,
    /// not the heal's resume, so it must not inherit them. The heal's own
    /// tombstone goes with the spawn that supersedes it.
    #[tokio::test]
    async fn a_fresh_spawn_after_a_crash_clears_cached_approvals_before_heal() {
        let _binary = MOCK_BINARY.lock().await;
        let dir = tempdir().expect("config tempdir");
        let project_dir = tempdir().expect("project tempdir");
        let PreConnectReleaseFixture { workspace, project, slot, other, session } =
            pre_connect_release_fixture(dir.path(), project_dir.path());
        workspace.seed_test_thread_row(&project, "racer");
        let mut restarting = fake_thread_entry("racer", "crash-slot");
        restarting.slot = slot.clone();
        restarting.status = forge_primitives::ThreadLiveness::Restarting;
        workspace.insert_live_thread(&project, restarting);

        crash_connected_occupant(&workspace, &slot);
        assert!(
            session.test_has_seat_approvals(&slot),
            "premise: the connected crash keeps the seat's cached approvals for heal",
        );

        forge_agent::set_test_sdk_binary(Some(id_preserving_mock(dir.path())));
        let mut updates = workspace.subscribe_mirror();
        spawn_reply(&workspace, &project, "racer", false)
            .await
            .expect("reply channel")
            .expect("the fresh same-label spawn is admitted before the heal fires");
        await_slot_connected(&mut updates, &slot).await;
        assert!(
            !session.test_has_seat_approvals(&slot),
            "the fresh occupant does not inherit the crashed occupant's approvals",
        );
        assert!(
            !session.test_has_item_approval(&slot, "item-1", Some("password")),
            "and none of its cached item entries",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its entries");

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "racer", false, tx);
        let result = resp_rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "the fresh thread's despawn lands: {result:?}",
        );
        forge_agent::set_test_sdk_binary(None);
    }

    /// **A fresh same-label spawn admitted while the crashed connected
    /// occupant still owns the slot clears the cached approvals.** The
    /// occupant's task marks the seat Restarting before it releases its pool
    /// entry and command sender; a fresh spawn admitted in that window must
    /// still start with an empty cache once the occupant releases and the
    /// successor registers.
    #[tokio::test]
    async fn a_fresh_spawn_admitted_while_the_crashed_occupant_still_owns_the_slot_clears_approvals()
     {
        use forge_agent::client::SpawnFailureKind;
        use std::sync::atomic::{AtomicBool, Ordering};

        let _binary = MOCK_BINARY.lock().await;
        let dir = tempdir().expect("config tempdir");
        let project_dir = tempdir().expect("project tempdir");
        let PreConnectReleaseFixture { workspace, project, slot, other, session } =
            pre_connect_release_fixture(dir.path(), project_dir.path());
        workspace.seed_test_thread_row(&project, "racer");
        let mut restarting = fake_thread_entry("racer", "crash-slot");
        restarting.slot = slot.clone();
        restarting.status = forge_primitives::ThreadLiveness::Restarting;
        workspace.insert_live_thread(&project, restarting);

        // The connected occupant owns the slot while its crash is being
        // handled: pooled handle, command sender and teardown signal still
        // held, and its task not yet released.
        let dying = connected_crash_task(&workspace, &slot);
        let dying = Arc::new(parking_lot::Mutex::new(Some(dying)));
        let ran = Arc::new(AtomicBool::new(false));
        let probe_dying = Arc::clone(&dying);
        let probe_ran = Arc::clone(&ran);
        *workspace.spawn_lookup_probe.lock() = Some(Arc::new(move || {
            let Some(mut task) = probe_dying.lock().take() else { return };
            assert!(
                !task.translate_event(forge_agent::client::AgentEvent::ConnectionFailed {
                    message: "the child exited".to_owned(),
                    kind: SpawnFailureKind::Unclassified,
                }),
                "the connected crash ends the occupant's task",
            );
            drop(task);
            probe_ran.store(true, Ordering::SeqCst);
        }));

        forge_agent::set_test_sdk_binary(Some(id_preserving_mock(dir.path())));
        let mut updates = workspace.subscribe_mirror();
        let reply = spawn_reply(&workspace, &project, "racer", false)
            .await
            .expect("reply channel")
            .expect("the fresh same-label spawn is admitted while the crash is in flight");
        assert!(
            ran.load(Ordering::SeqCst),
            "the dying occupant's crash ran in the admission window",
        );
        await_slot_connected(&mut updates, &slot).await;
        *workspace.spawn_lookup_probe.lock() = None;

        assert!(
            !session.test_has_seat_approvals(&slot),
            "the fresh occupant does not inherit the crashed occupant's approvals",
        );
        assert!(
            !session.test_has_item_approval(&slot, "item-1", Some("password")),
            "and none of its cached item entries",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its entries");
        assert_eq!(
            workspace.running_session_id_for(&slot).as_deref(),
            Some(reply.session_id.as_str()),
            "the successor registered under its own id",
        );

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "racer", false, tx);
        let result = resp_rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "the fresh thread's despawn lands: {result:?}",
        );
        forge_agent::set_test_sdk_binary(None);
    }

    /// **A pre-connect task dropped in the window between answering its
    /// teardown and releasing its pool entry still clears the seat's cached
    /// vault approvals when a racing spawn reaps the stale entry.** The
    /// crashed occupant's kept approvals do not survive the failed attempt
    /// into the rebuilding spawn.
    #[tokio::test]
    async fn a_pre_connect_task_reaped_mid_drop_clears_cached_approvals() {
        use forge_agent::Agent;
        use std::sync::atomic::{AtomicBool, Ordering};

        let _binary = MOCK_BINARY.lock().await;
        let dir = tempdir().expect("config tempdir");
        let project_dir = tempdir().expect("project tempdir");
        let PreConnectReleaseFixture { workspace, project, slot, other, session } =
            pre_connect_release_fixture(dir.path(), project_dir.path());

        // The pre-connect task's pool entry, sender, domain and teardown are
        // still held while its Drop is mid-flight: the teardown is already
        // answered, so a racing spawn's fast path treats the pooled handle
        // as stale and reaps it.
        let (handle, _agent_cmds) = Agent::testing_stub();
        let arc = Arc::new(handle);
        workspace.pool.lock().insert(
            slot.clone(),
            crate::workspace::PooledAgent {
                handle: Arc::clone(&arc),
                account: forge_gateway::AccountKey("test".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "failed-attempt-session".to_owned(),
            },
        );
        let domain = workspace.register_domain_session(slot.clone(), Some(Arc::clone(&arc)));
        let (cmd_tx, command_rx) = tokio::sync::mpsc::unbounded_channel();
        workspace.command_senders.lock().insert(slot.clone(), cmd_tx);
        let teardown = workspace.mint_session_teardown(&slot).expect("a task's teardown signal");
        teardown.send_replace(true);
        let task = crate::session_task::SessionTask {
            key: slot.clone(),
            handle: arc,
            command_rx,
            domain,
            update_tx: workspace.update_sender(),
            connected_once: false,
            workspace: Arc::downgrade(&workspace),
            compaction_count: 0,
            successor: None,
            teardown_done: Some(teardown),
        };
        let dying = Arc::new(parking_lot::Mutex::new(Some(task)));
        let ran = Arc::new(AtomicBool::new(false));
        let probe_dying = Arc::clone(&dying);
        let probe_ran = Arc::clone(&ran);
        *workspace.spawn_rebuild_probe.lock() = Some(Arc::new(move || {
            let Some(task) = probe_dying.lock().take() else { return };
            drop(task);
            probe_ran.store(true, Ordering::SeqCst);
        }));

        forge_agent::set_test_sdk_binary(Some(id_preserving_mock(dir.path())));
        let mut updates = workspace.subscribe_mirror();
        let resumed_id = "11111111-2222-3333-4444-555555555555";
        let (tx, reply) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            project.clone(),
            ThreadSpawnArgs {
                label: "racer".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator"),
            Some(resumed_id),
            false,
            tx,
        );
        let reply =
            reply.await.expect("reply channel").expect("the resume spawn rebuilds the stale seat");
        assert!(ran.load(Ordering::SeqCst), "the racing spawn reaped the mid-Drop task");
        await_slot_connected(&mut updates, &slot).await;
        *workspace.spawn_rebuild_probe.lock() = None;

        assert!(
            !session.test_has_seat_approvals(&slot),
            "the failed attempt's cached approvals are gone even though the racing spawn reaped it",
        );
        assert!(
            !session.test_has_item_approval(&slot, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its entries");
        assert_eq!(
            workspace.running_session_id_for(&slot).as_deref(),
            Some(reply.session_id.as_str()),
            "the rebuilding spawn registered its successor",
        );

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "racer", false, tx);
        let result = resp_rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "the rebuilt thread's despawn lands: {result:?}",
        );
        forge_agent::set_test_sdk_binary(None);
    }

    /// **A pre-connect task's failed attempt still clears the seat's cached
    /// approvals when a resume spawn reaps it and registers its successor
    /// before the dying task reaches its own clear.** The failure travels
    /// with the seat, recorded before the teardown answer, so the successor's
    /// registration consumes it under the pool lock; the dying task's later
    /// fenced clear sees a live successor and skips without leaving the
    /// crashed occupant's approvals behind.
    #[tokio::test]
    async fn a_resume_spawn_registered_before_the_pre_connect_drop_clears_cached_approvals() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let _binary = MOCK_BINARY.lock().await;
        let dir = tempdir().expect("config tempdir");
        let project_dir = tempdir().expect("project tempdir");
        let PreConnectReleaseFixture { workspace, project, slot, other, session } =
            pre_connect_release_fixture(dir.path(), project_dir.path());
        let task = pre_connect_task(&workspace, &slot, "failed-attempt-session");

        // The resume spawn runs inside the dying task's Drop, after the
        // teardown is answered and before the task releases or clears.
        let resumed_id = "11111111-2222-3333-4444-555555555555";
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let probe_tx = Arc::new(parking_lot::Mutex::new(Some(reply_tx)));
        let probe_workspace = Arc::clone(&workspace);
        let probe_project = project.clone();
        let probe_ran = Arc::new(AtomicBool::new(false));
        let probe_ran_flag = Arc::clone(&probe_ran);
        *workspace.session_drop_probe.lock() = Some(Arc::new(move || {
            let Some(tx) = probe_tx.lock().take() else { return };
            handle_spawn_thread(
                &probe_workspace,
                probe_project.clone(),
                ThreadSpawnArgs {
                    label: "racer".to_owned(),
                    charter: "charter".to_owned(),
                    kick: None,
                    resume_kick: None,
                    interactive: false,
                    mcp_families: None,
                    cwd: None,
                    engine: None,
                },
                SessionSlot::from_str_for_test("orchestrator"),
                Some(resumed_id),
                false,
                tx,
            );
            probe_ran_flag.store(true, Ordering::SeqCst);
        }));

        forge_agent::set_test_sdk_binary(Some(id_preserving_mock(dir.path())));
        let mut updates = workspace.subscribe_mirror();
        drop(task);
        let reply = reply_rx
            .await
            .expect("reply channel")
            .expect("the resume spawn rebuilds the stale seat");
        assert!(probe_ran.load(Ordering::SeqCst), "the spawn ran inside the dying task's Drop");
        await_slot_connected(&mut updates, &slot).await;
        *workspace.session_drop_probe.lock() = None;

        assert!(
            !session.test_has_seat_approvals(&slot),
            "the failed attempt's cached approvals are gone despite the successor registering first",
        );
        assert!(
            !session.test_has_item_approval(&slot, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its entries");
        assert_eq!(
            workspace.running_session_id_for(&slot).as_deref(),
            Some(reply.session_id.as_str()),
            "the resume spawn registered its successor",
        );

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "racer", false, tx);
        let result = resp_rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "the rebuilt thread's despawn lands: {result:?}",
        );
        forge_agent::set_test_sdk_binary(None);
    }

    struct PreConnectReleaseFixture {
        workspace: Arc<Workspace>,
        project: ProjectKey,
        slot: SessionSlot,
        other: SessionSlot,
        session: Arc<forge_tools::vault::VaultSession>,
    }

    fn pre_connect_release_fixture(
        config_dir: &std::path::Path,
        project_path: &std::path::Path,
    ) -> PreConnectReleaseFixture {
        write_forge_toml_with_long_heal_backoff(config_dir, &project_path.to_string_lossy());
        let workspace =
            Arc::new(Workspace::new_for_test(config_dir.to_owned()).expect("workspace"));
        workspace.seed_test_ready_account("Stargate");
        workspace.seed_test_gateway_ready(true);
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let project = workspace
            .list_projects()
            .into_iter()
            .find(|view| view.name == "forge")
            .expect("fixture project")
            .key;
        let slot = SessionSlot::thread("Default", "forge", "racer");
        let other = SessionSlot::orchestrator("Default", "forge");
        session.test_seed_item_approval(&slot, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        assert!(session.test_has_seat_approvals(&slot), "precondition: the seat is cached");
        PreConnectReleaseFixture { workspace, project, slot, other, session }
    }

    /// A task that owns `slot` without having connected: pooled handle,
    /// domain, command sender and an unanswered teardown signal.
    fn pre_connect_task(
        workspace: &Arc<Workspace>,
        slot: &SessionSlot,
        session_id: &str,
    ) -> crate::session_task::SessionTask {
        let (handle, _agent_cmds) = forge_agent::Agent::testing_stub();
        let arc = Arc::new(handle);
        workspace.pool.lock().insert(
            slot.clone(),
            crate::workspace::PooledAgent {
                handle: Arc::clone(&arc),
                account: forge_gateway::AccountKey("test".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: session_id.to_owned(),
            },
        );
        let domain = workspace.register_domain_session(slot.clone(), Some(Arc::clone(&arc)));
        let (cmd_tx, command_rx) = tokio::sync::mpsc::unbounded_channel();
        workspace.command_senders.lock().insert(slot.clone(), cmd_tx);
        let teardown = workspace.mint_session_teardown(slot).expect("a task's teardown signal");
        crate::session_task::SessionTask {
            key: slot.clone(),
            handle: arc,
            command_rx,
            domain,
            update_tx: workspace.update_sender(),
            connected_once: false,
            workspace: Arc::downgrade(workspace),
            compaction_count: 0,
            successor: None,
            teardown_done: Some(teardown),
        }
    }

    /// Install a resume spawn of `label` to run in the dying pre-connect
    /// task's exit gap, after its release and before its fenced clear.
    fn resume_spawn_in_exit_gap(
        workspace: &Arc<Workspace>,
        project: &ProjectKey,
        label: &str,
        resumed_id: &str,
    ) -> (
        Arc<std::sync::atomic::AtomicBool>,
        tokio::sync::oneshot::Receiver<Result<ThreadSpawnReply, String>>,
    ) {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let probe_tx = Arc::new(parking_lot::Mutex::new(Some(reply_tx)));
        let probe_workspace = Arc::clone(workspace);
        let probe_project = project.clone();
        let label = label.to_owned();
        let resumed_id = resumed_id.to_owned();
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let probe_ran = Arc::clone(&ran);
        *workspace.pre_connect_release_probe.lock() = Some(Arc::new(move || {
            let Some(tx) = probe_tx.lock().take() else { return };
            handle_spawn_thread(
                &probe_workspace,
                probe_project.clone(),
                ThreadSpawnArgs {
                    label: label.clone(),
                    charter: "charter".to_owned(),
                    kick: None,
                    resume_kick: None,
                    interactive: false,
                    mcp_families: None,
                    cwd: None,
                    engine: None,
                },
                SessionSlot::from_str_for_test("orchestrator"),
                Some(resumed_id.as_str()),
                false,
                tx,
            );
            probe_ran.store(true, std::sync::atomic::Ordering::SeqCst);
        }));
        (ran, reply_rx)
    }

    /// **A resume spawn registering right after a pre-connect task's
    /// `ConnectionFailed` release still clears the seat's cached approvals
    /// at registration.** The dying task records the failed attempt before
    /// releasing the slot, so the successor wears the record and clears
    /// under the pool lock; the dying task's fenced clear then sees a live
    /// successor and skips without leaving the failed attempt's cache behind.
    #[tokio::test]
    async fn a_resume_spawn_registered_after_a_connection_failed_pre_connect_release_clears_cached_approvals()
     {
        use std::sync::atomic::Ordering;

        let _binary = MOCK_BINARY.lock().await;
        let dir = tempdir().expect("config tempdir");
        let project_dir = tempdir().expect("project tempdir");
        let fixture = pre_connect_release_fixture(dir.path(), project_dir.path());
        let workspace = &fixture.workspace;
        let mut task = pre_connect_task(workspace, &fixture.slot, "failed-attempt-session");
        let (ran, reply_rx) = resume_spawn_in_exit_gap(
            workspace,
            &fixture.project,
            "racer",
            "11111111-2222-3333-4444-555555555555",
        );

        forge_agent::set_test_sdk_binary(Some(id_preserving_mock(dir.path())));
        let mut updates = workspace.subscribe_mirror();
        let continues = task.translate_event(forge_agent::client::AgentEvent::ConnectionFailed {
            message: "the child exited".to_owned(),
            kind: forge_agent::client::SpawnFailureKind::Unclassified,
        });
        assert!(!continues, "the pre-connect ConnectionFailed ends the task");
        assert!(ran.load(Ordering::SeqCst), "the resume spawn ran in the exit gap");
        drop(task);
        let reply =
            reply_rx.await.expect("reply channel").expect("the resume spawn rebuilds the seat");
        await_slot_connected(&mut updates, &fixture.slot).await;
        *workspace.pre_connect_release_probe.lock() = None;

        assert!(
            !fixture.session.test_has_seat_approvals(&fixture.slot),
            "the failed attempt's approvals are gone even though the successor registered first",
        );
        assert!(
            !fixture.session.test_has_item_approval(&fixture.slot, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(
            fixture.session.test_has_seat_approvals(&fixture.other),
            "another seat keeps its entries",
        );
        assert_eq!(
            workspace.running_session_id_for(&fixture.slot).as_deref(),
            Some(reply.session_id.as_str()),
            "the resume spawn registered its successor",
        );

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(workspace, &fixture.project, "racer", false, tx);
        let result = resp_rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "the rebuilt thread's despawn lands: {result:?}",
        );
        forge_agent::set_test_sdk_binary(None);
    }

    /// **A resume spawn registering right after a pre-connect task's run-tail
    /// release still clears the seat's cached approvals at registration.**
    /// The event channel closes before any connect, so `run` hands the
    /// failed attempt to the seat before releasing it; the successor's
    /// registration consumes the record while the dying task is still
    /// awaiting its disconnect.
    #[tokio::test]
    async fn a_resume_spawn_registered_after_a_run_tail_pre_connect_release_clears_cached_approvals()
     {
        use std::sync::atomic::Ordering;

        let _binary = MOCK_BINARY.lock().await;
        let dir = tempdir().expect("config tempdir");
        let project_dir = tempdir().expect("project tempdir");
        let fixture = pre_connect_release_fixture(dir.path(), project_dir.path());
        let workspace = &fixture.workspace;
        let task = pre_connect_task(workspace, &fixture.slot, "failed-attempt-session");
        let (ran, reply_rx) = resume_spawn_in_exit_gap(
            workspace,
            &fixture.project,
            "racer",
            "11111111-2222-3333-4444-555555555555",
        );

        forge_agent::set_test_sdk_binary(Some(id_preserving_mock(dir.path())));
        let mut updates = workspace.subscribe_mirror();
        task.run().await;
        assert!(ran.load(Ordering::SeqCst), "the resume spawn ran in the exit gap");
        let reply =
            reply_rx.await.expect("reply channel").expect("the resume spawn rebuilds the seat");
        await_slot_connected(&mut updates, &fixture.slot).await;
        *workspace.pre_connect_release_probe.lock() = None;

        assert!(
            !fixture.session.test_has_seat_approvals(&fixture.slot),
            "the failed attempt's approvals are gone even though the successor registered first",
        );
        assert!(
            !fixture.session.test_has_item_approval(&fixture.slot, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(
            fixture.session.test_has_seat_approvals(&fixture.other),
            "another seat keeps its entries",
        );
        assert_eq!(
            workspace.running_session_id_for(&fixture.slot).as_deref(),
            Some(reply.session_id.as_str()),
            "the resume spawn registered its successor",
        );

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(workspace, &fixture.project, "racer", false, tx);
        let result = resp_rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "the rebuilt thread's despawn lands: {result:?}",
        );
        forge_agent::set_test_sdk_binary(None);
    }

    /// **A resume spawn registering right after a pre-connect task exits on
    /// an already-taken event receiver still clears the seat's cached
    /// approvals at registration.** That exit releases the slot before the
    /// dying task's Drop runs, so the failure must travel with the seat just
    /// as the ConnectionFailed and run-tail exits do.
    #[tokio::test]
    async fn a_resume_spawn_registered_after_a_taken_receiver_release_clears_cached_approvals() {
        use std::sync::atomic::Ordering;

        let _binary = MOCK_BINARY.lock().await;
        let dir = tempdir().expect("config tempdir");
        let project_dir = tempdir().expect("project tempdir");
        let fixture = pre_connect_release_fixture(dir.path(), project_dir.path());
        let workspace = &fixture.workspace;
        let task = pre_connect_task(workspace, &fixture.slot, "failed-attempt-session");
        let _taken = task.handle.take_events().expect("the first take");
        let (ran, reply_rx) = resume_spawn_in_exit_gap(
            workspace,
            &fixture.project,
            "racer",
            "11111111-2222-3333-4444-555555555555",
        );

        forge_agent::set_test_sdk_binary(Some(id_preserving_mock(dir.path())));
        let mut updates = workspace.subscribe_mirror();
        task.run().await;
        assert!(ran.load(Ordering::SeqCst), "the resume spawn ran in the exit gap");
        let reply =
            reply_rx.await.expect("reply channel").expect("the resume spawn rebuilds the seat");
        await_slot_connected(&mut updates, &fixture.slot).await;
        *workspace.pre_connect_release_probe.lock() = None;

        assert!(
            !fixture.session.test_has_seat_approvals(&fixture.slot),
            "the failed attempt's approvals are gone even though the successor registered first",
        );
        assert!(
            !fixture.session.test_has_item_approval(&fixture.slot, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(
            fixture.session.test_has_seat_approvals(&fixture.other),
            "another seat keeps its entries",
        );
        assert_eq!(
            workspace.running_session_id_for(&fixture.slot).as_deref(),
            Some(reply.session_id.as_str()),
            "the resume spawn registered its successor",
        );

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(workspace, &fixture.project, "racer", false, tx);
        let result = resp_rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "the rebuilt thread's despawn lands: {result:?}",
        );
        forge_agent::set_test_sdk_binary(None);
    }

    /// **A crashed seat's cached vault approvals follow the operation that
    /// replaces it.** The connected crash keeps them for a heal resume; a
    /// task-less `/resume` and the heal's own resume continue the same seat
    /// and keep them, while a task-less `/new` or handoff is a fresh occupant
    /// and clears them. Another seat keeps its entries throughout.
    #[tokio::test]
    async fn crashed_seat_approvals_follow_the_operation_that_replaces_it() {
        enum Op {
            New { session_id: Option<&'static str>, handoff_build: bool },
            Resume,
            Heal,
        }
        enum Registered {
            Fresh(&'static str),
            Successor(&'static str),
            None,
        }
        struct Case {
            name: &'static str,
            thread: Option<&'static str>,
            op: Op,
            expect: &'static str,
            premise: &'static str,
            keeps: bool,
            seat_msg: &'static str,
            registered: Registered,
            despawn_msg: Option<&'static str>,
        }
        const RECORDED_ID: &str = "11111111-2222-3333-4444-555555555555";
        const RESUME_COMMAND_ID: &str = "22222222-2222-3333-4444-555555555555";
        const SUCCESSOR_ID: &str = "33333333-2222-3333-4444-555555555555";
        let cases = [
            Case {
                name: "task-less new on a crashed orchestrator",
                thread: None,
                op: Op::New { session_id: None, handoff_build: false },
                expect: "the task-less /new routes to the orchestrator's wake",
                premise: "premise: the crashed orchestrator keeps its cached approvals for heal",
                keeps: false,
                seat_msg: "the fresh orchestrator occupant does not inherit the crashed \
                           occupant's approvals",
                registered: Registered::Fresh(
                    "the fresh orchestrator registered under its new session id",
                ),
                despawn_msg: None,
            },
            Case {
                name: "task-less resume on a crashed orchestrator",
                thread: None,
                op: Op::Resume,
                expect: "the task-less /resume routes to the orchestrator's wake",
                premise: "premise: the crashed orchestrator keeps its cached approvals for heal",
                keeps: true,
                seat_msg: "the resumed orchestrator keeps the seat's cached approvals",
                registered: Registered::None,
                despawn_msg: None,
            },
            Case {
                name: "task-less handoff on a crashed thread",
                thread: Some("tester"),
                op: Op::New { session_id: Some(SUCCESSOR_ID), handoff_build: true },
                expect: "the task-less handoff routes to the thread's restore spawn",
                premise: "premise: the crashed thread seat keeps its cached approvals for heal",
                keeps: false,
                seat_msg: "the fresh handoff occupant does not inherit the crashed occupant's \
                           approvals",
                registered: Registered::Successor(
                    "the fresh handoff occupant runs under the explicit successor id",
                ),
                despawn_msg: Some("the handoff thread's despawn lands"),
            },
            Case {
                name: "task-less resume on a crashed thread",
                thread: Some("tester"),
                op: Op::Resume,
                expect: "the task-less /resume routes to the thread's restore spawn",
                premise: "premise: the crashed thread seat keeps its cached approvals for heal",
                keeps: true,
                seat_msg: "the resumed thread seat keeps its cached approvals",
                registered: Registered::None,
                despawn_msg: Some("the resumed thread's despawn lands"),
            },
            Case {
                name: "task-less new on a crashed thread",
                thread: Some("tester"),
                op: Op::New { session_id: None, handoff_build: false },
                expect: "the task-less /new routes to the thread's restore spawn",
                premise: "premise: the crashed thread seat keeps its cached approvals for heal",
                keeps: false,
                seat_msg: "the fresh thread occupant does not inherit the crashed occupant's \
                           approvals",
                registered: Registered::Fresh(
                    "the fresh thread registered under its new session id",
                ),
                despawn_msg: Some("the fresh thread's despawn lands"),
            },
            Case {
                name: "heal resume on a crashed thread",
                thread: Some("healer"),
                op: Op::Heal,
                expect: "the heal's resume spawn is admitted",
                premise: "premise: the connected crash keeps the seat's cached approvals for heal",
                keeps: true,
                seat_msg: "the resumed seat keeps its cached approvals",
                registered: Registered::None,
                despawn_msg: Some("the resumed thread's despawn lands"),
            },
        ];
        let _binary = MOCK_BINARY.lock().await;
        for case in cases {
            let dir = tempdir().expect("config tempdir");
            let project_dir = tempdir().expect("project tempdir");
            write_forge_toml_with_long_heal_backoff(
                dir.path(),
                &project_dir.path().to_string_lossy(),
            );
            let workspace =
                Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
            workspace.seed_test_ready_account("Stargate");
            workspace.seed_test_gateway_ready(true);
            let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
            workspace.test_install_vault_session(Arc::clone(&session));
            let slot = match case.thread {
                Some(label) => SessionSlot::thread("Default", "forge", label),
                None => SessionSlot::orchestrator("Default", "forge"),
            };
            let other = match case.thread {
                Some(_) => SessionSlot::orchestrator("Default", "forge"),
                None => SessionSlot::thread("Default", "forge", "other-seat"),
            };
            session.test_seed_item_approval(&slot, "item-1", Some("password"), "rev-1");
            session.test_seed_item_approval(&other, "item-2", None, "rev-2");
            assert!(
                session.test_has_seat_approvals(&slot),
                "precondition: the seat is cached ({})",
                case.name,
            );
            let project = match case.thread {
                Some(label) => {
                    let project = workspace
                        .list_projects()
                        .into_iter()
                        .find(|view| view.name == "forge")
                        .expect("fixture project")
                        .key;
                    if matches!(&case.op, Op::Heal) {
                        workspace
                            .record_thread_row(
                                &project,
                                label,
                                RECORDED_ID,
                                "charter",
                                None,
                                None,
                                false,
                                crate::threads::ThreadTree { is_git_repo: false, cwd: None },
                                None,
                                None,
                            )
                            .expect("seed the thread row the heal resumes");
                    } else {
                        workspace.seed_test_thread_row(&project, label);
                    }
                    Some(project)
                }
                None => None,
            };

            crash_connected_occupant(&workspace, &slot);
            assert!(session.test_has_seat_approvals(&slot), "{} ({})", case.premise, case.name);

            forge_agent::set_test_sdk_binary(Some(id_preserving_mock(dir.path())));
            let mut updates = workspace.subscribe_mirror();
            let cwd = project_dir.path().to_string_lossy().to_string();
            match case.op {
                Op::New { session_id, handoff_build } => {
                    workspace
                        .dispatch(Command::NewSession {
                            key: slot.clone(),
                            cwd,
                            launch_settings: SessionLaunchSettings::default(),
                            session_id: session_id.map(str::to_owned),
                            handoff_build,
                        })
                        .expect(case.expect);
                }
                Op::Resume => {
                    workspace
                        .dispatch(Command::ResumeSession {
                            key: slot.clone(),
                            session_id: RESUME_COMMAND_ID.to_owned(),
                            cwd,
                            launch_settings: SessionLaunchSettings::default(),
                        })
                        .expect(case.expect);
                }
                Op::Heal => {
                    let (tx, reply) = tokio::sync::oneshot::channel();
                    handle_spawn_thread(
                        &workspace,
                        project.clone().expect("a heal case seeds a project"),
                        ThreadSpawnArgs {
                            label: case.thread.expect("a heal case is a thread").to_owned(),
                            charter: "charter".to_owned(),
                            kick: None,
                            resume_kick: None,
                            interactive: false,
                            mcp_families: None,
                            cwd: None,
                            engine: None,
                        },
                        SessionSlot::orchestrator("Default", "forge"),
                        Some(RECORDED_ID),
                        false,
                        tx,
                    );
                    reply.await.expect("reply channel").expect(case.expect);
                }
            }
            await_slot_connected(&mut updates, &slot).await;

            if case.keeps {
                assert!(
                    session.test_has_seat_approvals(&slot),
                    "{} ({})",
                    case.seat_msg,
                    case.name,
                );
                assert!(
                    session.test_has_item_approval(&slot, "item-1", Some("password")),
                    "including the item entry it holds ({})",
                    case.name,
                );
            } else {
                assert!(
                    !session.test_has_seat_approvals(&slot),
                    "{} ({})",
                    case.seat_msg,
                    case.name,
                );
                assert!(
                    !session.test_has_item_approval(&slot, "item-1", Some("password")),
                    "and none of its cached item entries ({})",
                    case.name,
                );
            }
            assert!(
                session.test_has_seat_approvals(&other),
                "another seat keeps its entries ({})",
                case.name,
            );
            match case.registered {
                Registered::Fresh(msg) => assert!(
                    workspace.running_session_id_for(&slot).is_some_and(|id| id != "crash-session"),
                    "{msg} ({})",
                    case.name,
                ),
                Registered::Successor(msg) => assert_eq!(
                    workspace.running_session_id_for(&slot).as_deref(),
                    Some(SUCCESSOR_ID),
                    "{msg} ({})",
                    case.name,
                ),
                Registered::None => {}
            }
            if let Some(label) = case.thread {
                let (tx, resp_rx) = tokio::sync::oneshot::channel();
                handle_despawn_thread(
                    &workspace,
                    project.as_ref().expect("a thread case seeds a project"),
                    label,
                    false,
                    tx,
                );
                let result = resp_rx.await.expect("despawn result");
                assert!(
                    matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
                    "{}: {result:?} ({})",
                    case.despawn_msg.expect("a thread case expects a despawn"),
                    case.name,
                );
            }
            forge_agent::set_test_sdk_binary(None);
        }
    }

    /// **A crash exit the supervisor will not heal clears the seat's cached
    /// vault approvals.** With healing turned off there is no resume coming
    /// to inherit them, so the dead seat's cache goes with it, and another
    /// seat's stays.
    #[tokio::test]
    async fn a_crash_exit_with_heal_disabled_clears_cached_approvals() {
        let dir = tempdir().expect("config tempdir");
        let project_dir = tempdir().expect("project tempdir");
        write_forge_toml(dir.path(), &project_dir.path().to_string_lossy());
        let path = forge_toml_path(dir.path());
        let raw = fs::read_to_string(&path).expect("read forge.toml");
        fs::write(&path, format!("{raw}\n[sessions]\nheal = false\n"))
            .expect("write sessions section");
        let workspace =
            Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("workspace"));
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let slot = SessionSlot::orchestrator("Default", "forge");
        let other = SessionSlot::thread("Default", "forge", "other-seat");
        session.test_seed_item_approval(&slot, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        assert!(session.test_has_seat_approvals(&slot), "precondition: the seat is cached");

        crash_connected_occupant(&workspace, &slot);

        assert!(
            !session.test_has_seat_approvals(&slot),
            "a death the supervisor will not heal clears the seat's cached approvals",
        );
        assert!(
            !session.test_has_item_approval(&slot, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its cached approvals");
    }

    /// Drive a connected occupant's crash exit on `slot`: its task had
    /// connected, so `ConnectionFailed` ends it and releases the seat while
    /// leaving the seat's cached vault approvals for heal. The task owns its
    /// slot the way a live one does - pooled handle, routable command sender
    /// and an unanswered teardown signal - and carries the session id its
    /// `Connected` stamped.
    fn crash_connected_occupant(workspace: &Arc<Workspace>, slot: &SessionSlot) {
        use forge_agent::client::SpawnFailureKind;
        let mut task = connected_crash_task(workspace, slot);
        let continues = task.translate_event(forge_agent::client::AgentEvent::ConnectionFailed {
            message: "the child exited".to_owned(),
            kind: SpawnFailureKind::Unclassified,
        });
        assert!(!continues, "the connected crash ends the occupant's task");
    }

    /// A connected occupant's task on `slot`, owning the slot the way a
    /// live one does - pooled handle, routable command sender, domain and
    /// unanswered teardown signal - before its crash reaches the supervisor.
    fn connected_crash_task(
        workspace: &Arc<Workspace>,
        slot: &SessionSlot,
    ) -> crate::session_task::SessionTask {
        use forge_agent::Agent;
        let (handle, _agent_cmds) = Agent::testing_stub();
        let arc = Arc::new(handle);
        workspace.pool.lock().insert(
            slot.clone(),
            crate::workspace::PooledAgent {
                handle: Arc::clone(&arc),
                account: forge_gateway::AccountKey("test".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "crash-session".to_owned(),
            },
        );
        let domain = workspace.register_domain_session(slot.clone(), Some(Arc::clone(&arc)));
        domain.lock().session_id = Some(forge_primitives::SessionId::new("crash-session"));
        let (cmd_tx, command_rx) = tokio::sync::mpsc::unbounded_channel();
        workspace.command_senders.lock().insert(slot.clone(), cmd_tx);
        let teardown = workspace.mint_session_teardown(slot).expect("a task's teardown signal");
        crate::session_task::SessionTask {
            key: slot.clone(),
            handle: arc,
            command_rx,
            domain,
            update_tx: workspace.update_sender(),
            connected_once: true,
            workspace: Arc::downgrade(workspace),
            compaction_count: 0,
            successor: None,
            teardown_done: Some(teardown),
        }
    }

    /// Write the fixture config with a long heal backoff, so a crashed
    /// occupant's pending heal cannot fire during a test that is about what
    /// happens before the timer.
    fn write_forge_toml_with_long_heal_backoff(dir: &std::path::Path, project_path: &str) {
        write_forge_toml(dir, project_path);
        let path = forge_toml_path(dir);
        let raw = fs::read_to_string(&path).expect("read forge.toml");
        fs::write(&path, format!("{raw}\n[sessions]\nheal_backoff = [\"1h\"]\n"))
            .expect("write sessions section");
    }

    /// The mock `claude` reporting the session id the spawn named, rather
    /// than the fixture's fixed non-UUID one: the tag write validates the
    /// id, and a non-UUID would roll the thread back instead of leaving it
    /// running.
    fn id_preserving_mock(dir: &std::path::Path) -> String {
        use std::os::unix::fs::PermissionsExt as _;
        let fixture =
            concat!(env!("CARGO_MANIFEST_DIR"), "/../forge-sdk/tests/fixtures/mock_claude.sh");
        let path = dir.join("mock_claude_id.sh");
        fs::write(
            &path,
            format!(
                r#"#!/bin/sh
id=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--resume" ] || [ "$prev" = "--session-id" ]; then
    id="$arg"
  fi
  prev="$arg"
done
if [ -z "$id" ]; then id="mock-session-001"; fi
"{fixture}" "$@" | awk -v id="$id" '{{ gsub("mock-session-001", id); print; fflush() }}'
"#
            ),
        )
        .expect("write the id-preserving mock");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod the mock");
        path.to_string_lossy().into_owned()
    }

    /// **An orchestrator spawn that fails at slot resolution clears the
    /// seat's cached vault approvals** and leaves another seat's alone.
    #[tokio::test]
    async fn an_orchestrator_spawn_failing_at_slot_resolution_clears_cached_vault_approvals() {
        let (workspace, _rx) = Workspace::testing_stub();
        workspace.seed_test_project("proj-x", "/tmp/proj-x");
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let slot = SessionSlot::orchestrator("TestOrg", "proj-x");
        let other = SessionSlot::thread("TestOrg", "proj-x", "other-seat");
        session.test_seed_item_approval(&slot, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        assert!(session.test_has_seat_approvals(&slot), "precondition: the seat is cached");

        let err = handle_spawn_project(&workspace, "proj-x", SessionLaunchSettings::default())
            .expect_err("the test overlay is not in forge.toml, so slot resolution refuses");
        assert!(
            err.contains("agent spawn failed"),
            "the refusal is reported as a failed spawn: {err}",
        );
        assert!(
            !session.test_has_seat_approvals(&slot),
            "the pre-task spawn failure clears the seat's cached approvals",
        );
        assert!(
            !session.test_has_item_approval(&slot, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its cached approvals");
    }

    /// **A failed heal of a crashed orchestrator clears the seat's cached
    /// vault approvals.** The connected occupant's crash exit keeps them for
    /// heal; the heal attempt then fails before any session task exists (the
    /// boot gate is shut), and that pre-task failure clears them.
    #[tokio::test]
    async fn a_failed_heal_of_a_crashed_orchestrator_clears_cached_vault_approvals() {
        let dir = tempdir().expect("tempdir");
        write_forge_toml(dir.path(), FIXTURE_PROJECT_PATH);
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let slot = SessionSlot::orchestrator("Default", "forge");
        let other = SessionSlot::orchestrator("Default", "other");
        session.test_seed_item_approval(&slot, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        assert!(session.test_has_seat_approvals(&slot), "precondition: the seat is cached");

        crash_connected_occupant(&workspace, &slot);
        assert!(
            session.test_has_seat_approvals(&slot),
            "premise: the connected crash exit keeps the seat's cached approvals for heal",
        );
        // The dead occupant's own teardown signal can still be unanswered
        // while its task drops, after the pool entry is already gone. It no
        // longer owns the slot, so it must not fence the clear.
        let _predecessor_teardown =
            workspace.mint_session_teardown(&slot).expect("a dead task's teardown signal");

        // A shut boot gate is the cheapest pre-task heal failure: the spawn
        // refuses before get_agent_handle_at_key ever builds a session task.
        workspace.seed_test_gateway_ready(false);
        let err = handle_heal_project_spawn(&workspace, "forge", SessionLaunchSettings::default())
            .expect_err("the heal attempt fails before a session task exists");
        assert!(err.contains("boot gate is shut"), "the refusal names the gate: {err}");
        assert!(
            !session.test_has_seat_approvals(&slot),
            "the failed heal attempt clears the seat's cached approvals",
        );
        assert!(
            !session.test_has_item_approval(&slot, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its cached approvals");
    }

    /// **A thread resume/heal spawn that fails before any session task exists
    /// clears the seat's cached vault approvals**, after the connected crash
    /// exit kept them for the heal.
    #[tokio::test]
    async fn a_failed_thread_resume_spawn_clears_cached_vault_approvals() {
        let dir = tempdir().expect("tempdir");
        let project_dir = tempdir().expect("project tempdir");
        write_forge_toml(dir.path(), &project_dir.path().to_string_lossy());
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let project = workspace.list_projects().into_iter().next().expect("fixture project").key;
        let slot = SessionSlot::thread("Default", "forge", "healer");
        let other = SessionSlot::orchestrator("Default", "forge");
        session.test_seed_item_approval(&slot, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        assert!(session.test_has_seat_approvals(&slot), "precondition: the seat is cached");
        // A connected thread is a durable seat: its row is what makes the
        // crash heal-eligible rather than an ad-hoc death.
        workspace.seed_test_thread_row(&project, "healer");

        crash_connected_occupant(&workspace, &slot);
        assert!(
            session.test_has_seat_approvals(&slot),
            "premise: the crash keeps the seat's cached approvals for heal",
        );

        workspace.seed_test_gateway_ready(false);
        let (tx, reply) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            project,
            ThreadSpawnArgs {
                label: "healer".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::orchestrator("Default", "forge"),
            Some("heal-session"),
            false,
            tx,
        );
        let err = reply
            .await
            .expect("reply channel")
            .expect_err("the resume fails before a session task exists");
        assert!(err.contains("boot gate is shut"), "the refusal names the gate: {err}");
        assert!(
            !session.test_has_seat_approvals(&slot),
            "the failed resume spawn clears the seat's cached approvals",
        );
        assert!(
            !session.test_has_item_approval(&slot, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its cached approvals");
    }

    /// **A live replacement's cached vault approvals are not cleared by a
    /// failed spawn attempt on the same slot.** The guard fences the clear on
    /// a pooled handle with a running task and a routable command sender, so
    /// the replacement keeps its approvals.
    #[tokio::test]
    async fn a_live_replacement_keeps_cached_vault_approvals_when_a_spawn_fails() {
        let dir = tempdir().expect("tempdir");
        write_forge_toml(dir.path(), FIXTURE_PROJECT_PATH);
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let slot = SessionSlot::orchestrator("Default", "forge");
        session.test_seed_item_approval(&slot, "item-1", Some("password"), "rev-1");
        assert!(session.test_has_seat_approvals(&slot), "precondition: the seat is cached");

        // A live replacement owns the slot: pooled handle, unanswered teardown
        // signal, and a routable command sender.
        let (live, _live_commands) = Workspace::testing_stub_handle();
        let live = Arc::new(live);
        let _teardown = workspace.mint_session_teardown(&slot).expect("a live task's teardown");
        let (commands, _command_rx) = tokio::sync::mpsc::unbounded_channel();
        workspace.command_senders.lock().insert(slot.clone(), commands);
        workspace.pool.lock().insert(
            slot.clone(),
            crate::workspace::PooledAgent {
                handle: live,
                account: forge_gateway::AccountKey("Stargate".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "live-replacement".to_owned(),
            },
        );

        workspace.seed_test_gateway_ready(false);
        assert!(
            handle_heal_project_spawn(&workspace, "forge", SessionLaunchSettings::default())
                .is_err(),
            "the failed attempt refuses at the shut gate",
        );
        assert!(
            session.test_has_seat_approvals(&slot),
            "a live replacement owns the slot, so the failed attempt leaves its approvals alone",
        );
        assert!(
            session.test_has_item_approval(&slot, "item-1", Some("password")),
            "including the item entry it holds",
        );
    }

    /// **The warm rides the orchestrator's spawn path, not a call of its own.** A
    /// orchestrator spawned through `handle_spawn_project` asks the fleet to bring
    /// its profile up as it starts, so the first browser call does not pay
    /// the host launch.
    #[tokio::test]
    async fn a_spawned_orchestrator_warms_its_browser_through_the_spawn_path() {
        let dir = tempdir().expect("tempdir");
        write_forge_toml(dir.path(), FIXTURE_PROJECT_PATH);
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        workspace.seed_test_ready_account("Stargate");
        workspace.seed_test_gateway_ready(true);
        let (calls, mut heard) = tokio::sync::mpsc::unbounded_channel();
        workspace.install_browser_host(Arc::new(crate::browser::testing::StubHost { calls }));
        forge_agent::set_test_sdk_binary(Some(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../forge-sdk/tests/fixtures/mock_claude.sh")
                .to_owned(),
        ));

        let _ = handle_spawn_project(&workspace, "forge", SessionLaunchSettings::default());

        let (what, args) = tokio::time::timeout(std::time::Duration::from_secs(5), heard.recv())
            .await
            .expect("the spawn path hears the warm")
            .expect("the stub's channel");
        assert_eq!(what, "warm", "the spawn path is what asks the fleet");
        assert_eq!(
            args,
            serde_json::json!(SessionSlot::orchestrator("Default", "forge")),
            "the orchestrator's own seat is warmed",
        );
        forge_agent::set_test_sdk_binary(None);
    }

    /// **A despawn sweeps the browsers to the seats that remain.** The seat
    /// that went is not in the set and the project's orchestrator is, which is the
    /// whole of what the fleet needs to close exactly the down seat's tabs.
    #[tokio::test]
    async fn a_despawn_sweeps_the_browsers_to_the_remaining_seats() {
        let (workspace, _rx) = Workspace::testing_stub();
        let project = ProjectKey::new("forge");
        let dir = tempfile::tempdir().expect("a temp dir");
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("the store");
        workspace.attach_store_for_test(db);
        workspace.seed_test_project("forge", "/tmp/forge-seat-sweep-test");
        workspace.insert_live_thread(&project, fake_thread_entry("gone", "session-gone"));

        let (calls, mut heard) = tokio::sync::mpsc::unbounded_channel();
        workspace.install_browser_host(Arc::new(crate::browser::testing::StubHost { calls }));

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "gone", false, tx);
        let _ = resp_rx.await.expect("despawn result");

        // **The close's own signals come first**: the seat is ended and its
        // tabs replaced before the sweep names the seats that remain.
        let mut ended = Vec::new();
        let (what, sweep) = loop {
            let (what, args) =
                tokio::time::timeout(std::time::Duration::from_secs(5), heard.recv())
                    .await
                    .expect("the sweep is asked")
                    .expect("the channel is fed");
            if what == "sweep_sessions" {
                break (what, args);
            }
            if what == "session_ended" {
                ended.push(args);
            }
        };
        assert_eq!(what, "sweep_sessions", "the fleet is told the seats that remain");
        assert_eq!(ended.len(), 1, "the despawned seat was told ended before the sweep: {ended:?}");
        let labels: Vec<&str> = sweep["seats"]
            .as_array()
            .expect("a seat set")
            .iter()
            .filter_map(|seat| seat.get("label").and_then(serde_json::Value::as_str))
            .collect();
        assert_eq!(labels, vec!["orchestrator"], "the seat that went is not in the set");
        assert!(
            sweep["generation"].as_u64().is_some_and(|generation| generation >= 1),
            "a capture generation travels with the set, and zero is the fleet's floor: {sweep}",
        );
    }

    /// Regression: closing ONE thread must NOT cascade to the others.
    /// Before the fix, `handle_close_thread` called the cascading
    /// `release_session` AFTER `remove_latest_thread`. The cascade-
    /// detection (`in_catalog && !is_thread`) saw the orphaned
    /// session_key as an orchestrator (because it was already gone from
    /// `live_threads` by step 1) and drained every OTHER thread.
    /// The fix calls `release_session_inner` directly.
    #[tokio::test]
    async fn close_one_thread_leaves_other_threads_intact() {
        let (workspace, mut rx) = Workspace::testing_stub();
        let project = ProjectKey::new("forge");
        workspace.insert_live_thread(&project, fake_thread_entry("thread-a", "session-a"));
        workspace.insert_live_thread(&project, fake_thread_entry("thread-b", "session-b"));
        workspace.insert_live_thread(&project, fake_thread_entry("thread-c", "session-c"));
        assert_eq!(workspace.list_live_threads(&project).len(), 3);

        handle_close_thread(&workspace, &project, "thread-b");

        let remaining = workspace.list_live_threads(&project);
        assert_eq!(
            remaining.len(),
            2,
            "only the targeted thread should be removed; got {remaining:?}"
        );
        let labels: Vec<&str> = remaining.iter().map(|w| w.label.as_str()).collect();
        assert!(labels.contains(&"thread-a"), "thread-a must survive");
        assert!(labels.contains(&"thread-c"), "thread-c must survive");

        // Exactly one Removed event for thread-b.
        let mut removed_labels: Vec<String> = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            if let SessionUpdate::ThreadStatusChanged { action, status, .. } =
                std::sync::Arc::unwrap_or_clone(frame.update)
                && action == ThreadStatusAction::Removed
            {
                removed_labels.push(status.label);
            }
        }
        assert_eq!(
            removed_labels,
            vec!["thread-b".to_owned()],
            "exactly one Removed event for the closed thread; got {removed_labels:?}"
        );
    }

    /// `handle_close_thread` for an unknown label logs but does not
    /// panic and emits no events. Defensive branch when a view's
    /// click races an orchestrator-cascade or a concurrent close.
    #[tokio::test]
    async fn close_thread_unknown_label_is_noop() {
        let (workspace, mut rx) = Workspace::testing_stub();
        let project = ProjectKey::new("forge");

        handle_close_thread(&workspace, &project, "missing");

        assert!(rx.try_recv().is_err(), "no events emitted for unknown label");
    }

    fn run_git(dir: &std::path::Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .expect("spawn git");
        assert!(status.success(), "git {args:?} failed in {dir:?}");
    }

    /// `git rev-parse <rev>` in `dir`, trimmed.
    fn git_rev(dir: &std::path::Path, rev: &str) -> String {
        let out = std::process::Command::new("git")
            .args(["rev-parse", rev])
            .current_dir(dir)
            .output()
            .expect("spawn git");
        assert!(out.status.success(), "git rev-parse {rev} failed in {dir:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn branch_exists(repo: &std::path::Path, branch: &str) -> bool {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")])
            .current_dir(repo)
            .output()
            .expect("spawn git");
        match out.status.code() {
            Some(0) => true,
            Some(1) => false,
            other => panic!("git rev-parse in {repo:?} exited {other:?}, so absence is unproven"),
        }
    }

    fn fake_git_thread_entry(label: &str, key: &str) -> crate::threads::ThreadEntry {
        let mut entry = fake_thread_entry(label, key);
        entry.is_git_repo_at_spawn = true;
        entry
    }

    /// The wave asks about the ROW's tree, not the project's: a thread
    /// pointed at another repository whose own worktree is gone is
    /// skipped, even though the project's own worktree stands - a wave
    /// composing the project path sees a directory and dispatches a
    /// re-spawn that has nowhere to start.
    #[test]
    fn the_boot_wave_reads_a_cwd_rows_own_tree() {
        let (workspace, _rx) = Workspace::testing_stub();
        workspace.enable_test_dispatch_intercept();
        let db_dir = tempfile::tempdir().expect("db dir");
        workspace.install_db_for_test(
            crate::store::Db::open(&db_dir.path().join("db.redb")).expect("open db"),
        );
        let repo = tempfile::tempdir().expect("git project dir");
        run_git(repo.path(), &["init", "-q"]);
        workspace.seed_test_project("proj-x", repo.path().to_str().expect("utf8 repo path"));
        let proj_x = workspace.project_key_for_name("proj-x").expect("seeded project");
        // The project's own worktree stands.
        std::fs::create_dir_all(repo.path().join(".claude").join("worktrees").join("moved"))
            .expect("project worktree");
        // The row's own tree has none.
        let sibling = tempfile::tempdir().expect("sibling repo");
        run_git(sibling.path(), &["init", "-q"]);
        let root = std::fs::canonicalize(sibling.path()).expect("canonical sibling");
        workspace.seed_test_thread_row_at(&proj_x, "moved", &root.to_string_lossy(), true);
        // A control: a project-root thread in the same wave, so a wave
        // that skipped everything would fail this test too.
        workspace.seed_test_thread_row(&proj_x, "at-home");

        let rows = workspace.thread_rows_for_project(&proj_x);
        workspace.dispatch_thread_respawns(
            &SessionSlot::orchestrator("TestOrg", "proj-x"),
            &proj_x,
            &rows,
            false,
        );

        let spawned: Vec<String> = workspace
            .drain_test_dispatch_buffer()
            .into_iter()
            .map(|cmd| match cmd {
                Command::SpawnThread { label, .. } => label,
                other => panic!("expected SpawnThread, got {other:?}"),
            })
            .collect();
        assert!(
            !spawned.contains(&"moved".to_owned()),
            "a cwd thread whose own tree has no worktree must not be re-spawned; \
             spawned {spawned:?}",
        );
        assert!(
            spawned.contains(&"at-home".to_owned()),
            "and the project's own thread still re-spawns; spawned {spawned:?}",
        );
    }

    /// A non-git thread despawns cleanly with no worktree step (the
    /// teardown runs, nothing touches a worktree).
    #[tokio::test]
    async fn despawn_non_git_thread_tears_down_without_worktree_step() {
        let (workspace, _rx) = Workspace::testing_stub();
        let project = ProjectKey::new("forge");
        workspace.insert_live_thread(&project, fake_thread_entry("r1", "thread-1"));

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "r1", false, tx);
        let result = resp_rx.await.expect("despawn result");

        assert!(
            matches!(
                result,
                crate::protocol::DespawnResult::Despawned {
                    worktree_cleanup_warning: None,
                    branch_cleanup_warning: None,
                }
            ),
            "non-git thread despawns cleanly: {result:?}"
        );
        assert!(workspace.list_live_threads(&project).is_empty(), "thread removed");
    }

    /// A stub over a configured `proj-x` with a real store, plus the key
    /// that project resolves under and the update receiver the stub minted.
    /// The despawn fall-through needs the store: it reads and writes the
    /// thread's durable row, so a stub with no DB never reaches the arm.
    struct StoreBackedStub {
        workspace: Arc<Workspace>,
        project: ProjectKey,
        rx: tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>,
        /// Held so the store outlives the test.
        _dir: tempfile::TempDir,
    }

    fn store_backed_stub() -> StoreBackedStub {
        let (workspace, rx) = Workspace::testing_stub();
        workspace.seed_test_project("proj-x", "/tmp/proj-x");
        let dir = tempdir().expect("tempdir");
        workspace.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        let project = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
            Some("/tmp/proj-x"),
        ));
        StoreBackedStub { workspace, project, rx, _dir: dir }
    }

    /// A durable row can outlive its live thread- the tag-write rollback
    /// removes the entry without the row - and the row is then the only
    /// handle on a thread the next boot re-spawns. Despawn is the tool a
    /// orchestrator reaches for to remove a durable thread, so it must clear the
    /// row rather than report NotFound over it (#1142).
    #[tokio::test]
    async fn despawn_clears_a_stranded_row_with_no_live_thread() {
        let StoreBackedStub { workspace, project, mut rx, .. } = store_backed_stub();
        workspace
            .record_thread_row(
                &project,
                "stranded",
                "stranded-id",
                "charter",
                Some("kick"),
                None,
                false,
                crate::threads::ThreadTree { is_git_repo: false, cwd: None },
                None,
                None,
            )
            .expect("seed the row whose live thread is gone");

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "stranded", false, tx);
        let result = resp_rx.await.expect("despawn result");

        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "clearing the row is a despawn, not a NotFound over the row it just removed: \
             {result:?}",
        );
        assert!(
            workspace.thread_rows_for_project(&project).is_empty(),
            "the stranded row must not survive the despawn that reported the thread gone",
        );
        assert!(
            rx.try_recv().is_err(),
            "nothing live was torn down, so there is no Removed event to emit",
        );
    }

    /// A despawn takes the thread's durable records with it, and a
    /// stranded row's label can still own subscriptions and crons from
    /// before it was orphaned. Clearing the row alone would report a
    /// completed despawn while leaving exactly the records the live path
    /// exists to clear.
    #[tokio::test]
    async fn despawn_clears_a_stranded_threads_subscriptions_and_crons() {
        let StoreBackedStub { workspace, project, .. } = store_backed_stub();
        workspace
            .record_thread_row(
                &project,
                "stranded",
                "stranded-id",
                "c",
                None,
                None,
                false,
                crate::threads::ThreadTree { is_git_repo: false, cwd: None },
                None,
                None,
            )
            .expect("seed the stranded row");
        let sub = forge_primitives::GotifySubscription {
            id: uuid::Uuid::new_v4(),
            project: "proj-x".to_owned(),
            team_role: Some("stranded".to_owned()),
            applications: Vec::new(),
            min_priority: None,
            created_at: std::time::SystemTime::UNIX_EPOCH,
        };
        workspace.add_gotify_subscription(sub.clone(), true);
        workspace.push_cron(forge_primitives::CronEntry {
            id: forge_primitives::CronId::from("stranded-cron"),
            project_name: "proj-x".to_owned(),
            kind: forge_primitives::CronKind::Recurring("0 9 * * *".to_owned()),
            prompt: "stand-up".to_owned(),
            created_at: std::time::SystemTime::UNIX_EPOCH,
            description: None,
            last_fire: None,
            next_fire: std::time::SystemTime::UNIX_EPOCH,
            team_role: Some("stranded".to_owned()),
            wake: true,
        });

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "stranded", false, tx);
        assert!(
            matches!(
                resp_rx.await.expect("result"),
                crate::protocol::DespawnResult::Despawned { .. }
            ),
            "the row was cleared, so the despawn reports the thread gone",
        );

        assert!(
            workspace.gotify_subscriptions_for_project("proj-x").iter().all(|s| s.id != sub.id),
            "the label's subscription goes with the thread it was registered for",
        );
        assert!(
            workspace.crons_for_project("proj-x").is_empty(),
            "and so do its crons, which would otherwise keep firing for a label with no thread",
        );
    }

    /// `orchestrator` is the project orchestrator's own row, not a thread: it is the
    /// stored id an ordinary boot resumes the orchestrator from. A despawn for it
    /// finds no live thread, and the fall-through must not treat that as a
    /// stranded thread row and clear it.
    #[tokio::test]
    async fn despawn_refuses_to_clear_the_orchestrator_row() {
        let StoreBackedStub { workspace, project, mut rx, .. } = store_backed_stub();
        workspace
            .record_thread_row(
                &project,
                crate::store::sessions::ORCHESTRATOR_LABEL,
                "orchestrator-uuid",
                "the orchestrator's charter",
                None,
                None,
                false,
                crate::threads::ThreadTree { is_git_repo: false, cwd: None },
                None,
                None,
            )
            .expect("seed the orchestrator's row");

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(
            &workspace,
            &project,
            crate::store::sessions::ORCHESTRATOR_LABEL,
            false,
            tx,
        );

        assert!(
            matches!(resp_rx.await.expect("result"), crate::protocol::DespawnResult::NotFound),
            "there is no thread by that label, so the answer is NotFound",
        );
        // Read the row directly: `thread_rows_for_project` excludes the
        // orchestrator's row by design, so it cannot witness this either way.
        let stored = {
            let db = workspace.db.lock();
            crate::store::sessions::get(
                db.as_ref().expect("db"),
                "TestOrg",
                "proj-x",
                crate::store::sessions::ORCHESTRATOR_LABEL,
            )
            .expect("read")
        };
        assert!(
            stored.is_some(),
            "the orchestrator's row must survive a despawn for its label; cleared, the next boot mints a \
             fresh id and orphans the orchestrator's conversation",
        );
        assert!(rx.try_recv().is_err(), "nothing live was torn down, so no Removed event");
    }

    /// Despawning an unknown label reports NotFound and emits nothing. The
    /// store is real, so the answer comes from the fall-through's own
    /// "no row there" arm rather than from a stub that cannot reach it.
    #[tokio::test]
    async fn despawn_unknown_label_reports_not_found() {
        let StoreBackedStub { workspace, project, mut rx, .. } = store_backed_stub();
        // A sibling row, so "nothing was cleared" cannot pass because the
        // store was empty.
        workspace
            .record_thread_row(
                &project,
                "other",
                "other-id",
                "c",
                None,
                None,
                false,
                crate::threads::ThreadTree { is_git_repo: false, cwd: None },
                None,
                None,
            )
            .expect("seed a row the despawn must leave alone");

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "missing", false, tx);

        assert!(matches!(resp_rx.await.expect("result"), crate::protocol::DespawnResult::NotFound));
        assert_eq!(
            workspace.thread_rows_for_project(&project).len(),
            1,
            "and the sibling row is untouched",
        );
        assert!(rx.try_recv().is_err(), "no events for unknown label");
    }

    /// A despawn whose store cannot be read or written is not a despawn of
    /// an absent thread: reporting NotFound there sends the caller looking
    /// for a thread that may be right there, with the row still on disk.
    #[tokio::test]
    async fn despawn_reports_a_store_failure_apart_from_an_absent_label() {
        let (workspace, _rx) = Workspace::testing_stub();
        // A configured project with no store: the shape of a forge that
        // came up without its database.
        workspace.seed_test_project("proj-x", "/tmp/proj-x");
        let project = ProjectKey::new(forge_userdata::catalog::scan::project_key_for_directory(
            Some("/tmp/proj-x"),
        ));

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "stranded", false, tx);

        let result = resp_rx.await.expect("result");
        let crate::protocol::DespawnResult::Failed { reason } = result else {
            panic!("an unreadable store must not be reported as an absent row; got {result:?}");
        };
        assert!(
            reason.contains("stranded"),
            "the failure names the label it could not clear: {reason}",
        );
    }

    /// The same failure at the surface a caller actually reads: the facade
    /// must hand it back as a failed despawn, since `agents__despawn`
    /// renders `UnknownLabel` as "no live thread with label ...", which
    /// sends the orchestrator looking for a thread that is right there.
    #[tokio::test]
    async fn a_despawn_store_failure_is_not_an_unknown_label() {
        let dir = tempdir().expect("tempdir");
        write_forge_toml(dir.path(), FIXTURE_PROJECT_PATH);
        let config = crate::config::load_from_dir(dir.path()).expect("load config");
        // No db installed: the shape of a forge that came up without its
        // store, where whether a row exists cannot be answered at all.
        let (workspace, _rx) = Workspace::testing_stub_with_config(dir.path().to_owned(), config)
            .expect("stub over the fixture config");
        let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&workspace);

        let error = facade
            .despawn_thread(&SessionSlot::orchestrator("Default", "forge"), "stranded", false)
            .await
            .expect_err("a store that cannot be read is not a despawn of an absent thread");

        assert!(
            matches!(error, crate::mcp::threads::facade::ThreadDespawnError::DispatchFailed { .. }),
            "the caller must hear a failed despawn rather than an unknown label: {error:?}",
        );
    }

    /// Build a workspace whose single project points at a temp git
    /// repo, add a worktree at `<project>/.claude/worktrees/<label>`,
    /// and register a live git-thread under it. The worktree is built
    /// from the project path `list_projects` reports so the handler's
    /// `thread_tag_dir` resolves to the exact on-disk worktree (avoids
    /// the macOS /tmp symlink mismatch). Returns the pieces the test
    /// asserts on plus the tempdir guards (which must outlive the test).
    fn git_despawn_fixture(
        label: &str,
    ) -> (Arc<Workspace>, ProjectKey, std::path::PathBuf, tempfile::TempDir, tempfile::TempDir)
    {
        let repo = tempdir().expect("repo tempdir");
        run_git(repo.path(), &["init", "-q"]);
        run_git(repo.path(), &["config", "user.email", "t@example.com"]);
        run_git(repo.path(), &["config", "user.name", "Test"]);
        run_git(repo.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.path().join("README.md"), "seed").expect("write seed");
        run_git(repo.path(), &["add", "."]);
        run_git(repo.path(), &["commit", "-q", "-m", "init"]);

        let config = tempdir().expect("config tempdir");
        let repo_path_str = repo.path().to_string_lossy().replace('\\', "/");
        std::fs::write(
            forge_toml_path(config.path()),
            format!(
                "[[orgs]]\nname = \"Default\"\naccounts = [\"Stargate\"]\n\n[[orgs.projects]]\nname = \"forge\"\npath = \"{repo_path_str}\"\n\n[[accounts]]\ndisplay_name = \"Stargate\"\ntoken = \"t\"\nmodels = [\"claude-sonnet-5\"]\nprovider = \"anthropic\"\n"
            ),
        )
        .expect("write forge.toml");

        let workspace =
            Arc::new(Workspace::new_for_test(config.path().to_owned()).expect("workspace new"));
        let view = workspace.list_projects().into_iter().next().expect("one project");
        let project_key = view.key.clone();
        let project_path = view.path.clone();

        let wt = project_path.join(".claude").join("worktrees").join(label);
        std::fs::create_dir_all(wt.parent().expect("wt parent")).expect("mkdir worktrees");
        // `-b worktree-<label>` is what claude's `--worktree <label>` does;
        // without it git auto-names the branch after the directory and the
        // reap has nothing matching to find.
        run_git(
            &project_path,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &format!("worktree-{label}"),
                wt.to_str().expect("utf8 path"),
            ],
        );

        workspace.insert_live_thread(&project_key, fake_git_thread_entry(label, "thread-1"));
        (workspace, project_key, wt, repo, config)
    }

    /// The despawn fixture whose thread worktree holds an initialized
    /// submodule. The repo gains the submodule and the worktree's branch
    /// follows it, then `git submodule update --init` runs in the
    /// worktree - what a thread does - which is what leaves
    /// `<repo>/.git/worktrees/<label>/modules` behind.
    fn git_despawn_fixture_with_submodule(
        label: &str,
    ) -> (Arc<Workspace>, ProjectKey, std::path::PathBuf, tempfile::TempDir, tempfile::TempDir)
    {
        let (workspace, project_key, wt, repo, config) = git_despawn_fixture(label);
        let source = tempdir().expect("submodule source tempdir");
        run_git(source.path(), &["init", "-q"]);
        run_git(source.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(source.path().join("sub.txt"), "submodule seed").expect("write seed");
        run_git(source.path(), &["add", "."]);
        run_git(
            source.path(),
            &[
                "-c",
                "user.email=t@example.com",
                "-c",
                "user.name=Test",
                "commit",
                "-q",
                "-m",
                "sub",
            ],
        );
        run_git(
            repo.path(),
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                source.path().to_str().expect("utf8 path"),
                "contracts/sub",
            ],
        );
        run_git(repo.path(), &["commit", "-q", "-m", "add submodule"]);
        // The worktree is cut from the pre-submodule commit, so its branch
        // has to take the repo's HEAD before the submodule exists to init.
        run_git(&wt, &["reset", "--hard", &git_rev(repo.path(), "HEAD")]);
        run_git(&wt, &["-c", "protocol.file.allow=always", "submodule", "update", "--init"]);
        (workspace, project_key, wt, repo, config)
    }

    /// The shape `git worktree remove` refuses however clean the worktree
    /// is: a thread that ran `git submodule update --init` in its own
    /// worktree, whose directory the despawn must still remove. Left
    /// unfixed, git's refusal reads as a disk-state failure and the
    /// maintainer gets a toast about a worktree that is in fact clean.
    #[tokio::test]
    async fn despawn_removes_a_clean_worktree_holding_initialized_submodules() {
        let (workspace, project_key, wt, repo, _config) =
            git_despawn_fixture_with_submodule("reviewer");
        // Fixture precondition, and the reason the test exists: git will
        // not remove this worktree unforced. Asserted rather than assumed
        // so a git that stops refusing fails here instead of quietly
        // passing without exercising the fix.
        assert!(
            repo.path().join(".git").join("worktrees").join("reviewer").join("modules").is_dir(),
            "fixture precondition: the worktree's gitdir holds the submodule's modules dir",
        );
        let refused = std::process::Command::new("git")
            .args(["worktree", "remove", wt.to_str().expect("utf8 path")])
            .current_dir(wt.parent().expect("wt parent"))
            .output()
            .expect("spawn git");
        assert!(
            !refused.status.success(),
            "fixture precondition: git refuses this worktree unforced"
        );
        assert!(wt.exists(), "and the refusal leaves it on disk");

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", false, tx);
        let result = resp_rx.await.expect("result");

        assert!(
            matches!(
                result,
                crate::protocol::DespawnResult::Despawned {
                    worktree_cleanup_warning: None,
                    branch_cleanup_warning: None,
                }
            ),
            "a clean worktree git refuses by shape despawns without the caller forcing: {result:?}"
        );
        assert!(!wt.exists(), "the worktree is removed, not orphaned");
        assert!(
            !branch_exists(repo.path(), "worktree-reviewer"),
            "the branch behind it is reaped as usual"
        );
    }

    /// The despawn leftover: `git worktree remove` failed on the delete
    /// stage - a build still writing into `target/` while the removal
    /// walked the tree, which git reports as "Directory not empty" - and
    /// because it deregisters the path before that walk, the directory
    /// survives with no registration. Every later `git worktree remove`
    /// refuses it as "not a working tree", and the despawn's clean
    /// re-check cannot run at all, so before the fallback this left the
    /// directory behind for good.
    ///
    /// The race itself is not reproducible on demand, so the test drives
    /// the state it leaves: the deregistered directory, with the build
    /// tree still in it. The despawn is forced because a deregistered
    /// tree cannot be read by git, which blocks an unforced despawn by
    /// design - in the field the check passed a moment earlier, while the
    /// removal was still racing the build.
    #[tokio::test]
    async fn despawn_removes_a_deregistered_leftover_directory_that_git_refuses() {
        let (workspace, project_key, wt, repo, _config) = git_despawn_fixture("leftover");
        let target = wt.join("target").join("debug");
        std::fs::create_dir_all(&target).expect("target dir");
        std::fs::write(target.join("obj.o"), "x").expect("object file");
        // Deregister without deleting the directory: exactly what the
        // failed delete above leaves.
        std::fs::remove_dir_all(repo.path().join(".git").join("worktrees").join("leftover"))
            .expect("deregister the worktree");
        // Fixture precondition, asserted rather than assumed so a git that
        // stops refusing fails here instead of passing without exercising
        // the fallback.
        let refused = std::process::Command::new("git")
            .args(["worktree", "remove", "--force", wt.to_str().expect("utf8 path")])
            .current_dir(wt.parent().expect("wt parent"))
            .output()
            .expect("spawn git");
        assert!(
            !refused.status.success(),
            "fixture precondition: git refuses the deregistered leftover outright"
        );
        assert!(wt.exists(), "and the refusal leaves it on disk");

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "leftover", true, tx);
        let result = resp_rx.await.expect("result");

        assert!(
            matches!(
                result,
                crate::protocol::DespawnResult::Despawned {
                    worktree_cleanup_warning: None,
                    branch_cleanup_warning: None,
                }
            ),
            "the leftover directory is removed, so the despawn carries no warning: {result:?}"
        );
        assert!(!wt.exists(), "the leftover directory is gone, not orphaned");
        assert!(
            !branch_exists(repo.path(), "worktree-leftover"),
            "the branch behind it is reaped as usual"
        );
    }

    /// The leftover fallback anchors on the THREAD's own tree: a
    /// deregistered worktree under a sibling repository is removed from
    /// there, where a fallback composing the project's path would refuse
    /// the directory (it is not under the project's worktrees root) and
    /// leave it behind with a warning - the outcome the fallback exists
    /// to prevent.
    #[tokio::test]
    async fn despawn_removes_a_cwd_threads_deregistered_leftover() {
        let (workspace, project_key, _project_wt, _repo, _config) =
            git_despawn_fixture("traveller");
        let dir = tempfile::tempdir().expect("store dir");
        workspace.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        // The thread's own tree, with the worktree claude would fork.
        let sibling = tempfile::tempdir().expect("sibling repo");
        run_git(sibling.path(), &["init", "-q"]);
        run_git(sibling.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(sibling.path().join("README.md"), "seed").expect("write seed");
        run_git(sibling.path(), &["add", "."]);
        run_git(
            sibling.path(),
            &[
                "-c",
                "user.email=t@example.com",
                "-c",
                "user.name=Test",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        let root = std::fs::canonicalize(sibling.path()).expect("canonical sibling");
        let wt = root.join(".claude").join("worktrees").join("traveller");
        std::fs::create_dir_all(wt.parent().expect("wt parent")).expect("mkdir worktrees");
        run_git(
            &root,
            &["worktree", "add", "-q", "-b", "worktree-traveller", wt.to_str().expect("utf8")],
        );
        // The state a failed delete leaves: deregistered, directory on
        // disk. Asserted rather than assumed, so a git that stops
        // refusing fails here instead of passing without the fallback.
        std::fs::remove_dir_all(root.join(".git").join("worktrees").join("traveller"))
            .expect("deregister the worktree");
        let refused = std::process::Command::new("git")
            .args(["worktree", "remove", "--force", wt.to_str().expect("utf8 path")])
            .current_dir(wt.parent().expect("wt parent"))
            .output()
            .expect("spawn git");
        assert!(
            !refused.status.success(),
            "fixture precondition: git refuses the deregistered leftover outright"
        );
        assert!(wt.exists(), "and the refusal leaves it on disk");

        // The row and the live entry both name the sibling tree.
        workspace.seed_test_thread_row_at(&project_key, "traveller", &root.to_string_lossy(), true);
        workspace.remove_latest_thread(&project_key, "traveller");
        let mut entry = fake_git_thread_entry("traveller", "thread-1");
        entry.cwd = Some(root.clone());
        workspace.insert_live_thread(&project_key, entry);

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "traveller", true, tx);
        let result = resp_rx.await.expect("result");

        assert!(
            matches!(
                result,
                crate::protocol::DespawnResult::Despawned { worktree_cleanup_warning: None, .. }
            ),
            "the leftover is removed from the thread's own tree: {result:?}"
        );
        assert!(!wt.exists(), "the leftover directory is gone, not orphaned");
    }

    /// A despawn hands back with the worktree still on disk: its cleanup
    /// runs off the caller, and the removal happens behind it.
    ///
    /// The #1633 shape. The cleanup used to run inline in the caller's
    /// task, so a whole `git worktree remove` - minutes for a thread's
    /// build tree - sat on a runtime worker, and every timer in the
    /// process, the socket's frame delivery above all, stopped for the
    /// removal's entire duration.
    ///
    /// **The assertion is an ordering, not a clock, but it is not free of
    /// scheduling.** The gap it measures is the removal below - ~130ms for
    /// the 3,000 files here - against the caller's return, which is
    /// microseconds of its own work; the window it cannot close is a
    /// machine that deschedules THIS thread for longer than the whole
    /// removal, and the file count below is what keeps that window small.
    #[tokio::test]
    async fn a_despawn_hands_back_before_the_worktree_is_gone() {
        let (workspace, project_key, wt, _repo, _config) = git_despawn_fixture("slow");
        let target = wt.join("target").join("debug");
        std::fs::create_dir_all(&target).expect("target dir");
        for i in 0..3_000 {
            std::fs::write(target.join(format!("obj{i}.o")), b"x").expect("filler");
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "slow", true, tx);
        assert!(
            wt.exists(),
            "the despawn ran its cleanup on the caller: the worktree is already gone by the \
             time it hands back",
        );
        let result = rx.await.expect("the cleanup answers");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "the cleanup still runs to completion behind the caller: {result:?}"
        );
        assert!(!wt.exists(), "and it still removes the worktree");
    }

    /// The despawn's dirty probe runs off the runtime's worker. `git status`
    /// walks the tracked tree, so on a big repository it can hold a thread -
    /// and the frames it serves - for a beat.
    ///
    /// The probe is slowed deterministically through git's own fsmonitor hook,
    /// which waits for a RUNTIME task to release it and records whether that
    /// happened. The despawn and that task share the single thread below, so
    /// an inline probe starves the task and the hook records the timeout; a
    /// probe handed off to another thread lets it run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_despawn_probes_the_worktree_off_the_runtime() {
        use std::os::unix::fs::PermissionsExt as _;

        let (workspace, project_key, wt, _repo, _config) = git_despawn_fixture("probe");
        let dir = tempdir().expect("hook tempdir");
        let started = dir.path().join("probe-started");
        let release = dir.path().join("probe-release");
        let released = dir.path().join("probe-released");
        let hook = dir.path().join("fsmonitor.sh");
        // Bounded so the inline shape fails by verdict rather than by hanging
        // the machine's test run; the release arrives in milliseconds. The
        // trailing NUL-separated `/` is the hook's "all files changed" answer,
        // which leaves the probe's full scan - and so its verdict - untouched.
        fs::write(
            &hook,
            format!(
                "#!/bin/sh\n: > {started}\ni=0\n\
                 while [ ! -e {release} ] && [ $i -lt 100 ]; do sleep 0.01; i=$((i+1)); done\n\
                 [ -e {release} ] && : > {released}\n\
                 printf 'forge-probe\\0/\\0'\n",
                started = started.display(),
                release = release.display(),
                released = released.display(),
            ),
        )
        .expect("write the fsmonitor hook");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("+x");
        run_git(&wt, &["config", "core.fsmonitor", hook.to_str().expect("utf8 hook")]);

        // The task the hook waits on. It shares the single thread with the
        // despawn, so only a probe that does not hold the thread lets it run.
        let (task_started, task_release) = (started.clone(), release.clone());
        tokio::spawn(async move {
            while !task_started.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            fs::write(&task_release, b"go").expect("release the probe");
        });

        let (tx, rx) = tokio::sync::oneshot::channel();
        let despawn = tokio::spawn(async move {
            handle_despawn_thread(&workspace, &project_key, "probe", false, tx);
        });
        despawn.await.expect("the despawn task ran");
        assert!(started.exists(), "fixture precondition: git ran the fsmonitor hook");
        assert!(
            released.exists(),
            "the probe held the runtime: the task that releases its hook never ran",
        );

        let result = rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "the verdict is still clean and the despawn still lands: {result:?}",
        );
        assert!(!wt.exists(), "and the worktree is still removed");
    }

    /// A despawn's cleanup reserves its label: a spawn offered the same
    /// label while the worktree is mid-removal is refused by name, and the
    /// label frees again once the cleanup finishes.
    ///
    /// The window this closes is minutes long for a thread's build tree.
    /// Teardown frees the label the instant it removes the entry, while the
    /// removal it hands off is still deleting the directory a spawn
    /// admitted in that window would be handed (and the spawn path's own
    /// guards treat the surviving worktree as reusable).
    #[tokio::test]
    async fn a_despawn_reserves_its_label_until_the_cleanup_finishes() {
        let (workspace, project_key, wt, _repo, _config) = git_despawn_fixture("reserved");
        let target = wt.join("target").join("debug");
        std::fs::create_dir_all(&target).expect("target dir");
        for i in 0..3_000 {
            std::fs::write(target.join(format!("obj{i}.o")), b"x").expect("filler");
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reserved", true, tx);
        assert!(
            workspace.despawn_cleanup_pending(&project_key, "reserved"),
            "the label is reserved from the handoff, before the cleanup ends",
        );

        let (spawn_tx, spawn_rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            project_key.clone(),
            ThreadSpawnArgs {
                label: "reserved".to_owned(),
                charter: "c".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::orchestrator("Default", "forge"),
            None,
            false,
            spawn_tx,
        );
        let refusal = spawn_rx.await.expect("the spawn answers").expect_err("refused");
        assert!(
            refusal.contains("still cleaning up"),
            "the refusal names the cleanup rather than racing it: {refusal}",
        );
        assert!(
            wt.exists(),
            "and the refusal came before anything touched the worktree being removed",
        );

        let result = rx.await.expect("the cleanup answers");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "the cleanup still runs to completion: {result:?}",
        );
        assert!(
            !workspace.despawn_cleanup_pending(&project_key, "reserved"),
            "and the label frees when the cleanup ends",
        );
    }

    /// A resume for a label whose despawn cleanup is still running is
    /// refused before anything mints a worktree.
    ///
    /// Most of the cleanup is spent in exactly the state
    /// `ensure_worker_worktree` will act on: the directory gone while git
    /// still holds the registration. Minting there re-attaches the branch
    /// the cleanup is about to reap, and the reap then reports a branch it
    /// could not delete for a reason this spawn made. The facade refuses on
    /// the mark, so the ensure never runs; without that refusal this call
    /// comes back as a worktree-creation failure instead of naming the
    /// cleanup.
    #[tokio::test]
    async fn a_resume_is_refused_before_it_mints_a_worktree_for_a_pending_cleanup() {
        let (workspace, project_key, wt, _repo, _config) = git_despawn_fixture("resumed");
        std::fs::remove_dir_all(&wt).expect("clear the worktree directory");
        let held = workspace.mark_despawn_cleanup_pending(&project_key, "resumed");
        let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(&workspace);
        let refusal = facade
            .spawn_thread(
                &SessionSlot::orchestrator("Default", "forge"),
                "resumed".to_owned(),
                "c".to_owned(),
                None,
                None,
                false,
                true,
                None,
                None,
                None,
            )
            .await
            .expect_err("a spawn for a label mid-cleanup is refused");
        let crate::mcp::threads::facade::ThreadSpawnError::DispatchFailed { message } = refusal
        else {
            panic!("the refusal names the cleanup, not a worktree failure: {refusal:?}");
        };
        assert!(message.contains("still cleaning up"), "{message}");
        drop(held);
    }

    /// **A second cleanup mark for one label does not shadow the first.**
    /// Two concurrent despawns of one label share the key; dropping the
    /// second's guard must leave the label reserved until the first's
    /// cleanup also finishes.
    #[test]
    fn two_cleanup_marks_for_one_label_hold_it_until_both_drop() {
        let (workspace, _rx) = Workspace::testing_stub();
        let project_key = ProjectKey::new("forge");
        let first = workspace.mark_despawn_cleanup_pending(&project_key, "shared");
        let second = workspace.mark_despawn_cleanup_pending(&project_key, "shared");
        assert!(
            workspace.despawn_cleanup_pending(&project_key, "shared"),
            "the label is reserved while both cleanups run",
        );
        drop(second);
        assert!(
            workspace.despawn_cleanup_pending(&project_key, "shared"),
            "the first cleanup still holds the label after the second guard drops",
        );
        drop(first);
        assert!(
            !workspace.despawn_cleanup_pending(&project_key, "shared"),
            "and the label frees once the first cleanup also drops",
        );
    }

    /// A despawn refused by a refused-spawn rollback's discard claim gets
    /// the transient retry reason, not the shared-worktree conflict, and
    /// leaves the tree the rollback is removing alone.
    #[tokio::test]
    async fn a_despawn_reports_a_transient_discard_claim_as_a_retry() {
        let (workspace, project_key, wt, _repo, _config) = git_despawn_fixture("shared");
        let guard = workspace
            .claim_worktree(&wt, &project_key, "shared", crate::workspace::WorktreeOp::Spawn)
            .expect("the rollback claims the tree");
        assert!(
            workspace.begin_worktree_discard(Some(&guard), &project_key, "shared"),
            "precondition: the spawn claim turns into the discard claim",
        );

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "shared", false, tx);
        let result = rx.await.expect("the despawn answers");
        let crate::protocol::DespawnResult::Failed { reason } = result else {
            panic!("the discard claim refuses the despawn: {result:?}");
        };
        assert!(
            reason.contains("is being removed after a refused spawn"),
            "the refusal names the rollback: {reason}",
        );
        assert!(reason.contains("retry once the rollback finishes"), "and the retry: {reason}");
        assert!(!reason.contains("remove it by hand"), "not the permanent suffix: {reason}");
        assert!(wt.exists(), "the tree the rollback is removing is untouched");
        drop(guard);
    }

    /// A git thread with a clean worktree despawns AND removes the
    /// worktree AND reaps the `worktree-<label>` branch behind it.
    #[tokio::test]
    async fn despawn_git_thread_removes_clean_worktree() {
        let (workspace, project_key, wt, repo, _config) = git_despawn_fixture("reviewer");
        assert!(wt.exists(), "worktree exists before despawn");
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", false, tx);
        let result = rx.await.expect("result");
        assert!(
            matches!(
                result,
                crate::protocol::DespawnResult::Despawned {
                    worktree_cleanup_warning: None,
                    branch_cleanup_warning: None,
                }
            ),
            "clean git worktree despawns + removes: {result:?}"
        );
        assert!(workspace.list_live_threads(&project_key).is_empty(), "thread removed");
        assert!(!wt.exists(), "clean worktree removed");
        assert!(
            !branch_exists(repo.path(), "worktree-reviewer"),
            "the worktree branch is reaped, not left behind"
        );
        let record = std::fs::read_to_string(repo.path().join(".git").join("forge-worktrees"))
            .expect("the despawn recorded the removal");
        assert!(
            record.lines().any(|line| {
                line.starts_with("cleared\treviewer\t")
                    && line.contains(".claude/worktrees/reviewer")
            }),
            "the removal is admitted before git runs and cleared after it: {record}",
        );
    }

    /// The git fixture with its live entry gone and a durable row left
    /// behind: the shape the tag-write rollback leaves, and the one a
    /// despawn has to reach without a live thread to ask.
    fn stranded_git_despawn_fixture(
        label: &str,
    ) -> (Arc<Workspace>, ProjectKey, std::path::PathBuf, tempfile::TempDir, tempfile::TempDir)
    {
        let (workspace, project_key, wt, repo, config) = git_despawn_fixture(label);
        workspace.remove_latest_thread(&project_key, label);
        workspace
            .record_thread_row(
                &project_key,
                label,
                "stranded-id",
                "c",
                Some("kick"),
                None,
                false,
                // The row is what says this thread runs in a worktree, so
                // it is what the despawn has to read the gitness from.
                crate::threads::ThreadTree { is_git_repo: true, cwd: None },
                None,
                None,
            )
            .expect("seed the row that outlived its thread");
        (workspace, project_key, wt, repo, config)
    }

    /// A stranded git thread is still a thread the tool must clean up
    /// after: the row carries the gitness, so the despawn removes the
    /// worktree and reaps the branch with no live entry to ask. Skipped,
    /// the worktree is orphaned once the row is gone - nothing is left
    /// for a later despawn to resolve it from.
    #[tokio::test]
    async fn despawn_clears_a_stranded_git_threads_worktree() {
        let (workspace, project_key, wt, repo, _config) = stranded_git_despawn_fixture("reviewer");
        assert!(wt.exists(), "the worktree exists before the despawn");

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", false, tx);
        let result = resp_rx.await.expect("result");

        assert!(
            matches!(
                result,
                crate::protocol::DespawnResult::Despawned {
                    worktree_cleanup_warning: None,
                    branch_cleanup_warning: None,
                }
            ),
            "a stranded thread's clean worktree is removed like any other: {result:?}"
        );
        assert!(!wt.exists(), "the stranded worktree is removed, not orphaned");
        assert!(
            !branch_exists(repo.path(), "worktree-reviewer"),
            "and the branch behind it is reaped"
        );
        assert!(
            workspace.thread_rows_for_project(&project_key).is_empty(),
            "with the row it was resolved from",
        );
    }

    /// A row written before gitness was probed and recorded carries none
    /// until its thread's first spawn fills it in, and that is a thread
    /// with no known worktree rather than no thread. Reading "no gitness"
    /// as "no row" leaves exactly the class of stranded row #1142 exists to
    /// clear.
    #[tokio::test]
    async fn despawn_reaches_a_row_that_records_no_gitness() {
        let StoreBackedStub { workspace, project, mut rx, .. } = store_backed_stub();
        {
            let db = workspace.db.lock();
            crate::store::sessions::put(
                db.as_ref().expect("db"),
                &crate::store::sessions::SessionRecord {
                    org: "TestOrg".to_owned(),
                    project: "proj-x".to_owned(),
                    label: "migrated".to_owned(),
                    session_id: None,
                    charter: Some("c".to_owned()),
                    kick: None,
                    resume_kick: None,
                    interactive: None,
                    seat_state: None,
                    // A row written before gitness was probed and recorded.
                    is_git_repo: None,
                    mcp_families: None,
                    cwd: None,
                    engine: None,
                },
            )
            .expect("seed a row with no recorded gitness");
        }

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "migrated", false, tx);

        assert!(
            matches!(
                resp_rx.await.expect("result"),
                crate::protocol::DespawnResult::Despawned { .. }
            ),
            "a row with no recorded gitness is a thread the despawn must reach",
        );
        assert!(
            workspace.thread_rows_for_project(&project).is_empty(),
            "and it is cleared like any other",
        );
        assert!(rx.try_recv().is_err(), "nothing live was torn down");
    }

    /// A stranded row whose worktree is already gone is the shape the boot
    /// wave skips, so the despawn has nothing to remove and must not report
    /// a removal failure over it. It also has nothing to protect, so it
    /// runs without `force`: the dirty probe cannot read a directory that
    /// is not there, and blocking on that would refuse a despawn over work
    /// no worktree can hold. The live shape reports git's failure for the
    /// same state, which `despawn_reports_removed_when_the_worktree_is_
    /// already_off_disk` pins.
    #[tokio::test]
    async fn a_stranded_row_whose_worktree_is_gone_despawns_without_force() {
        let (workspace, project_key, wt, repo, _config) = stranded_git_despawn_fixture("reviewer");
        run_git(repo.path(), &["worktree", "remove", wt.to_str().expect("utf8 path")]);
        assert!(!wt.exists(), "nothing on disk before the despawn");
        workspace.upsert_review_thread("forge", "worktree-reviewer", review_thread("a"));

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", false, tx);
        let result = resp_rx.await.expect("result");

        assert!(
            matches!(
                result,
                crate::protocol::DespawnResult::Despawned {
                    worktree_cleanup_warning: None,
                    branch_cleanup_warning: None,
                }
            ),
            "a worktree that was never there is not a cleanup failure: {result:?}"
        );
        assert!(
            workspace.thread_rows_for_project(&project_key).is_empty(),
            "and the row still goes, which is the whole point of the call",
        );
        assert!(
            !branch_exists(repo.path(), "worktree-reviewer"),
            "the branch outlives the worktree - `git worktree remove` never deletes one - so a \
             worktree that is already gone is still a branch to reap, and with the directory gone \
             it is not checked out",
        );
        assert!(
            workspace.load_review_threads("forge", "worktree-reviewer").expect("load").is_empty(),
            "the gone worktree's review state for its conventional branch is cleaned up too",
        );
        let record = std::fs::read_to_string(repo.path().join(".git").join("forge-worktrees"))
            .expect("the despawn recorded the gone worktree");
        assert!(
            record.lines().any(|line| {
                line.starts_with("cleared\treviewer\t")
                    && line.contains(".claude/worktrees/reviewer")
            }),
            "the already-gone arm retracts any admission rather than leaving one to outlive it: \
             {record}",
        );
    }

    /// A dirty stranded worktree blocks before anything is cleared, the
    /// same way a live one does: the row survives, so a later despawn (or
    /// `force`) still has the thread to act on.
    #[tokio::test]
    async fn a_dirty_stranded_worktree_blocks_before_the_row_goes() {
        let (workspace, project_key, wt, _repo, _config) = stranded_git_despawn_fixture("reviewer");
        std::fs::write(wt.join("uncommitted.txt"), "work in progress").expect("dirty the worktree");

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", false, tx);

        assert!(
            matches!(
                resp_rx.await.expect("result"),
                crate::protocol::DespawnResult::Blocked { .. }
            ),
            "a dirty worktree blocks the despawn",
        );
        assert!(wt.exists(), "and the worktree is left alone");
        assert_eq!(
            workspace.thread_rows_for_project(&project_key).len(),
            1,
            "a blocked despawn clears nothing, so the row it would have taken is still there",
        );
    }

    /// The `x` button tears the seat down and leaves the worktree on disk:
    /// removing the tree is the despawn's job, not the close's.
    #[tokio::test]
    async fn close_thread_leaves_the_worktree_on_disk() {
        let (workspace, project_key, wt, _repo, _config) = git_despawn_fixture("reviewer");

        handle_close_thread(&workspace, &project_key, "reviewer");

        assert!(wt.exists(), "the x button does not touch the worktree");
    }

    /// A closed label's superseded tombstone cannot come back: the close
    /// retires the spawn's record with the entry, so a late tag rollback
    /// for the spawn it tore down restores nothing into the empty registry.
    #[tokio::test]
    async fn a_closed_spawns_late_tag_rollback_restores_no_tombstone() {
        let (workspace, _rx) = Workspace::testing_stub();
        workspace.seed_test_project("forge", "/tmp/close-then-tag-rollback");
        let project = workspace.project_key_for_name("forge").expect("seeded project");
        let slot = SessionSlot::thread("TestOrg", "forge", "reviewer");

        let mut failed = fake_thread_entry("reviewer", "reviewer");
        failed.slot = slot.clone();
        failed.status = forge_primitives::ThreadLiveness::Failed;
        failed.diagnostic = Some("earlier spawn failed".to_owned());
        failed.session_id = Some(forge_primitives::SessionId::new("earlier-session"));
        workspace.insert_live_thread(&project, failed);

        let mut fresh = fake_thread_entry("reviewer", "reviewer");
        fresh.slot = slot.clone();
        fresh.session_id = Some(forge_primitives::SessionId::new("not-a-uuid"));
        fresh.status = forge_primitives::ThreadLiveness::Spawning;
        fresh.needs_tag = true;
        let spawn_nonce = fresh.spawn_nonce;
        workspace
            .insert_live_thread_if_label_absent(&project, fresh, None)
            .expect("the Failed tombstone does not hold the label");

        handle_close_thread(&workspace, &project, "reviewer");
        assert!(workspace.list_live_threads(&project).is_empty(), "the close removed the entry");
        assert!(
            workspace.take_superseded_tombstones(&slot, spawn_nonce).is_empty(),
            "the close retired the spawn's tombstone record",
        );

        // A stub pooled handle makes the tag task's trailing release
        // observable, so the assertion below runs after the rollback arm.
        let (handle, _commands) = Workspace::testing_stub_handle();
        let handle = Arc::new(handle);
        workspace.pool.lock().insert(
            slot.clone(),
            crate::workspace::PooledAgent {
                handle: Arc::clone(&handle),
                account: forge_gateway::AccountKey("Stargate".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "pooled-session".to_owned(),
            },
        );
        let cfg = tempdir().expect("cfg");
        let cwd = tempdir().expect("cwd");
        workspace.apply_thread_tag_or_rollback_with_config_dir(
            &slot,
            "not-a-uuid",
            spawn_nonce,
            &project,
            "reviewer",
            &cwd.path().to_string_lossy(),
            false,
            crate::workspace::ThreadTagFacts { needs_tag: true, minted_row: false },
            cfg.path(),
            Some(handle),
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while workspace.pool.lock().contains_key(&slot) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the tag rollback arm releases the session");
        assert!(
            workspace.list_live_threads(&project).is_empty(),
            "a closed spawn's late tag rollback restores no superseded tombstone",
        );
    }

    /// Closing a Failed entry retires the spawn's superseded tombstone
    /// record in the same critical section that removes the entry.
    #[tokio::test]
    async fn closing_a_failed_entry_retires_its_tombstone_record() {
        let (workspace, _rx) = Workspace::testing_stub();
        workspace.seed_test_project("forge", "/tmp/close-failed-retires-record");
        let project = workspace.project_key_for_name("forge").expect("seeded project");
        let slot = SessionSlot::thread("TestOrg", "forge", "reviewer");
        let mut failed = fake_thread_entry("reviewer", "reviewer");
        failed.slot = slot.clone();
        failed.status = forge_primitives::ThreadLiveness::Failed;
        failed.diagnostic = Some("earlier spawn failed".to_owned());
        workspace.insert_live_thread(&project, failed);
        let mut current = fake_thread_entry("reviewer", "reviewer");
        current.slot = slot.clone();
        current.status = forge_primitives::ThreadLiveness::Failed;
        current.diagnostic = Some("current spawn failed".to_owned());
        let spawn_nonce = current.spawn_nonce;
        let superseded = workspace
            .insert_live_thread_if_label_absent(&project, current, None)
            .expect("admitted over the Failed tombstone");
        assert_eq!(superseded.len(), 1, "precondition: the spawn superseded a Failed tombstone");

        handle_close_thread(&workspace, &project, "reviewer");

        assert!(workspace.list_live_threads(&project).is_empty(), "the Failed entry is dismissed");
        assert!(
            workspace.take_superseded_tombstones(&slot, spawn_nonce).is_empty(),
            "the dismiss retired the spawn's tombstone record",
        );
    }

    /// A despawn whose removal FAILED leaves something on disk, and the
    /// result carries the warning that says so. The leftovers the fallback
    /// may delete are removed (see the deregistered-leftover test above),
    /// so the shape that still fails is one the fallback must refuse: a
    /// symlink at the worktree path. Deleting through it would hit whatever
    /// directory it points at, so the fallback refuses, git's own refusal
    /// stands, and the toast says the removal failed.
    #[tokio::test]
    async fn despawn_reports_a_failed_removal_apart_from_a_successful_one() {
        let (workspace, project_key, wt, repo, _config) = git_despawn_fixture("reviewer");
        let elsewhere = wt.parent().expect("wt parent").join("precious");
        std::fs::create_dir_all(&elsewhere).expect("precious dir");
        std::fs::write(elsewhere.join("keep.txt"), "keep").expect("keep file");
        // Deregister and replace the directory with a symlink to it. The
        // deregistration is why the despawn needs `force`: an unreadable
        // tree blocks the unforced path by design.
        std::fs::remove_dir_all(repo.path().join(".git").join("worktrees").join("reviewer"))
            .expect("deregister the worktree");
        std::fs::remove_dir_all(&wt).expect("clear the worktree dir");
        std::os::unix::fs::symlink(&elsewhere, &wt).expect("symlink at the worktree path");

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", true, tx);
        let result = resp_rx.await.expect("result");

        assert!(
            matches!(
                result,
                crate::protocol::DespawnResult::Despawned { worktree_cleanup_warning: Some(_), .. }
            ),
            "the removal failed: {result:?}"
        );
        assert!(
            elsewhere.join("keep.txt").exists(),
            "the fallback refused the symlink instead of deleting through it"
        );
    }

    /// A worktree already gone from disk still reports git's own failure to
    /// the caller: the probe answers what is on disk, and nothing pretends
    /// the removal succeeded.
    #[tokio::test]
    async fn despawn_reports_a_warning_when_the_worktree_is_already_off_disk() {
        let (workspace, project_key, wt, repo, _config) = git_despawn_fixture("reviewer");
        run_git(repo.path(), &["worktree", "remove", wt.to_str().expect("utf8 path")]);
        assert!(!wt.exists(), "nothing on disk before the despawn");

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", true, tx);
        let result = resp_rx.await.expect("result");

        assert!(
            matches!(
                result,
                crate::protocol::DespawnResult::Despawned { worktree_cleanup_warning: Some(_), .. }
            ),
            "git still reports its own failure to the caller: {result:?}"
        );
    }

    /// A live thread whose worktree vanished is the anomalous shape, so
    /// the missing directory does not exempt it from the dirty probe: an
    /// unforced despawn blocks on the unreadable worktree, and `force`
    /// still despawns it.
    #[tokio::test]
    async fn a_live_thread_whose_worktree_is_gone_still_takes_the_dirty_probe() {
        let (workspace, project_key, wt, repo, _config) = git_despawn_fixture("reviewer");
        run_git(repo.path(), &["worktree", "remove", wt.to_str().expect("utf8 path")]);
        assert!(!wt.exists(), "fixture precondition: the worktree is gone");

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", false, tx);
        let result = resp_rx.await.expect("result");
        let crate::protocol::DespawnResult::Blocked { reason } = result else {
            panic!("a live thread with a missing worktree blocks without force: {result:?}");
        };
        assert!(
            reason.contains("could not determine the worktree's git status"),
            "the dirty probe's verdict on the unreadable tree: {reason}"
        );
        assert_eq!(workspace.list_live_threads(&project_key).len(), 1, "the entry stays");

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", true, tx);
        let result = resp_rx.await.expect("result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "force despawns: {result:?}"
        );
        assert!(workspace.list_live_threads(&project_key).is_empty(), "the entry is gone");
    }

    /// The sync spawn rollback rolls the live entry back and releases
    /// whatever was parked for its slot. The `ghost` project is advertised
    /// by the `list_projects` overlay but absent from `config.projects`,
    /// which is what fails the agent-handle lookup without spawning a
    /// subprocess.
    #[tokio::test]
    async fn spawn_rollback_releases_a_parked_block() {
        let config = tempdir().expect("config tempdir");
        write_forge_toml(config.path(), FIXTURE_PROJECT_PATH);
        let workspace =
            Arc::new(Workspace::new_for_test(config.path().to_owned()).expect("workspace new"));

        let repo = tempdir().expect("repo tempdir");
        run_git(repo.path(), &["init", "-q"]);
        workspace.seed_test_project("ghost", &repo.path().to_string_lossy());
        let project = workspace
            .list_projects()
            .into_iter()
            .find(|v| v.name == "ghost")
            .expect("seeded project present")
            .key;

        // A block parked while the thread spawned has no drainer once the
        // spawn rolls back: the rollback's expiry must release its claim for
        // the sweep to re-offer (#3284).
        let slot = crate::SessionSlot::thread("TestOrg", "ghost", "reviewer");
        workspace.park_slack_for_test(&slot, vec![slack_msg("parked while spawning")]);

        let (tx, resp_rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &workspace,
            project.clone(),
            ThreadSpawnArgs {
                label: "reviewer".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::from_str_for_test("orchestrator-uuid"),
            None,
            false,
            tx,
        );
        let err = resp_rx.await.expect("reply channel").expect_err("the agent spawn fails");
        // Failing earlier - at the project guard, before any insert -
        // would satisfy the emptiness check below without the rollback
        // ever running.
        assert!(
            err.contains("agent spawn failed"),
            "the rollback path must be the one taken: {err}"
        );

        assert!(workspace.list_live_threads(&project).is_empty(), "the entry rolled back");
        let (pending, held) = workspace.slack.slack_delivery_claim(
            "ghost",
            Some("reviewer"),
            vec![slack_msg("parked while spawning")],
        );
        assert_eq!(pending.len(), 1, "the rollback's park is released for re-offer");
        assert!(held.is_empty(), "and is not left in flight");
    }

    /// The despawn keeps a `worktree-<label>` branch the thread committed
    /// to, and names it in a warning rather than discarding the commits.
    #[tokio::test]
    async fn despawn_keeps_a_worktree_branch_holding_unique_commits() {
        let (workspace, project_key, wt, repo, _config) = git_despawn_fixture("reviewer");
        std::fs::write(wt.join("work.txt"), "a thread committed here").expect("write work");
        run_git(&wt, &["add", "."]);
        run_git(&wt, &["commit", "-q", "-m", "real work"]);

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", false, tx);
        let result = rx.await.expect("result");
        let crate::protocol::DespawnResult::Despawned {
            worktree_cleanup_warning: None,
            branch_cleanup_warning: Some(warning),
        } = result
        else {
            panic!("despawn succeeds with a branch warning, got {result:?}");
        };
        assert!(warning.contains("worktree-reviewer"), "warning names the branch: {warning}");
        assert!(
            warning.contains("1 commit reachable"),
            "warning names the commit count, not just a digit from the sha: {warning}"
        );
        assert!(warning.contains("git log"), "warning is executable: {warning}");
        assert!(!wt.exists(), "the worktree is still removed - the request succeeded");
        assert!(
            branch_exists(repo.path(), "worktree-reviewer"),
            "the branch with unique commits survives"
        );
    }

    /// The two quiet arms: nothing to reap says nothing, an unreadable repo
    /// warns rather than passing for a clean despawn.
    #[test]
    fn reap_thread_branch_warns_only_when_it_cannot_verify() {
        let not_a_repo = tempdir().expect("tempdir");
        let warning =
            reap_thread_branch(not_a_repo.path(), "reviewer").expect("an unreadable repo warns");
        assert!(warning.contains("could not verify"), "names the real cause: {warning}");

        let repo = tempdir().expect("repo tempdir");
        run_git(repo.path(), &["init", "-q"]);
        assert!(
            reap_thread_branch(repo.path(), "reviewer").is_none(),
            "no such branch is silent, not a spurious warning on every despawn",
        );
    }

    /// The reap targets `worktree-<label>` by convention, never whatever the
    /// worktree has checked out - a thread that made its own branch has real
    /// work on that one.
    #[tokio::test]
    async fn despawn_reaps_the_conventional_branch_not_the_checked_out_one() {
        let (workspace, project_key, wt, repo, _config) = git_despawn_fixture("reviewer");
        run_git(&wt, &["checkout", "-q", "-b", "feature-x"]);
        std::fs::write(wt.join("work.txt"), "the thread's real work").expect("write work");
        run_git(&wt, &["add", "."]);
        run_git(&wt, &["commit", "-q", "-m", "real work"]);

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", false, tx);
        let result = rx.await.expect("result");
        assert!(
            matches!(
                result,
                crate::protocol::DespawnResult::Despawned {
                    worktree_cleanup_warning: None,
                    branch_cleanup_warning: None,
                }
            ),
            "the conventional branch is pristine, so nothing is kept: {result:?}"
        );
        assert!(
            !branch_exists(repo.path(), "worktree-reviewer"),
            "the conventional branch is reaped"
        );
        assert!(branch_exists(repo.path(), "feature-x"), "the thread's own branch survives");
    }

    fn review_thread(id: &str) -> forge_primitives::review::ReviewThread {
        use forge_primitives::review::{
            ReviewAnchor, ReviewAuthor, ReviewComment, ReviewSide, ReviewStatus, ReviewThread,
        };
        ReviewThread {
            id: id.to_owned(),
            anchor: ReviewAnchor {
                path: "src/x.rs".to_owned(),
                side: ReviewSide::New,
                line: 1,
                content_hash: 1,
                context: Vec::new(),
                base_ref: "main".to_owned(),
                html: None,
            },
            comments: vec![ReviewComment {
                author: ReviewAuthor::User,
                text: "note".to_owned(),
                at: String::new(),
                review_id: None,
            }],
            status: ReviewStatus::Open,
            created_at: "t".to_owned(),
            updated_at: "t".to_owned(),
            commit: None,
        }
    }

    /// A thread's own feature branch outlives its worktree and is usually
    /// the open PR, so the review state keyed on it must survive the
    /// despawn.
    #[tokio::test]
    async fn despawn_keeps_review_state_for_a_branch_that_still_exists() {
        let (workspace, project_key, wt, repo, _config) = git_despawn_fixture("reviewer");
        run_git(&wt, &["checkout", "-q", "-b", "feature-x"]);
        std::fs::write(wt.join("work.txt"), "the thread's real work").expect("write work");
        run_git(&wt, &["add", "."]);
        run_git(&wt, &["commit", "-q", "-m", "real work"]);
        workspace.upsert_review_thread("forge", "feature-x", review_thread("a"));
        workspace
            .submit_review(
                "forge",
                "feature-x",
                None,
                &[],
                SessionSlot::from_str_for_test("reviewer"),
            )
            .expect("seal a review on the feature branch");

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", false, tx);
        let _ = rx.await.expect("result");

        assert!(branch_exists(repo.path(), "feature-x"), "the branch the threads key on is live");
        assert_eq!(
            workspace.load_review_threads("forge", "feature-x").expect("load").len(),
            1,
            "a live branch keeps its review threads",
        );
        assert_eq!(
            workspace.load_reviews("forge", "feature-x").expect("load").len(),
            1,
            "a live branch keeps its submitted reviews",
        );
    }

    /// A pushed branch is reaped locally because the remote holds its
    /// commits, so the review state has to key off the remote-tracking ref
    /// rather than the local head that the reap just removed.
    #[tokio::test]
    async fn despawn_keeps_review_state_for_a_branch_pushed_to_a_remote() {
        let (workspace, project_key, wt, repo, _config) = git_despawn_fixture("reviewer");
        let remote = tempdir().expect("remote tempdir");
        run_git(remote.path(), &["init", "-q", "--bare"]);
        run_git(&wt, &["remote", "add", "origin", remote.path().to_str().expect("utf8 path")]);
        std::fs::write(wt.join("work.txt"), "pushed work").expect("write work");
        run_git(&wt, &["add", "."]);
        run_git(&wt, &["commit", "-q", "-m", "real work"]);
        run_git(&wt, &["push", "-q", "-u", "origin", "worktree-reviewer"]);
        workspace.upsert_review_thread("forge", "worktree-reviewer", review_thread("a"));

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", false, tx);
        let _ = rx.await.expect("result");

        assert!(
            !branch_exists(repo.path(), "worktree-reviewer"),
            "the local head is reaped - without that this passes for the wrong reason",
        );
        assert_eq!(
            workspace.load_review_threads("forge", "worktree-reviewer").expect("load").len(),
            1,
            "a branch still on the remote keeps its review threads",
        );
    }

    /// Despawning a git thread deletes both the review threads AND the
    /// submitted reviews for the torn-down worktree's branch once that
    /// branch is gone, leaving other branches' rows intact (else a reused
    /// branch inherits phantoms).
    #[tokio::test]
    async fn despawn_deletes_that_branch_reviews_and_threads() {
        let (workspace, project_key, wt, repo, _config) = git_despawn_fixture("reviewer");
        let branch = forge_env::worktree::worktree_branch(&wt).expect("worktree branch");
        let thread = review_thread;
        workspace.upsert_review_thread("forge", &branch, thread("a"));
        workspace.upsert_review_thread("forge", "survivor", thread("b"));
        // Seal a review on each branch (empty thread set just mints the row).
        let origin = SessionSlot::from_str_for_test("reviewer");
        workspace
            .submit_review("forge", &branch, None, &[], origin.clone())
            .expect("seal torn-down review");
        workspace
            .submit_review("forge", "survivor", None, &[], origin)
            .expect("seal survivor review");

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", false, tx);
        let _ = rx.await.expect("result");

        assert!(!branch_exists(repo.path(), &branch), "the branch the threads key on is gone");
        assert!(
            workspace.load_review_threads("forge", &branch).expect("load").is_empty(),
            "the torn-down branch's threads are cleaned",
        );
        assert!(
            workspace.load_reviews("forge", &branch).expect("load").is_empty(),
            "the torn-down branch's reviews are cleaned",
        );
        assert_eq!(
            workspace.load_review_threads("forge", "survivor").expect("load").len(),
            1,
            "another branch's threads survive",
        );
        assert_eq!(
            workspace.load_reviews("forge", "survivor").expect("load").len(),
            1,
            "another branch's reviews survive",
        );
    }

    /// A detached-HEAD worktree has no resolvable branch, so despawn skips
    /// review-thread cleanup gracefully (warns, no panic) and leaves
    /// unrelated branches' threads intact.
    #[tokio::test]
    async fn despawn_with_detached_head_skips_cleanup_gracefully() {
        let (workspace, project_key, wt, _repo, _config) = git_despawn_fixture("reviewer");
        run_git(&wt, &["checkout", "--detach"]);
        workspace.upsert_review_thread("forge", "survivor", review_thread("a"));

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", false, tx);
        let _ = rx.await.expect("result");

        assert_eq!(
            workspace.load_review_threads("forge", "survivor").expect("load").len(),
            1,
            "cleanup skipped gracefully, unrelated threads intact",
        );
    }

    /// A dirty worktree without `force` BLOCKS the despawn: nothing is
    /// torn down, the thread stays live, the worktree is intact.
    #[tokio::test]
    async fn despawn_dirty_worktree_without_force_blocks() {
        let (workspace, project_key, wt, _repo, _config) = git_despawn_fixture("reviewer");
        std::fs::write(wt.join("scratch.txt"), "uncommitted").expect("write scratch");
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", false, tx);
        let result = rx.await.expect("result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Blocked { .. }),
            "dirty worktree blocks without force: {result:?}"
        );
        assert_eq!(
            workspace.list_live_threads(&project_key).len(),
            1,
            "thread stays live when blocked"
        );
        assert!(wt.exists(), "worktree intact when blocked");
        assert!(
            !workspace.despawn_cleanup_pending(&project_key, "reviewer"),
            "a blocked despawn reserves nothing: no cleanup was handed off",
        );
    }

    /// A dirty worktree WITH `force` tears down + discards the worktree.
    #[tokio::test]
    async fn despawn_dirty_worktree_force_discards() {
        let (workspace, project_key, wt, _repo, _config) = git_despawn_fixture("reviewer");
        std::fs::write(wt.join("scratch.txt"), "uncommitted").expect("write scratch");
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project_key, "reviewer", true, tx);
        let result = rx.await.expect("result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "force despawns a dirty worktree: {result:?}"
        );
        assert!(workspace.list_live_threads(&project_key).is_empty(), "thread removed under force");
        assert!(!wt.exists(), "worktree discarded under force");
    }

    /// D2: a Failed thread whose worktree directory is gone despawns without
    /// force, clears its entry and durable row, and reaps its branch.
    #[tokio::test]
    async fn despawn_of_a_failed_thread_with_a_missing_worktree_succeeds() {
        let (workspace, project, worktree, repo, _config) = git_despawn_fixture("reviewer");
        let store = tempdir().expect("store tempdir");
        workspace.install_db_for_test(
            crate::store::Db::open(&store.path().join("db.redb")).expect("db"),
        );
        workspace
            .record_thread_row(
                &project,
                "reviewer",
                "thread-1",
                "charter",
                None,
                None,
                false,
                crate::threads::ThreadTree { is_git_repo: true, cwd: None },
                None,
                None,
            )
            .expect("the thread's durable row");
        let mut failed =
            workspace.remove_latest_thread(&project, "reviewer").expect("fixture entry");
        failed.status = forge_primitives::ThreadLiveness::Failed;
        failed.diagnostic = Some("spawn failed".to_owned());
        workspace.insert_live_thread(&project, failed);
        run_git(repo.path(), &["worktree", "remove", "--force", worktree.to_str().expect("utf8")]);
        assert!(!worktree.exists(), "fixture precondition: the worktree is gone");

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "reviewer", false, tx);
        let result = rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "a failed thread whose tree is gone despawns without force: {result:?}"
        );
        assert!(workspace.list_live_threads(&project).is_empty(), "the entry is gone");
        assert!(workspace.thread_rows_for_project(&project).is_empty(), "the durable row is gone");
        let branches = std::process::Command::new("git")
            .args(["branch", "--list", "worktree-reviewer"])
            .current_dir(repo.path())
            .output()
            .expect("git branch");
        assert!(
            String::from_utf8_lossy(&branches.stdout).trim().is_empty(),
            "the branch is reaped"
        );
    }

    /// D2 for the other non-live tombstone: a Restarting thread whose heal
    /// cannot start (its worktree is gone) despawns without force too.
    #[tokio::test]
    async fn despawn_of_a_restarting_thread_with_a_missing_worktree_succeeds() {
        let (workspace, project, worktree, repo, _config) = git_despawn_fixture("reviewer");
        let store = tempdir().expect("store tempdir");
        workspace.install_db_for_test(
            crate::store::Db::open(&store.path().join("db.redb")).expect("db"),
        );
        workspace
            .record_thread_row(
                &project,
                "reviewer",
                "thread-1",
                "charter",
                None,
                None,
                false,
                crate::threads::ThreadTree { is_git_repo: true, cwd: None },
                None,
                None,
            )
            .expect("the thread's durable row");
        let mut restarting =
            workspace.remove_latest_thread(&project, "reviewer").expect("fixture entry");
        restarting.status = forge_primitives::ThreadLiveness::Restarting;
        workspace.insert_live_thread(&project, restarting);
        run_git(repo.path(), &["worktree", "remove", "--force", worktree.to_str().expect("utf8")]);

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "reviewer", false, tx);
        let result = rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "a Restarting thread whose tree is gone despawns without force: {result:?}"
        );
        assert!(workspace.list_live_threads(&project).is_empty(), "the entry is gone");
        assert!(workspace.thread_rows_for_project(&project).is_empty(), "the durable row is gone");
        let branches = std::process::Command::new("git")
            .args(["branch", "--list", "worktree-reviewer"])
            .current_dir(repo.path())
            .output()
            .expect("git branch");
        assert!(
            String::from_utf8_lossy(&branches.stdout).trim().is_empty(),
            "the branch is reaped"
        );
    }

    /// D2 control: a Failed thread with its worktree present and clean
    /// despawns without force through the ordinary worktree removal.
    #[tokio::test]
    async fn despawn_of_a_failed_thread_with_a_clean_worktree_succeeds() {
        let (workspace, project, worktree, _repo, _config) = git_despawn_fixture("reviewer");
        let mut failed =
            workspace.remove_latest_thread(&project, "reviewer").expect("fixture entry");
        failed.status = forge_primitives::ThreadLiveness::Failed;
        failed.diagnostic = Some("spawn failed".to_owned());
        workspace.insert_live_thread(&project, failed);

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "reviewer", false, tx);
        let result = rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "a clean Failed worktree despawns without force: {result:?}"
        );
        assert!(!worktree.exists(), "the worktree is removed");
        assert!(workspace.list_live_threads(&project).is_empty(), "the entry is gone");
    }

    /// D2 control: a Failed thread whose worktree still exists and is dirty
    /// keeps blocking without force, and force still despawns it.
    #[tokio::test]
    async fn despawn_of_a_failed_thread_with_a_dirty_worktree_still_blocks() {
        let (workspace, project, worktree, _repo, _config) = git_despawn_fixture("reviewer");
        let store = tempdir().expect("store tempdir");
        workspace.install_db_for_test(
            crate::store::Db::open(&store.path().join("db.redb")).expect("db"),
        );
        workspace
            .record_thread_row(
                &project,
                "reviewer",
                "thread-1",
                "charter",
                None,
                None,
                false,
                crate::threads::ThreadTree { is_git_repo: true, cwd: None },
                None,
                None,
            )
            .expect("the thread's durable row");
        let mut failed =
            workspace.remove_latest_thread(&project, "reviewer").expect("fixture entry");
        failed.status = forge_primitives::ThreadLiveness::Failed;
        failed.diagnostic = Some("spawn failed".to_owned());
        workspace.insert_live_thread(&project, failed);
        fs::write(worktree.join("dirty.txt"), "uncommitted").expect("write dirty file");

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "reviewer", false, tx);
        let result = rx.await.expect("despawn result");
        let crate::protocol::DespawnResult::Blocked { reason } = result else {
            panic!("a dirty failed thread blocks without force: {result:?}");
        };
        assert!(
            reason.contains("uncommitted or untracked changes"),
            "the worktree's own verdict: {reason}"
        );
        assert_eq!(workspace.list_live_threads(&project).len(), 1, "the entry stays");
        assert_eq!(workspace.thread_rows_for_project(&project).len(), 1, "the durable row stays");
        assert!(worktree.exists(), "the dirty worktree stays on disk");

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_despawn_thread(&workspace, &project, "reviewer", true, tx);
        let result = rx.await.expect("despawn result");
        assert!(
            matches!(result, crate::protocol::DespawnResult::Despawned { .. }),
            "force despawns: {result:?}"
        );
    }

    /// A delivery that lands while the seat is mid-turn is written to the
    /// CLI at arrival, under its own id, exactly as the idle path does.
    ///
    /// **The CLI's queue is the only account of what is waiting.** A forge
    /// hold kept the words invisible while they waited and drew the row by a
    /// second echo at the drain; every prompt now rides the one queue and its
    /// row draws at the CLI's own `started`, so nothing is held here.
    #[tokio::test]
    async fn a_mid_turn_delivery_is_written_to_the_cli_at_arrival() {
        let (workspace, _rx) = Workspace::testing_stub();
        workspace.seed_test_project("forge", "/tmp/forge");
        let project = workspace
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("seeded project")
            .key;
        let thread_key = SessionSlot::thread("TestOrg", "forge", "builder");
        workspace
            .insert_live_thread(&project, connected_thread_entry(&thread_key, "builder-session"));
        workspace.mark_session_connected_for_test(&thread_key, "builder-session");
        let orchestrator_key = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator_key, "orchestrator-session");
        workspace.mark_session_connected_for_test(&orchestrator_key, "orchestrator-session");
        // Both seats are mid-turn: a prompt is in flight at the CLI.
        for key in [&thread_key, &orchestrator_key] {
            workspace
                .domain_session_for(key)
                .expect("a connected seat has a domain")
                .lock()
                .turn_pending = true;
        }
        workspace.enable_test_dispatch_intercept();

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_deliver_thread_prompt(
            &workspace,
            &orchestrator_key,
            &project,
            "builder",
            fixture_wrapped(),
            Some(tx),
        );
        rx.await
            .expect("the handler answers")
            .expect("a mid-turn delivery is accepted: the CLI queues it");
        handle_deliver_thread_prompt_to_orchestrator(
            &workspace,
            &thread_key,
            &orchestrator_key,
            fixture_wrapped(),
            None,
        );

        let delivered: Vec<(SessionSlot, String)> = workspace
            .drain_test_dispatch_buffer()
            .into_iter()
            .filter_map(|cmd| match cmd {
                crate::protocol::Command::PromptUnder { key, uuid, .. } => Some((key, uuid)),
                _ => None,
            })
            .collect();
        assert_eq!(
            delivered.iter().map(|(key, _)| key).collect::<Vec<_>>(),
            vec![&thread_key, &orchestrator_key],
            "both mid-turn deliveries reach the CLI at arrival",
        );
        assert!(
            delivered.iter().all(|(_, uuid)| !uuid.is_empty()),
            "each written under an id the CLI's lifecycle frames name: {delivered:?}",
        );
        assert_ne!(delivered[0].1, delivered[1].1, "and under its own id, not a shared one");
        for key in [&thread_key, &orchestrator_key] {
            assert!(
                workspace
                    .parked_by_slot
                    .lock()
                    .get(key)
                    .is_none_or(|parked| parked.peer.is_empty()),
                "nothing is left parked for a turn end: {key:?}",
            );
        }
    }

    /// The connector deliveries take the same path: a cron fire, a Gotify
    /// notification and a Slack bundle written to a seat that is mid-turn are
    /// handed to the CLI at arrival, under their own ids - never parked for a
    /// turn end.
    #[tokio::test]
    async fn every_connector_delivery_is_written_to_a_mid_turn_seat_at_arrival() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _rx) = Workspace::testing_stub_with_config_dir(dir.path().to_path_buf());
        workspace.install_db_for_test(
            crate::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        workspace.seed_test_project("forge", "/tmp/forge");
        let orchestrator_key = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator_key, "orchestrator-session");
        workspace.mark_session_connected_for_test(&orchestrator_key, "orchestrator-session");
        workspace
            .domain_session_for(&orchestrator_key)
            .expect("a connected orchestrator has a domain")
            .lock()
            .turn_pending = true;
        workspace.enable_test_dispatch_intercept();

        let cron = forge_primitives::cron::CronEntry {
            id: forge_primitives::cron::CronId::from("c1"),
            project_name: "forge".to_owned(),
            kind: forge_primitives::cron::CronKind::Recurring("0 9 * * *".to_owned()),
            prompt: "the morning summary".to_owned(),
            created_at: std::time::SystemTime::UNIX_EPOCH,
            description: None,
            last_fire: None,
            next_fire: std::time::SystemTime::UNIX_EPOCH,
            team_role: None,
            wake: true,
        };
        assert!(matches!(
            deliver_cron_prompt(&workspace, &cron, false),
            forge_tools::cron::CronFireOutcome::Delivered
        ));
        deliver_gotify_message(
            &workspace,
            "forge",
            None,
            GotifyNotification {
                app: "ci".to_owned(),
                title: "deploy finished".to_owned(),
                message: "green".to_owned(),
                priority: 3,
            },
        );
        // A routed delivery answers Held by design; the buffer below proves
        // the prompt reached the seat.
        deliver_slack_message(&workspace, "forge", None, vec![slack_msg("hello")]);

        let delivered: Vec<(String, PromptSource)> = workspace
            .drain_test_dispatch_buffer()
            .into_iter()
            .filter_map(|cmd| match cmd {
                crate::protocol::Command::PromptUnder { uuid, source, .. } => Some((uuid, source)),
                _ => None,
            })
            .collect();
        assert_eq!(
            delivered.iter().map(|(_, source)| *source).collect::<Vec<_>>(),
            vec![PromptSource::Cron, PromptSource::Gotify, PromptSource::Slack],
            "every connector delivery reaches the CLI at arrival",
        );
        assert!(
            delivered.iter().all(|(uuid, _)| !uuid.is_empty()),
            "each written under an id the CLI's lifecycle frames name: {delivered:?}",
        );
        assert!(
            workspace.parked_by_slot.lock().get(&orchestrator_key).is_none_or(|parked| parked
                .cron
                .is_empty()
                && parked.gotify.is_empty()
                && parked.slack.is_empty()
                && parked.peer.is_empty()),
            "nothing is left parked for a turn end",
        );
    }

    /// The gate reads only what a `Result` clears: a session whose
    /// `runtime_state` alone says Running (that mirror is cleared only on
    /// Connected/ConnectionFailed) must not hold a delivery, or every later
    /// message would wait on a turn-end signal that never comes.
    #[tokio::test]
    async fn a_sticky_runtime_state_does_not_hold_a_delivery() {
        let (workspace, _rx) = Workspace::testing_stub();
        workspace.seed_test_project("forge", "/tmp/forge");
        let project = workspace
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("seeded project")
            .key;
        let thread_key = SessionSlot::thread("TestOrg", "forge", "builder");
        workspace
            .insert_live_thread(&project, connected_thread_entry(&thread_key, "builder-session"));
        workspace.mark_session_connected_for_test(&thread_key, "builder-session");
        // No turn pending and no turn open - the Result-clearable signals
        // are both down - but the sticky mirror reads Running.
        workspace
            .domain_session_for(&thread_key)
            .expect("connected thread has a domain")
            .lock()
            .runtime_state = Some(forge_primitives::RuntimeSessionState::Running);
        workspace.enable_test_dispatch_intercept();

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_deliver_thread_prompt(
            &workspace,
            &SessionSlot::orchestrator("TestOrg", "forge"),
            &project,
            "builder",
            fixture_wrapped(),
            Some(tx),
        );

        rx.await
            .expect("the handler answers")
            .expect("a delivery with no turn running is accepted");
        assert_eq!(
            workspace.drain_test_dispatch_buffer().len(),
            1,
            "the delivery is written now, not held behind a stale runtime_state",
        );
    }

    /// `handle_deliver_thread_prompt` refuses a target label with no
    /// live thread, and says so down the reply channel. Mirrors the
    /// close_thread_unknown branch - the upstream Tool gate
    /// (agents__send_message facade) rejects synchronously; the spawn
    /// handler is defence in depth. Silence here is the defect this pins:
    /// the sender's ack is built from this answer, so a drop nobody
    /// hears is a delivery claimed that never happened.
    #[tokio::test]
    async fn deliver_thread_prompt_unknown_label_is_refused_down_the_reply_channel() {
        let (workspace, _rx) = Workspace::testing_stub();
        let project = ProjectKey::new("forge");
        let caller = SessionSlot::from_str_for_test("caller-1");
        let (tx, rx) = tokio::sync::oneshot::channel();

        handle_deliver_thread_prompt(
            &workspace,
            &caller,
            &project,
            "missing",
            fixture_wrapped(),
            Some(tx),
        );
        let answer = rx.await.expect("the handler answers");
        let Err(reason) = answer else {
            panic!("a label with no live thread must be refused, got {answer:?}");
        };
        assert!(
            reason.contains("missing"),
            "the refusal names the label the caller addressed: {reason}"
        );
    }

    /// A thread addressed before it Connects (session_id still None)
    /// must have the prompt parked for its label, not dropped - its
    /// Connected handler drains the bucket.
    #[tokio::test]
    async fn deliver_to_unconnected_thread_buffers_the_prompt() {
        let (workspace, _rx) = Workspace::testing_stub();
        workspace.seed_test_project("forge", "/tmp/deliver-unconnected");
        let project = workspace
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("seeded project")
            .key;
        // The slot production derives for the seeded project's thread.
        let thread_key = SessionSlot::thread("TestOrg", "forge", "builder");
        workspace.insert_live_thread(
            &project,
            crate::threads::ThreadEntry {
                label: "builder".into(),
                charter: "c".into(),
                slot: thread_key.clone(),
                session_id: None,
                spawn_nonce: crate::threads::test_spawn_nonce(),
                status: forge_primitives::ThreadLiveness::Spawning,
                spawned_at: std::time::SystemTime::UNIX_EPOCH,
                spawned_by: SessionSlot::orchestrator("TestOrg", "forge"),
                needs_tag: false,
                is_git_repo_at_spawn: false,
                cwd: None,
                diagnostic: None,
                kick: None,
            },
        );
        // Pre-Connect DomainSession: session_id is None.
        let domain = std::sync::Arc::new(parking_lot::Mutex::new(
            crate::domain_session::DomainSession::new(thread_key.clone(), None),
        ));
        workspace.domain_handles.lock().insert(thread_key.clone(), domain.clone());

        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_deliver_thread_prompt(
            &workspace,
            &SessionSlot::orchestrator("TestOrg", "forge"),
            &project,
            "builder",
            fixture_wrapped(),
            Some(tx),
        );
        rx.await.expect("the handler answers").expect("a parked prompt is accepted, not refused");

        assert_eq!(
            workspace
                .parked_by_slot
                .lock()
                .get(&crate::SessionSlot::thread("TestOrg", "forge", "builder"))
                .map_or(0, |parked| parked.peer.len()),
            1,
            "prompt parked for the thread's Connected drain, not dropped"
        );
    }

    /// The (source, text) of the one prompt a handler dispatched, read off
    /// the workspace's dispatch intercept: the pre-routing capture of the
    /// Command `record_queued` labels the queued row from.
    fn drain_the_prompt(workspace: &Workspace) -> (PromptSource, String) {
        workspace
            .drain_test_dispatch_buffer()
            .into_iter()
            .find_map(|cmd| match cmd {
                crate::protocol::Command::PromptUnder { source, text, .. } => Some((source, text)),
                _ => None,
            })
            .expect("the peer envelope is dispatched as a prompt")
    }

    /// A thread entry for `label`, connected, so the delivery dispatches
    /// now rather than parking on the pre-Connect bucket.
    fn connected_thread_entry(slot: &SessionSlot, session_id: &str) -> crate::threads::ThreadEntry {
        crate::threads::ThreadEntry {
            label: slot.label().to_owned(),
            charter: "c".into(),
            slot: slot.clone(),
            session_id: Some(forge_primitives::SessionId::new(session_id)),
            spawn_nonce: crate::threads::test_spawn_nonce(),
            status: forge_primitives::ThreadLiveness::Running,
            spawned_at: std::time::SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator("TestOrg", "forge"),
            needs_tag: false,
            is_git_repo_at_spawn: false,
            cwd: None,
            diagnostic: None,
            kick: None,
        }
    }

    /// A peer envelope delivered to a sibling thread is recorded with the
    /// peer source, not forge's: the prose IS a peer envelope, and every
    /// other peer path labels its queued row `peer`.
    #[tokio::test]
    async fn deliver_to_a_thread_records_the_peer_source() {
        let (workspace, _rx) = Workspace::testing_stub();
        workspace.seed_test_project("forge", "/tmp/deliver-thread-peer-source");
        let project = workspace
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("seeded project")
            .key;
        let thread_key = SessionSlot::thread("TestOrg", "forge", "builder");
        workspace
            .insert_live_thread(&project, connected_thread_entry(&thread_key, "builder-session"));
        workspace.mark_session_connected_for_test(&thread_key, "builder-session");
        workspace.enable_test_dispatch_intercept();

        handle_deliver_thread_prompt(
            &workspace,
            &SessionSlot::orchestrator("TestOrg", "forge"),
            &project,
            "builder",
            fixture_wrapped(),
            None,
        );

        let (source, text) = drain_the_prompt(&workspace);
        assert_eq!(
            source,
            PromptSource::Peer,
            "a thread-to-thread peer envelope is recorded with the peer source",
        );
        assert!(text.contains("[Message id="), "the dispatched text is the peer envelope: {text}");
    }

    /// The same for the thread-to-orchestrator path: the orchestrator's queued row must
    /// read the peer source too, since the envelope is a peer message.
    #[tokio::test]
    async fn deliver_to_the_orchestrator_records_the_peer_source() {
        let (workspace, _rx) = Workspace::testing_stub();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        // The handler drops an orchestrator that is not pooled, and a connected
        // domain keeps the delivery a dispatch rather than a park.
        workspace.seed_test_running_session_id(&orchestrator, "orchestrator-session");
        workspace.mark_session_connected_for_test(&orchestrator, "orchestrator-session");
        workspace.enable_test_dispatch_intercept();

        handle_deliver_thread_prompt_to_orchestrator(
            &workspace,
            &SessionSlot::thread("TestOrg", "forge", "builder"),
            &orchestrator,
            fixture_wrapped(),
            None,
        );

        let (source, text) = drain_the_prompt(&workspace);
        assert_eq!(
            source,
            PromptSource::Peer,
            "a thread-to-orchestrator peer envelope is recorded with the peer source",
        );
        assert!(text.contains("[Message id="), "the dispatched text is the peer envelope: {text}");
    }

    /// `handle_deliver_thread_prompt` for a thread carrying
    /// `needs_tag = true` must kick off an opportunistic tag-write
    /// retry. The thread was spawned idle (no initial_prompt), claude
    /// only writes the JSONL once the first turn arrives, and this
    /// handler runs as that first turn is being routed.
    ///
    /// Verifies the integration end-to-end: pre-seed a Running thread
    /// with `needs_tag = true`, install the testing-stub agent (its
    /// `config_dir` resolves to `/tmp/forge-testing-stub`), seed the
    /// JSONL at the path `tag_session` expects, and assert that after
    /// `handle_deliver_thread_prompt` fires the entry's `needs_tag`
    /// flips to `false` (the retry succeeded). Uses a unique session_id
    /// to avoid collision with other parallel tests that hit the
    /// shared stub config_dir.
    #[tokio::test]
    async fn deliver_prompt_kicks_opportunistic_tag_retry() {
        // Set up a real Workspace::new with a project pointing at a
        // tempdir so list_projects returns the project view we need.
        let toml_dir = tempdir().expect("toml dir");
        let project_root = tempdir().expect("project root");
        let project_path = project_root.path().to_string_lossy().into_owned();
        fs::write(
            forge_toml_path(toml_dir.path()),
            format!(
                r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "{project_path}"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
            ),
        )
        .expect("write forge.toml");
        let workspace = Arc::new(Workspace::new_for_test(toml_dir.path().to_owned()).expect("new"));

        // Resolve the project's key + path from list_projects (matches
        // what the spawn handler will look up).
        let project_view = workspace
            .list_projects()
            .into_iter()
            .find(|view| view.name == "forge")
            .expect("forge project");
        let project_key = project_view.key.clone();

        // Unique session_id so concurrent test runs don't collide on
        // the shared /tmp/forge-testing-stub. Must be a valid UUID
        // since `tag_session` rejects non-UUID with `MessageParse`.
        let session_id = uuid::Uuid::new_v4().hyphenated().to_string();
        // The slot production derives for the thread under this project.
        let session_key = SessionSlot::thread(&project_view.org, &project_view.name, "idle");

        // Install the testing stub so config_dir_for resolves (to
        // /tmp/forge-testing-stub via the bridge's default config_dir).
        let _agent_rx = workspace.install_testing_stub(&session_key);
        // A Running thread has completed its Connected handshake, so
        // stamp session_id - otherwise the pre-Connect buffer guard in
        // handle_deliver_thread_prompt would park the prompt and the
        // tag retry (asserted below) would never fire.
        if let Some(domain) = workspace.domain_session_for(&session_key) {
            domain.lock().session_id = Some(forge_primitives::SessionId::new(&session_id));
        }

        // Pre-seed the thread entry: Running but needs_tag = true,
        // matching the post-deferred-NotFound state from the
        // `apply_thread_tag_or_rollback` deferred branch.
        workspace.insert_live_thread(
            &project_key,
            crate::threads::ThreadEntry {
                label: "idle".into(),
                charter: "c".into(),
                slot: session_key.clone(),
                // The entry carries the id the thread runs under: the
                // opportunistic tag retry reads it from here.
                session_id: Some(forge_primitives::SessionId::new(&session_id)),
                spawn_nonce: crate::threads::test_spawn_nonce(),
                status: forge_primitives::ThreadLiveness::Running,
                spawned_at: std::time::SystemTime::UNIX_EPOCH,
                spawned_by: SessionSlot::orchestrator(&project_view.org, &project_view.name),
                needs_tag: true,
                is_git_repo_at_spawn: false,
                cwd: None,
                diagnostic: None,
                kick: None,
            },
        );

        // Pre-create the JSONL at the path the retry will look for.
        // /tmp/forge-testing-stub/projects/<sanitized>/<session_id>.jsonl
        let stub_config_dir = std::path::PathBuf::from("/tmp/forge-testing-stub");
        let sanitized =
            forge_userdata::catalog::scan::project_key_for_directory(Some(&project_path));
        let projects_dir = forge_sdk::projects_dir_for(&stub_config_dir).join(&sanitized);
        fs::create_dir_all(&projects_dir).expect("project dir");
        let jsonl_path = projects_dir.join(format!("{session_id}.jsonl"));
        fs::write(&jsonl_path, "").expect("seed jsonl");

        // Fire the deliver. The handler observes needs_tag = true,
        // looks up the project view's path, and kicks the retry task.
        // It also dispatches Command::Prompt which the stub agent
        // accepts (the side-effect we don't assert on here).
        let caller = SessionSlot::from_str_for_test("caller-1");
        handle_deliver_thread_prompt(
            &workspace,
            &caller,
            &project_key,
            "idle",
            fixture_wrapped(),
            None,
        );

        // Wait briefly for the spawned task to finish the retry +
        // status update. The retry should succeed on first attempt
        // because the JSONL exists.
        let needs_tag = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let entries = workspace.list_live_threads(&project_key);
                let entry = entries.iter().find(|e| e.slot == session_key);
                if let Some(entry) = entry
                    && !entry.needs_tag
                {
                    return false;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("needs_tag must clear within budget");
        assert!(!needs_tag, "needs_tag cleared after opportunistic retry succeeded");

        // Confirm the tag actually landed on disk.
        let body = fs::read_to_string(&jsonl_path).expect("read jsonl");
        assert!(
            body.contains("\"tag\":\"forge:thread:idle\""),
            "tag row appended on opportunistic retry: {body:?}"
        );

        // Clean up the shared stub config_dir entries we created so
        // subsequent parallel runs aren't polluted.
        let _ = fs::remove_file(&jsonl_path);
    }

    /// The opportunistic tag retry composes the tree from the thread's
    /// OWN tree, not the project's: a thread the spawn pointed at another
    /// repository keeps its JSONL under that repository's worktree, so a
    /// retry aimed at the project path never finds it and the thread
    /// stays untagged - which is what the resume-by-tag path reads.
    #[tokio::test]
    async fn deliver_prompt_kicks_the_tag_retry_at_the_threads_own_tree() {
        let toml_dir = tempdir().expect("toml dir");
        let project_root = tempdir().expect("project root");
        let project_path = project_root.path().to_string_lossy().into_owned();
        fs::write(
            forge_toml_path(toml_dir.path()),
            format!(
                r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "{project_path}"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
            ),
        )
        .expect("write forge.toml");
        let workspace = Arc::new(Workspace::new_for_test(toml_dir.path().to_owned()).expect("new"));
        let project_view = workspace
            .list_projects()
            .into_iter()
            .find(|view| view.name == "forge")
            .expect("forge project");
        let project_key = project_view.key.clone();

        // The thread's own tree: a sibling repository the spawn pointed
        // it at, with the worktree claude's `--worktree` would have
        // forked there.
        let sibling = tempdir().expect("sibling repo");
        let sibling_root = std::fs::canonicalize(sibling.path()).expect("canonical sibling");
        let thread_wt = sibling_root.join(".claude").join("worktrees").join("idle");

        let session_id = uuid::Uuid::new_v4().hyphenated().to_string();
        let session_key = SessionSlot::thread(&project_view.org, &project_view.name, "idle");
        let _agent_rx = workspace.install_testing_stub(&session_key);
        if let Some(domain) = workspace.domain_session_for(&session_key) {
            domain.lock().session_id = Some(forge_primitives::SessionId::new(&session_id));
        }
        workspace.insert_live_thread(
            &project_key,
            crate::threads::ThreadEntry {
                label: "idle".into(),
                charter: "c".into(),
                slot: session_key.clone(),
                session_id: Some(forge_primitives::SessionId::new(&session_id)),
                spawn_nonce: crate::threads::test_spawn_nonce(),
                status: forge_primitives::ThreadLiveness::Running,
                spawned_at: std::time::SystemTime::UNIX_EPOCH,
                spawned_by: SessionSlot::orchestrator(&project_view.org, &project_view.name),
                needs_tag: true,
                is_git_repo_at_spawn: true,
                cwd: Some(sibling_root.clone()),
                diagnostic: None,
                kick: None,
            },
        );

        // The JSONL sits where the thread's own tree puts it.
        let stub_config_dir = std::path::PathBuf::from("/tmp/forge-testing-stub");
        std::fs::create_dir_all(&thread_wt).expect("thread worktree dir");
        let sanitized = forge_userdata::catalog::scan::project_key_for_directory(Some(
            &thread_wt.to_string_lossy(),
        ));
        let projects_dir = forge_sdk::projects_dir_for(&stub_config_dir).join(&sanitized);
        fs::create_dir_all(&projects_dir).expect("project dir");
        let jsonl_path = projects_dir.join(format!("{session_id}.jsonl"));
        fs::write(&jsonl_path, "").expect("seed jsonl");

        let caller = SessionSlot::from_str_for_test("caller-1");
        handle_deliver_thread_prompt(
            &workspace,
            &caller,
            &project_key,
            "idle",
            fixture_wrapped(),
            None,
        );

        let cleared = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let entries = workspace.list_live_threads(&project_key);
                let tagged = entries
                    .iter()
                    .find(|e| e.slot == session_key)
                    .is_some_and(|entry| !entry.needs_tag);
                if tagged {
                    return true;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("needs_tag must clear within budget");
        assert!(cleared);

        let body = fs::read_to_string(&jsonl_path).expect("read jsonl");
        assert!(
            body.contains("\"tag\":\"forge:thread:idle\""),
            "the tag lands in the thread's own tree: {body:?}",
        );

        let _ = fs::remove_file(&jsonl_path);
    }

    /// `build_thread_extra_args` returns `[("worktree", Some(label))]` when
    /// the project path is a git repo, and no worktree entry when it is not.
    /// In every case it appends the thread's blocked set: the worktree-hop
    /// tools, the replaced tools, and - unless the thread is interactive -
    /// `AskUserQuestion`. The helper takes a pre-computed `is_git_repo`
    /// boolean (caller probes the path once and reuses the result for both
    /// the ThreadEntry flag and this arg list); the test seeds the bool via
    /// the same `forge_env::worktree::is_git_repo` probe the spawn path uses
    /// so the two layers stay in sync.
    #[test]
    fn build_thread_extra_args_tracks_git_and_interactive() {
        for (git_repo, interactive) in [(true, false), (false, false), (true, true), (false, true)]
        {
            let dir = tempdir().expect("tempdir");
            if git_repo {
                std::process::Command::new("git")
                    .args(["init", "-q"])
                    .current_dir(dir.path())
                    .status()
                    .expect("git init");
            }
            let is_git = forge_env::worktree::is_git_repo(dir.path());
            if git_repo {
                assert!(is_git, "freshly-initialised tempdir must register as git repo");
            } else {
                assert!(!is_git, "empty tempdir must not register as git repo");
            }
            let args = build_thread_extra_args(is_git, "reviewer", interactive);
            let case = format!("(git={git_repo}, interactive={interactive})");
            if git_repo {
                assert!(
                    args.iter()
                        .any(|(flag, value)| flag == "worktree"
                            && value.as_deref() == Some("reviewer")),
                    "expected (\"worktree\", Some(\"reviewer\")) in {args:?} ({case})",
                );
            } else {
                assert!(
                    !args.iter().any(|(flag, _)| flag == "worktree"),
                    "expected no worktree entry in {args:?} ({case})",
                );
            }
            let (_, value) = args
                .iter()
                .find(|(flag, _)| flag == "disallowedTools")
                .expect("expected --disallowedTools entry");
            let value = value.as_deref().expect("expected value for --disallowedTools");
            assert!(
                value.contains("EnterWorktree"),
                "EnterWorktree must be blocked, got {value:?} ({case})",
            );
            assert!(
                value.contains("ExitWorktree"),
                "ExitWorktree must be blocked, got {value:?} ({case})",
            );
            if interactive {
                assert!(
                    !value.contains("AskUserQuestion"),
                    "an interactive thread must keep AskUserQuestion, got {value:?} ({case})",
                );
                assert!(
                    value.contains("EnterWorktree") && value.contains("ExitWorktree"),
                    "opting into interactive must not lift the worktree-hop denial, got {value:?} \
                     ({case})",
                );
            } else {
                assert!(
                    value.contains("AskUserQuestion"),
                    "a thread spawned without interactive must not be offered AskUserQuestion, \
                     got {value:?} ({case})",
                );
            }
        }
    }

    /// The `--disallowedTools` value in `args`, failing loudly when the
    /// flag is absent.
    fn disallowed_tools_value(args: &[(String, Option<String>)]) -> String {
        args.iter()
            .find(|(flag, _)| flag == "disallowedTools")
            .and_then(|(_, value)| value.clone())
            .expect("expected a --disallowedTools entry")
    }

    /// A blocked set as whole names. Comparing substrings reports a kept
    /// tool as blocked - `Task` is inside `TaskCreate`, and `TaskStop`
    /// inside nothing here but read the same way.
    fn blocked_names(kind: crate::protocol::SessionKind, interactive: bool) -> Vec<String> {
        blocked_tools_for(kind, interactive).split(',').map(str::to_owned).collect()
    }

    /// The replaced tools written out rather than read off the constant
    /// that produces them, so dropping one from the constant fails here.
    const REPLACED: [&str; 11] = [
        "CronCreate",
        "CronDelete",
        "CronList",
        "TaskCreate",
        "TaskGet",
        "TaskList",
        "TaskUpdate",
        "SendMessage",
        "ListAgents",
        "Workflow",
        "RemoteTrigger",
    ];

    /// The blocked set is exact, not merely inclusive: an orchestrator loses
    /// the eleven replaced tools, a thread adds its two worktree pins, and a
    /// session that cannot ask loses `AskUserQuestion`; nothing kept is swept
    /// in. The replaced tools are written out rather than read off the
    /// constant that produces them, so dropping one from the constant fails
    /// here.
    #[test]
    fn the_blocked_set_is_exactly_the_decided_names() {
        let replaced = [
            "CronCreate",
            "CronDelete",
            "CronList",
            "TaskCreate",
            "TaskGet",
            "TaskList",
            "TaskUpdate",
            "SendMessage",
            "ListAgents",
            "Workflow",
            "RemoteTrigger",
        ];
        let mut orchestrator_asking = replaced.to_vec();
        orchestrator_asking.push("AskUserQuestion");
        let mut interactive_thread = replaced.to_vec();
        interactive_thread.extend(["EnterWorktree", "ExitWorktree"]);
        let mut thread = interactive_thread.clone();
        thread.push("AskUserQuestion");
        let cases = [
            (
                crate::protocol::SessionKind::Orchestrator,
                true,
                replaced.to_vec(),
                "an orchestrator loses the eleven replaced tools and nothing else; every replaced \
                 tool is blocked for an orchestrator",
            ),
            (
                crate::protocol::SessionKind::Orchestrator,
                false,
                orchestrator_asking,
                "a non-interactive orchestrator also loses AskUserQuestion",
            ),
            (
                crate::protocol::SessionKind::Thread,
                true,
                interactive_thread,
                "an interactive thread keeps the question and adds the two worktree pins",
            ),
            (
                crate::protocol::SessionKind::Thread,
                false,
                thread,
                "a thread adds the two worktree pins and the question it may not ask",
            ),
        ];
        for (kind, interactive, expected, message) in cases {
            let blocked = blocked_names(kind, interactive);
            assert_eq!(blocked, expected, "{message} (blocked: {blocked:?})");
            for tool in [
                "ScheduleWakeup",
                "Task",
                "TaskStop",
                "ReportFindings",
                "TaskOutput",
                "ToolSearch",
                "Monitor",
            ] {
                assert!(
                    !blocked.iter().any(|name| name == tool),
                    "{tool} stays enabled ({message}); got {blocked:?}",
                );
            }
        }
    }

    /// The cold spawn - the one a project's first orchestrator and every thread go
    /// through - hands its child the denial. Nothing else observes this
    /// path: a pooled slot never reaches a launch, and a cold one otherwise
    /// ends in a real subprocess, so the test stands a stub handle in for
    /// the one the spawn would create and reads the setting it forwards.
    ///
    /// This is an orchestrator's launch, which is the half that used to carry no
    /// denial at all.
    #[tokio::test]
    async fn a_cold_spawn_hands_its_child_the_replaced_tool_denial() {
        let dir = tempfile::tempdir().expect("tempdir");
        let forge_dir = crate::config::ensure_forge_data_dir(dir.path()).expect("forge dir");
        std::fs::write(
            forge_dir.join("forge.toml"),
            r#"
[[orgs]]
name = "TestOrg"
accounts = ["acct-a"]

[[orgs.projects]]
name = "proj"
path = "/tmp/spawn-denial"
model = "claude-sonnet-5"

[[accounts]]
display_name = "acct-a"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
        )
        .expect("write forge.toml");
        let ws = std::sync::Arc::new(
            Workspace::new_for_test(dir.path().to_owned()).expect("boot from the fixture"),
        );
        ws.seed_test_ready_account("acct-a");
        let (handle, mut agent_rx) = Workspace::testing_stub_handle();
        ws.install_test_spawn_handle(handle);

        let _ = handle_spawn_project(&ws, "proj", SessionLaunchSettings::default());

        let Some(forge_primitives::AgentCommand::NewSession { launch_settings, .. }) =
            agent_rx.try_recv().ok()
        else {
            panic!("the cold spawn has to reach a launch for anything here to be observable");
        };
        let denied = launch_settings
            .get("extra_args")
            .and_then(serde_json::Value::as_array)
            .and_then(|pairs| {
                pairs.iter().find(|pair| {
                    pair.get(0).and_then(serde_json::Value::as_str) == Some("disallowedTools")
                })
            })
            .and_then(|pair| pair.get(1).and_then(serde_json::Value::as_str))
            .unwrap_or_default()
            .to_owned();
        for tool in REPLACED {
            assert!(
                denied.split(',').any(|name| name == tool),
                "{tool} must reach a spawned session's launch; got {denied:?}",
            );
        }
    }

    /// The engine a project's key resolves reaches the launch: a cold spawn
    /// hands its child the engine and the setting that chose it, so the
    /// options builder can run the binary the key asked for.
    #[tokio::test]
    async fn a_cold_spawn_hands_its_child_the_project_engine() {
        let dir = tempfile::tempdir().expect("tempdir");
        let forge_dir = crate::config::ensure_forge_data_dir(dir.path()).expect("forge dir");
        std::fs::write(
            forge_dir.join("forge.toml"),
            r#"
[[orgs]]
name = "TestOrg"
accounts = ["acct-a"]
engine = "cli"

[[orgs.projects]]
name = "proj"
path = "/tmp/spawn-engine"
model = "claude-sonnet-5"

[[accounts]]
display_name = "acct-a"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
        )
        .expect("write forge.toml");
        let ws = std::sync::Arc::new(
            Workspace::new_for_test(dir.path().to_owned()).expect("boot from the fixture"),
        );
        ws.seed_test_ready_account("acct-a");
        let (handle, mut agent_rx) = Workspace::testing_stub_handle();
        ws.install_test_spawn_handle(handle);

        let _ = handle_spawn_project(&ws, "proj", SessionLaunchSettings::default());

        let Some(forge_primitives::AgentCommand::NewSession { launch_settings, .. }) =
            agent_rx.try_recv().ok()
        else {
            panic!("the cold spawn has to reach a launch for anything here to be observable");
        };
        assert_eq!(
            launch_settings.get("engine"),
            Some(&serde_json::json!({
                "engine": "cli",
                "scope": { "kind": "org", "org": "TestOrg" },
            })),
            "the org's engine reaches the child with the key that chose it",
        );

        // The seat records the non-default engine its launch resolved,
        // which is what the session page's header reads: the child's argv
        // is not a fact a view can reach.
        let recorded = ws
            .domain_session_for(&crate::SessionSlot::orchestrator("TestOrg", "proj"))
            .expect("the cold spawn registered the seat")
            .lock()
            .configured_engine;
        assert_eq!(
            recorded,
            Some(forge_agent::client::Engine::Cli),
            "the seat records the engine its launch resolved",
        );
    }

    /// A tempdir holding `proj`, a `forge.toml` declaring TestOrg's `proj`
    /// at that directory with the `acct-a` account, and a workspace booted
    /// over it with the account seeded ready. The documents-root spawn
    /// tests share this setup and differ only in the spawn they drive.
    fn documents_root_spawn_fixture()
    -> (tempfile::TempDir, std::path::PathBuf, std::sync::Arc<Workspace>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let project_path = dir.path().join("proj");
        std::fs::create_dir_all(&project_path).expect("project dir");
        let forge_dir = crate::config::ensure_forge_data_dir(dir.path()).expect("forge dir");
        std::fs::write(
            forge_dir.join("forge.toml"),
            format!(
                r#"
[[orgs]]
name = "TestOrg"
accounts = ["acct-a"]

[[orgs.projects]]
name = "proj"
path = "{}"
model = "claude-sonnet-5"

[[accounts]]
display_name = "acct-a"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
                project_path.display(),
            ),
        )
        .expect("write forge.toml");
        let ws = std::sync::Arc::new(
            Workspace::new_for_test(dir.path().to_owned()).expect("boot from the fixture"),
        );
        ws.seed_test_ready_account("acct-a");
        (dir, project_path, ws)
    }

    /// The cold spawn stamps the settled project's derived documents
    /// directory onto the launch settings, so the child's system prompt
    /// names the directory and its cwd came from the same snapshot.
    #[tokio::test]
    async fn a_cold_spawn_stamps_the_projects_documents_root() {
        let (dir, project_path, ws) = documents_root_spawn_fixture();
        let (handle, mut agent_rx) = Workspace::testing_stub_handle();
        ws.install_test_spawn_handle(handle);

        let _ = handle_spawn_project(&ws, "proj", SessionLaunchSettings::default());

        let Some(forge_primitives::AgentCommand::NewSession { cwd, launch_settings, .. }) =
            agent_rx.try_recv().ok()
        else {
            panic!("the cold spawn has to reach a launch for anything here to be observable");
        };
        let expected = forge_sdk::projects_dir_for(dir.path())
            .join(forge_userdata::catalog::scan::project_key_for_directory(Some(
                &project_path.to_string_lossy(),
            )))
            .join("documents");
        assert_eq!(
            launch_settings.get("documents_root").and_then(serde_json::Value::as_str),
            expected.to_str(),
            "the cold orchestrator spawn stamps the derived documents root",
        );
        assert_eq!(cwd, project_path.to_string_lossy(), "and launches in the project's tree");
    }

    /// The cold thread spawn stamps the settled project's derived
    /// documents directory onto the launch settings, exactly as the
    /// orchestrator's cold spawn does.
    #[tokio::test]
    async fn a_cold_thread_spawn_stamps_the_projects_documents_root() {
        let (dir, project_path, ws) = documents_root_spawn_fixture();
        let key = ws.list_projects().into_iter().find(|v| v.name == "proj").expect("project").key;
        let (handle, mut agent_rx) = Workspace::testing_stub_handle();
        ws.install_test_spawn_handle(handle);
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &ws,
            key,
            ThreadSpawnArgs {
                label: "doc-writer".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::orchestrator("TestOrg", "proj"),
            None,
            false,
            tx,
        );
        rx.await.expect("reply channel").expect("the thread spawn is admitted");

        let Some(forge_primitives::AgentCommand::NewSession { launch_settings, .. }) =
            agent_rx.try_recv().ok()
        else {
            panic!("the cold thread spawn has to reach a launch for this to be observable");
        };
        let expected = forge_sdk::projects_dir_for(dir.path())
            .join(forge_userdata::catalog::scan::project_key_for_directory(Some(
                &project_path.to_string_lossy(),
            )))
            .join("documents");
        assert_eq!(
            launch_settings.get("documents_root").and_then(serde_json::Value::as_str),
            expected.to_str(),
            "the cold thread spawn stamps the derived documents root",
        );
    }

    /// A spawn stamps the settled project's derived documents directory over
    /// whatever the caller pre-set, for the `FreshInProject` and `Session`
    /// targets too - not only the project-rooted ones. A caller's value read
    /// before the settled resolution loop can belong to a config generation
    /// the settled project no longer comes from.
    #[tokio::test]
    async fn a_cold_spawn_stamps_the_settled_documents_root_over_a_stale_caller_value() {
        let (dir, project_path, ws) = documents_root_spawn_fixture();
        let expected = forge_sdk::projects_dir_for(dir.path())
            .join(forge_userdata::catalog::scan::project_key_for_directory(Some(
                &project_path.to_string_lossy(),
            )))
            .join("documents");
        let stale = SessionLaunchSettings {
            documents_root: Some("/stale/documents".to_owned()),
            ..SessionLaunchSettings::default()
        };

        let fresh_label = "fresh-thread";
        let fresh_slot = SessionSlot::thread("TestOrg", "proj", fresh_label);
        let fresh_role = crate::protocol::SpawnRole::Thread {
            label: fresh_label.to_owned(),
            wrote_row: false,
            mcp_families: None,
            engine: None,
        };
        let (handle, mut agent_rx) = Workspace::testing_stub_handle();
        ws.install_test_spawn_handle(handle);
        ws.get_agent_handle_at_key(
            SessionTarget::FreshInProject { slot: fresh_slot, cwd: None },
            stale.clone(),
            None,
            &fresh_role,
            true,
            crate::workspace::SpawnFreshness::Fresh,
        )
        .expect("the fresh spawn is admitted");
        let Some(forge_primitives::AgentCommand::NewSession { launch_settings, .. }) =
            agent_rx.try_recv().ok()
        else {
            panic!("the fresh spawn has to reach a launch for this to be observable");
        };
        assert_eq!(
            launch_settings.get("documents_root").and_then(serde_json::Value::as_str),
            expected.to_str(),
            "a FreshInProject launch stamps the settled documents root over the caller's stale one",
        );

        let resume_label = "resume-thread";
        let resume_slot = SessionSlot::thread("TestOrg", "proj", resume_label);
        let resume_role = crate::protocol::SpawnRole::Thread {
            label: resume_label.to_owned(),
            wrote_row: false,
            mcp_families: None,
            engine: None,
        };
        let project_key =
            ws.list_projects().into_iter().find(|view| view.name == "proj").expect("project").key;
        ws.insert_live_thread(
            &project_key,
            crate::threads::ThreadEntry {
                label: resume_label.to_owned(),
                charter: "charter".to_owned(),
                slot: resume_slot.clone(),
                session_id: None,
                spawn_nonce: crate::threads::test_spawn_nonce(),
                status: forge_primitives::ThreadLiveness::Running,
                spawned_at: std::time::SystemTime::UNIX_EPOCH,
                spawned_by: SessionSlot::orchestrator("TestOrg", "proj"),
                needs_tag: false,
                is_git_repo_at_spawn: false,
                cwd: None,
                diagnostic: None,
                kick: None,
            },
        );
        let (handle, mut agent_rx) = Workspace::testing_stub_handle();
        ws.install_test_spawn_handle(handle);
        ws.get_agent_handle_at_key(
            SessionTarget::Session(resume_slot),
            stale,
            None,
            &resume_role,
            true,
            crate::workspace::SpawnFreshness::Resume,
        )
        .expect("the resume spawn is admitted");
        let Some(forge_primitives::AgentCommand::ResumeSession { cwd, launch_settings, .. }) =
            agent_rx.try_recv().ok()
        else {
            panic!("the resume spawn has to reach a launch for this to be observable");
        };
        assert_eq!(
            launch_settings.get("documents_root").and_then(serde_json::Value::as_str),
            expected.to_str(),
            "a Session launch stamps the settled documents root over the caller's stale one",
        );
        // With this static fixture the live config and the settled snapshot
        // resolve the same project path, so this assertion only proves the
        // launch uses the project's path rather than a stale or empty cwd;
        // the snapshot divergence itself is covered by the settled-config
        // resolution structure, not this fixture.
        assert_eq!(
            cwd,
            project_path.to_string_lossy(),
            "a Session launch resumes at the project's path, not a stale or empty cwd",
        );
    }

    /// A project whose org sets no engine either launches on the built-in
    /// `forge` engine: the launch carries it with a `default` scope, so a
    /// missing `claude-headless` can say nothing chose it, and the seat
    /// records nothing to draw.
    #[tokio::test]
    async fn a_cold_spawn_with_no_engine_carries_the_built_in() {
        let dir = tempfile::tempdir().expect("tempdir");
        let forge_dir = crate::config::ensure_forge_data_dir(dir.path()).expect("forge dir");
        std::fs::write(
            forge_dir.join("forge.toml"),
            r#"
[[orgs]]
name = "TestOrg"
accounts = ["acct-a"]

[[orgs.projects]]
name = "proj"
path = "/tmp/spawn-default-engine"
model = "claude-sonnet-5"

[[accounts]]
display_name = "acct-a"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#,
        )
        .expect("write forge.toml");
        let ws = std::sync::Arc::new(
            Workspace::new_for_test(dir.path().to_owned()).expect("boot from the fixture"),
        );
        ws.seed_test_ready_account("acct-a");
        let (handle, mut agent_rx) = Workspace::testing_stub_handle();
        ws.install_test_spawn_handle(handle);

        let _ = handle_spawn_project(&ws, "proj", SessionLaunchSettings::default());

        let Some(forge_primitives::AgentCommand::NewSession { launch_settings, .. }) =
            agent_rx.try_recv().ok()
        else {
            panic!("the cold spawn has to reach a launch for anything here to be observable");
        };
        assert_eq!(
            launch_settings.get("engine"),
            Some(&serde_json::json!({
                "engine": "forge",
                "scope": { "kind": "default" },
            })),
            "the launch carries the built-in with the fact that no key chose it, so a \
             missing binary can say so",
        );

        // The header names nothing: the record filters the built-in out,
        // and this seat runs the built-in `forge` engine.
        let recorded = ws
            .domain_session_for(&crate::SessionSlot::orchestrator("TestOrg", "proj"))
            .expect("the cold spawn registered the seat")
            .lock()
            .configured_engine;
        assert_eq!(
            recorded, None,
            "a spawn that resolved the built-in records no engine, so the header adds no stamp",
        );
    }

    /// A one-project config whose project carries `engine`, for the
    /// thread-spawn engine cases. The project path is not a git repo, so
    /// the spawn needs no worktree.
    fn write_thread_engine_config(dir: &std::path::Path, project_engine: Option<&str>) {
        let forge_dir = crate::config::ensure_forge_data_dir(dir).expect("forge dir");
        let engine_line =
            project_engine.map(|engine| format!("engine = \"{engine}\"\n")).unwrap_or_default();
        std::fs::write(
            forge_dir.join("forge.toml"),
            format!(
                r#"
[[orgs]]
name = "TestOrg"
accounts = ["acct-a"]

[[orgs.projects]]
name = "proj"
path = "/tmp/spawn-engine-arg"
{engine_line}model = "claude-sonnet-5"

[[accounts]]
display_name = "acct-a"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#
            ),
        )
        .expect("write forge.toml");
    }

    /// Spawn `port-hand` with `stated` as the engine argument and answer
    /// the engine block its child was handed, the seat's recorded engine,
    /// and the engine the thread's own row carries.
    ///
    /// **Through the command bus, not the handler directly.** `dispatch`
    /// is the only production route from the facade into
    /// `handle_spawn_thread`, and a `Command::SpawnThread` arm that dropped
    /// a field would leave every launch-level test green while the field
    /// never reached a spawn.
    async fn thread_engine_spawn(
        dir: &std::path::Path,
        stated: Option<forge_agent::client::Engine>,
    ) -> (
        Option<serde_json::Value>,
        Option<forge_agent::client::Engine>,
        Option<forge_agent::client::Engine>,
    ) {
        let ws = std::sync::Arc::new(
            Workspace::new_for_test(dir.to_owned()).expect("boot from the fixture"),
        );
        ws.seed_test_ready_account("acct-a");
        let key = ws.list_projects().into_iter().find(|v| v.name == "proj").expect("project").key;
        let (handle, mut agent_rx) = Workspace::testing_stub_handle();
        ws.install_test_spawn_handle(handle);
        let (tx, rx) = tokio::sync::oneshot::channel();
        ws.dispatch(crate::protocol::Command::SpawnThread {
            project_key: key.clone(),
            label: "port-hand".to_owned(),
            charter: "charter".to_owned(),
            spawned_by: SessionSlot::orchestrator("TestOrg", "proj"),
            resume_existing: None,
            kick: None,
            resume_kick: None,
            interactive: false,
            mcp_families: None,
            cwd: None,
            engine: stated,
            from_boot_respawn: false,
            return_to: Some(tx),
        })
        .expect("the dispatch routes");
        rx.await.expect("reply channel").expect("the spawn is admitted");
        let Some(forge_primitives::AgentCommand::NewSession { launch_settings, .. }) =
            agent_rx.try_recv().ok()
        else {
            panic!("the thread spawn has to reach a launch");
        };
        let recorded = ws
            .domain_session_for(&SessionSlot::thread("TestOrg", "proj", "port-hand"))
            .expect("the spawn registered the seat")
            .lock()
            .configured_engine;
        let row = ws
            .stored_thread_row(&key, "port-hand")
            .expect("read the thread's row")
            .and_then(|row| row.engine);
        (launch_settings.get("engine").cloned(), recorded, row)
    }

    /// The spawn's own `engine` argument outranks the project's key and is
    /// written on the thread's row - which is what makes a later resume, heal
    /// or restart land back on the same binary. An absent argument falls
    /// through to the project's key with the scope that chose it, and a
    /// stated `cli` is a value rather than an omission even when the project
    /// names the built-in port.
    #[tokio::test]
    async fn a_spawn_engine_resolves_argument_then_project() {
        use forge_agent::client::Engine;

        struct Case {
            launch_msg: &'static str,
            project: &'static str,
            stated: Option<Engine>,
            launch: serde_json::Value,
            recorded: Option<Engine>,
            recorded_msg: &'static str,
            row: Option<Engine>,
            row_msg: &'static str,
        }
        let cases = [
            Case {
                launch_msg: "a stated engine reaches the child although the project names another",
                project: "cli",
                stated: Some(Engine::Cli),
                launch: serde_json::json!({
                    "engine": "cli",
                    "scope": { "kind": "spawn_argument" },
                }),
                recorded: Some(Engine::Cli),
                recorded_msg: "and the seat records the engine it launched on",
                row: Some(Engine::Cli),
                row_msg: "the thread's row carries the choice, so a resume can resolve it",
            },
            Case {
                launch_msg: "the stated forge engine outranks the project's cli block",
                project: "cli",
                stated: Some(Engine::Forge),
                launch: serde_json::json!({
                    "engine": "forge",
                    "scope": { "kind": "spawn_argument" },
                }),
                recorded: None,
                recorded_msg: "and the built-in is not stamped on the seat",
                row: Some(Engine::Forge),
                row_msg: "the thread's row still carries the stated choice",
            },
            Case {
                launch_msg: "the project's key reaches a thread whose spawn stated nothing",
                project: "cli",
                stated: None,
                launch: serde_json::json!({
                    "engine": "cli",
                    "scope": { "kind": "project", "org": "TestOrg", "project": "proj" },
                }),
                recorded: Some(Engine::Cli),
                recorded_msg: "the seat records the project's cli engine",
                row: None,
                row_msg: "nothing was stated, so the row records nothing",
            },
            Case {
                launch_msg: "the project's forge key reaches the child with the key that chose it",
                project: "forge",
                stated: None,
                launch: serde_json::json!({
                    "engine": "forge",
                    "scope": { "kind": "project", "org": "TestOrg", "project": "proj" },
                }),
                recorded: None,
                recorded_msg: "and the built-in draws no engine stamp on the seat",
                row: None,
                row_msg: "nothing was stated, so the row records nothing",
            },
            Case {
                launch_msg: "the stated CLI is the non-default, so its block reaches the child",
                project: "forge",
                stated: Some(Engine::Cli),
                launch: serde_json::json!({
                    "engine": "cli",
                    "scope": { "kind": "spawn_argument" },
                }),
                recorded: Some(Engine::Cli),
                recorded_msg: "the seat records the CLI, not the project's built-in port",
                row: Some(Engine::Cli),
                row_msg: "and the explicit CLI is stored, so a project that moves to `forge` \
                          cannot pull the thread along",
            },
        ];
        for case in cases {
            let dir = tempfile::tempdir().expect("tempdir");
            write_thread_engine_config(dir.path(), Some(case.project));
            let (launch, recorded, row) = thread_engine_spawn(dir.path(), case.stated).await;
            assert_eq!(launch, Some(case.launch), "{}", case.launch_msg);
            assert_eq!(recorded, case.recorded, "{} ({})", case.recorded_msg, case.launch_msg);
            assert_eq!(row, case.row, "{} ({})", case.row_msg, case.launch_msg);
        }
    }

    /// A resume resolves the engine the thread's row records, not the key
    /// the project names now: a thread spawned with `forge` whose project
    /// moved to `cli` comes back on `claude-headless`.
    #[tokio::test]
    async fn a_resume_keeps_the_threads_recorded_engine_after_the_key_moves() {
        use forge_agent::client::Engine;

        let dir = tempfile::tempdir().expect("tempdir");
        write_thread_engine_config(dir.path(), Some("forge"));
        let ws = std::sync::Arc::new(
            Workspace::new_for_test(dir.path().to_owned()).expect("boot from the fixture"),
        );
        ws.seed_test_ready_account("acct-a");
        let key = ws.list_projects().into_iter().find(|v| v.name == "proj").expect("project").key;
        // What a spawn with `engine = "forge"` leaves behind: the row is
        // the thread's durable handle to the binary it was spawned with.
        ws.record_thread_row(
            &key,
            "port-hand",
            "550e8400-e29b-41d4-a716-446655440042",
            "charter",
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
            Some(Engine::Forge),
        )
        .expect("seed the thread's row");

        // The project's key moves after the spawn.
        write_thread_engine_config(dir.path(), Some("cli"));
        ws.reload_config().expect("the edited config loads");

        let (handle, mut agent_rx) = Workspace::testing_stub_handle();
        ws.install_test_spawn_handle(handle);
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle_spawn_thread(
            &ws,
            key.clone(),
            ThreadSpawnArgs {
                label: "port-hand".to_owned(),
                charter: "charter".to_owned(),
                kick: None,
                resume_kick: None,
                interactive: false,
                mcp_families: None,
                cwd: None,
                engine: None,
            },
            SessionSlot::orchestrator("TestOrg", "proj"),
            Some("550e8400-e29b-41d4-a716-446655440042"),
            false,
            tx,
        );
        rx.await.expect("reply channel").expect("the resume is admitted");

        let Some(forge_primitives::AgentCommand::ResumeSession { launch_settings, .. }) =
            agent_rx.try_recv().ok()
        else {
            panic!("the resume has to reach a launch");
        };
        assert_eq!(
            launch_settings.get("engine"),
            Some(&serde_json::json!({
                "engine": "forge",
                "scope": { "kind": "spawn_argument" },
            })),
            "the row's forge engine outranks the project's new cli key, so no cli block \
             reaches the child",
        );
        assert_eq!(
            ws.domain_session_for(&SessionSlot::thread("TestOrg", "proj", "port-hand"))
                .expect("the resume registered the seat")
                .lock()
                .configured_engine,
            None,
            "and the seat records no engine, because it came back on the built-in",
        );
        // The row is re-written from the engine this resume RESOLVED, not
        // from the argument it did not state: writing the raw argument
        // would erase the durable choice while the launch above still
        // looked right.
        let row = ws
            .stored_thread_row(&key, "port-hand")
            .expect("read the thread's row")
            .expect("the thread's row is there");
        assert_eq!(row.engine, Some(Engine::Forge), "the row keeps the engine the resume resolved");
    }

    /// A resume that states an engine revises the thread's record: the
    /// stated value wins over the row's, and `cli` states the CLI even
    /// though the project and the row both name the built-in port.
    #[tokio::test]
    async fn a_resume_that_states_an_engine_revises_the_row() {
        use forge_agent::client::Engine;

        let dir = tempfile::tempdir().expect("tempdir");
        write_thread_engine_config(dir.path(), Some("forge"));
        let ws = std::sync::Arc::new(
            Workspace::new_for_test(dir.path().to_owned()).expect("boot from the fixture"),
        );
        ws.seed_test_ready_account("acct-a");
        let key = ws.list_projects().into_iter().find(|v| v.name == "proj").expect("project").key;
        let resuming = "550e8400-e29b-41d4-a716-446655440042";
        ws.record_thread_row(
            &key,
            "port-hand",
            resuming,
            "charter",
            None,
            None,
            false,
            crate::threads::ThreadTree { is_git_repo: false, cwd: None },
            None,
            Some(Engine::Forge),
        )
        .expect("seed the thread's row");

        let (handle, mut agent_rx) = Workspace::testing_stub_handle();
        ws.install_test_spawn_handle(handle);
        let (tx, rx) = tokio::sync::oneshot::channel();
        ws.dispatch(crate::protocol::Command::SpawnThread {
            project_key: key.clone(),
            label: "port-hand".to_owned(),
            charter: "charter".to_owned(),
            spawned_by: SessionSlot::orchestrator("TestOrg", "proj"),
            resume_existing: Some(resuming.to_owned()),
            kick: None,
            resume_kick: None,
            interactive: false,
            mcp_families: None,
            cwd: None,
            engine: Some(Engine::Cli),
            from_boot_respawn: false,
            return_to: Some(tx),
        })
        .expect("the dispatch routes");
        rx.await.expect("reply channel").expect("the resume is admitted");

        let Some(forge_primitives::AgentCommand::ResumeSession { launch_settings, .. }) =
            agent_rx.try_recv().ok()
        else {
            panic!("the resume has to reach a launch");
        };
        assert_eq!(
            launch_settings.get("engine"),
            Some(&serde_json::json!({
                "engine": "cli",
                "scope": { "kind": "spawn_argument" },
            })),
            "a stated cli sets the engine block the project and row would not have set",
        );
        let row = ws
            .stored_thread_row(&key, "port-hand")
            .expect("read the thread's row")
            .expect("the thread's row is there");
        assert_eq!(
            row.engine,
            Some(Engine::Cli),
            "the stated engine replaces the one the row held",
        );
    }

    /// An orchestrator's settings carry no denial of their own, so the call adds
    /// the flag. `--disallowedTools` used to be a thread-only flag, and a
    /// orchestrator kept the CLI's tools.
    #[test]
    fn the_denial_adds_the_flag_when_there_is_none() {
        let mut settings = SessionLaunchSettings::default();
        apply_blocked_tools(&mut settings, crate::protocol::SessionKind::Orchestrator, true);
        let list = disallowed_tools_value(&settings.extra_args);
        for tool in REPLACED {
            assert!(
                list.split(',').any(|name| name == tool),
                "{tool} must be denied to an orchestrator; got {list:?}",
            );
        }
        assert!(
            !list.contains("EnterWorktree") && !list.contains("ExitWorktree"),
            "an orchestrator still hops worktrees; got {list:?}",
        );
        assert!(
            !list.contains("AskUserQuestion"),
            "an orchestrator is exactly the session that must be able to ask; got {list:?}",
        );
    }

    /// A session whose settings already carry denials - a thread's, which
    /// hold the worktree tools in the same value - gains the names it does
    /// not already have inside that value rather than a second
    /// `--disallowedTools` flag for the CLI to reconcile. A name both
    /// writers know lands once.
    #[test]
    fn the_denial_merges_into_a_list_that_is_already_there() {
        let mut settings = SessionLaunchSettings {
            extra_args: build_thread_extra_args(false, "reviewer", false),
            ..SessionLaunchSettings::default()
        };
        apply_blocked_tools(&mut settings, crate::protocol::SessionKind::Thread, false);
        let flags =
            settings.extra_args.iter().filter(|(flag, _)| flag == "disallowedTools").count();
        assert_eq!(flags, 1, "one flag, not two; got {:?}", settings.extra_args);
        let list = disallowed_tools_value(&settings.extra_args);
        for tool in REPLACED {
            assert_eq!(
                list.split(',').filter(|name| *name == tool).count(),
                1,
                "{tool} appears once; got {list:?}",
            );
        }
        assert!(list.contains("EnterWorktree"), "the thread's own denial survives; got {list:?}");
    }

    /// A `--disallowedTools` entry with no value is still an entry: the
    /// names go into it rather than a second flag being pushed beside it.
    #[test]
    fn the_denial_fills_a_valueless_entry_rather_than_adding_a_second_flag() {
        let mut settings = SessionLaunchSettings {
            extra_args: vec![("disallowedTools".to_owned(), None)],
            ..SessionLaunchSettings::default()
        };
        apply_blocked_tools(&mut settings, crate::protocol::SessionKind::Orchestrator, true);
        assert_eq!(
            settings.extra_args.len(),
            1,
            "the entry that is there is filled, not duplicated: {:?}",
            settings.extra_args,
        );
        let list = disallowed_tools_value(&settings.extra_args);
        for tool in REPLACED {
            assert!(
                list.split(',').any(|name| name == tool),
                "{tool} must be denied; got {list:?}",
            );
        }
        assert!(
            !list.starts_with(','),
            "a filled entry carries no leading separator; got {list:?}"
        );
    }

    /// A thread closed while it was still spawning drops whatever was buffered
    /// for it. The claim was still in flight, so the close's expiry releases
    /// it for the sweep to re-offer - the recorded retry rather than a silent
    /// loss.
    #[test]
    fn close_thread_records_the_delivery_parked_for_its_label() {
        let (workspace, _rx) = Workspace::testing_stub();
        workspace.seed_test_project("forge", "/tmp/close-parked");
        let project = workspace
            .list_projects()
            .into_iter()
            .find(|v| v.name == "forge")
            .expect("seeded project")
            .key;
        // Teardown expires the parked bucket by the entry's slot, so the
        // fixture carries the one production derives for this thread.
        let thread_key = SessionSlot::thread("TestOrg", "forge", "reviewer");
        let mut entry = fake_thread_entry("reviewer", "thread-1");
        entry.slot = thread_key.clone();
        workspace.insert_live_thread(&project, entry);
        workspace.register_domain_session(thread_key.clone(), None);
        workspace.park_slack_for_test(&thread_key, vec![slack_msg("buffered while spawning")]);

        handle_close_thread(&workspace, &project, "reviewer");

        assert_eq!(
            workspace.parked_by_slot.lock().get(&thread_key).map_or(0, |parked| parked.slack.len()),
            0,
            "the closed thread's parked delivery is recorded, not left for a later session",
        );
    }
}

#[cfg(test)]
mod orchestrator_charter_tests {
    use super::*;

    /// An orchestrator with no charter set gets the bundled one.
    #[test]
    fn orchestrator_without_a_charter_gets_the_bundled_one() {
        let mut settings = SessionLaunchSettings::default();
        apply_orchestrator_charter(&mut settings);
        assert_eq!(settings.charter.as_deref(), Some(DEFAULT_ORCHESTRATOR_CHARTER));
    }

    /// An already-set charter (a thread spawn's inline persona) is
    /// never overwritten - the guard short-circuits first.
    #[test]
    fn existing_charter_is_preserved_not_overwritten() {
        let mut settings = SessionLaunchSettings {
            charter: Some("pre-existing".into()),
            ..SessionLaunchSettings::default()
        };
        apply_orchestrator_charter(&mut settings);
        assert_eq!(settings.charter.as_deref(), Some("pre-existing"));
    }

    /// A teaching's lesson reaches the project's next orchestrator: the notes are
    /// appended to the charter at spawn, one per class, and an empty set
    /// adds no empty section.
    #[test]
    fn an_orchestrators_charter_carries_the_projects_policy_notes() {
        let mut settings = SessionLaunchSettings::default();
        apply_orchestrator_charter(&mut settings);
        let note = crate::store::policy::PolicyNote {
            id: "n1".to_owned(),
            project_name: "forge".to_owned(),
            class: "pre-push-suite".to_owned(),
            text: "run the full suite before pushing".to_owned(),
            source_task: "t-1".to_owned(),
            at: std::time::SystemTime::UNIX_EPOCH,
        };
        append_policy_notes(&mut settings, std::slice::from_ref(&note));
        let charter = settings.charter.expect("the orchestrator keeps its charter");
        assert!(charter.contains("## The project's policy notes"), "the section is named");
        assert!(
            charter.contains("- **pre-push-suite**: run the full suite before pushing"),
            "the note is read as its own rule: {charter}",
        );

        let mut bare = SessionLaunchSettings::default();
        apply_orchestrator_charter(&mut bare);
        append_policy_notes(&mut bare, &[]);
        assert!(
            !bare.charter.expect("charter").contains("policy notes"),
            "an empty set adds no section",
        );
    }

    /// The board bullets above say how a row is worked; the sweep has its
    /// own paragraph below them. That paragraph is pinned byte for byte, so
    /// nothing can be added, removed or qualified inside it. The rest of the
    /// board section is then scanned as a net for a cron call, a cron
    /// parameter or a cron expression: candidate windows are parsed with
    /// forge's own validator, so the net accepts exactly what a session
    /// could schedule - names, ranges and aliases included. It is a net,
    /// not a closure: prose naming no tool, parameter or expression cannot
    /// be told apart from advice. The charter's one-shot `cron__create`
    /// advice sits above that section, so the scan leaves it alone.
    #[test]
    fn the_charter_carries_the_board_sweep() {
        const SWEEP: &str = "**Sweep the board at the start of every session, when the drive nudges you, and on demand.** Run forge-board-sweep for the sweep. The drive speaks when you have stopped with work on the board - a row you hold in progress, ready and unowned work, a row blocked on your answer or on one of yours, every row waiting on the user, a dependency or a resource, a live thread holding nothing, an idle thread whose row has not moved, or an in-flight row no live owner is moving - carrying those facts and one ask: continue, hand off, or say why for each, because every unparked, unsnoozed waiting row is answered, advanced or re-surfaced, and every user ask past its waiting period (parked or not, snoozed or not) whose default is `escalate` or `reask`, or whose acknowledgement the drive names as forgotten, has its holding seat put the question to the user directly and record the answer, never merely annotated; a hand-over wait is held only to its cut's merge or close. First `cron__list` and delete any sweep cron an older version of this charter had you create (`cron__delete`) - it keeps firing its sweep prompt into this session until it is removed. Never create a standing sweep cron. End every sweep with the next three orchestrator-owned backlog rows, each with one line on why it comes next; they are proposals, not dispatches, and only you start a thread on one.";
        const CLEANUP: &str = "First `cron__list` and delete any sweep cron an older version of \
             this charter had you create (`cron__delete`)";
        const REASON: &str =
            "it keeps firing its sweep prompt into this session until it is removed";

        let section = board_section();
        assert!(
            section.contains("**Sweep the board"),
            "the sweep paragraph belongs in the board section, not elsewhere",
        );
        assert_eq!(
            DEFAULT_ORCHESTRATOR_CHARTER.matches("**Sweep the board").count(),
            1,
            "the charter carries exactly one sweep paragraph",
        );
        let sweep_at = section
            .find("**Sweep the board")
            .expect("the sweep paragraph belongs in the board section");
        let tail = &section[sweep_at..];
        let sweep_paragraph = &tail[..tail.find("\n\n").unwrap_or(tail.len())];
        assert_eq!(
            sweep_paragraph, SWEEP,
            "the sweep paragraph is pinned byte for byte: nothing added, removed or qualified",
        );
        assert!(
            section.contains(
                "answer every `kind: orchestrator` wait - reply to its thread with the answer \
                 and move the row off waiting"
            ),
            "the sweep answers an answer wait and leaves a hand-over wait: {section}",
        );

        for (clause, why) in [
            (CLEANUP, "the old standing entry is removed, not only forbidden"),
            (REASON, "the reason the cleanup is owed"),
            ("Run forge-board-sweep for the sweep.", "the sweep names its skill"),
            (
                "when you have stopped with work on the board - a row you hold in progress, \
                 ready and unowned work, a row blocked on your answer or on one of yours, \
                 every row waiting on the user, a dependency or a resource, a live thread \
                 holding nothing, an idle thread whose row has not moved, or an in-flight row \
                 no live owner is moving",
                "the drive's triggers",
            ),
            (
                "because every unparked, unsnoozed waiting row is answered, advanced or \
                 re-surfaced, and every user ask past its waiting period (parked or not, \
                 snoozed or not) whose default is `escalate` or `reask`, or whose \
                 acknowledgement the drive names as forgotten, has its holding seat put the \
                 question to the user directly and record the answer, never merely annotated; \
                 a hand-over wait is held only to its cut's merge or close",
                "the demand on every waiting row",
            ),
            (
                "carrying those facts and one ask: continue, hand off, or say why for each",
                "the nudge's content and its one ask",
            ),
            (
                "End every sweep with the next three orchestrator-owned backlog rows",
                "the next-pick rule",
            ),
            ("each with one line on why it comes next", "each pick says why it comes next"),
            ("they are proposals, not dispatches", "a pick is not a dispatch"),
            (
                "advance every unparked dependency or resource wait - move its blocker or \
                 blockers or its resource, or say why it stays",
                "every wait kind has a door",
            ),
            ("attest a look the user already gave", "the look park"),
            (
                "withdraw a moot ask (`tasks__update` canceled, its `detail` a reason the row \
                 does not already carry)",
                "the withdraw door, and the new-reason requirement",
            ),
            (
                "park a wait the user deferred (`parked: true`, after a fresh waiting period is \
                 stated with `tasks__update` `parked: false` and the new `due`/`default` when \
                 the user deferred again)",
                "the park door",
            ),
            (
                "or re-raise a user wait (an ask or a look) with `tasks__raise`; give a user \
                 ask carrying no `due` one with `tasks__update` (for a parked ask, state \
                 `parked: false` with the new `due`/`default` and park it again); and once a \
                 user ask's waiting period has passed (its `due` has run, parked or not, \
                 snoozed or not) and the ask is still unanswered, its default runs: on \
                 `escalate` or `reask`, or when the drive names an acknowledgement as \
                 forgotten, the holding seat puts the question to the user directly with \
                 `AskUserQuestion` and records the answer on the row, and `expire` ends the \
                 row canceled",
                "the decision door",
            ),
            (
                "close every epic reading `to_close`, a `verify: user` root parking on the look \
                 first and then being attested",
                "the epic close, including the gate's park-then-attest order",
            ),
            ("dispatch the next ready and unowned row", "the dispatch pick"),
            (
                "report one line: attested, withdrawn, parked, answered, asked directly, held, \
                 advanced, closed, dispatched, and the waits re-raised to the user",
                "the sweep answers in one line",
            ),
        ] {
            assert!(
                DEFAULT_ORCHESTRATOR_CHARTER.contains(clause),
                "the orchestrator charter does not carry the board sweep ({why}): {clause}",
            );
        }
        assert!(
            !SWEEP.contains("raised as a user ask"),
            "the retired raised-as-a-user-ask demand must not come back",
        );

        // The two pinned sentences carry the cron tool names by necessity,
        // so they are cut out before the net runs over what is left.
        let cleanup_sentence = format!("{CLEANUP} - {REASON}.");
        let without_cleanup = section.replacen(&cleanup_sentence, "", 1);
        assert_ne!(
            without_cleanup, section,
            "the pinned cleanup sentence is one sentence: {cleanup_sentence}",
        );
        let prohibition = "Never create a standing sweep cron.";
        let rest = without_cleanup.replacen(prohibition, "", 1);
        assert_ne!(rest, without_cleanup, "the pinned prohibition is one sentence: {prohibition}");
        if let Some((marker, at)) = cron_marker(&rest) {
            let near = context_around(&rest, at);
            panic!("the board section carries {marker:?} near: {near}");
        }

        let creations: Vec<usize> =
            DEFAULT_ORCHESTRATOR_CHARTER.match_indices("cron__create").map(|(at, _)| at).collect();
        let sites = if creations.is_empty() {
            "none".to_owned()
        } else {
            creations
                .iter()
                .map(|&at| context_around(DEFAULT_ORCHESTRATOR_CHARTER, at))
                .collect::<Vec<_>>()
                .join(" | ")
        };
        assert_eq!(
            creations.len(),
            3,
            "the charter's cron creations are the report-only one-shot, the project's own \
             schedule line, and the GitHub rate-limit wake; found {} at: {sites}",
            creations.len(),
        );
        let (before_rate_limit, rate_limit) = DEFAULT_ORCHESTRATOR_CHARTER
            .split_once("The GitHub API limit is 5,000 requests an hour per user")
            .expect("the GitHub rate-limit paragraph is present");
        assert!(
            before_rate_limit
                .contains("schedule a report-only `cron__create` one-shot (`run_once_at`)"),
            "the report-only one-shot is one of the three creations",
        );
        assert!(
            before_rate_limit
                .contains("create them with `cron__create`, act on each fire, and open a thread"),
            "the project's own schedules are another creation",
        );
        assert!(
            rate_limit.contains("`cron__create` one-shot (`run_once_at`)"),
            "the GitHub rate-limit wake is the third report-only creation",
        );
    }

    /// The net's own machinery, proved away from the charter: the charter
    /// carries none of these markers today, so a detector that stopped
    /// matching, or a scan that stopped lowercasing, would leave every
    /// assertion above green. The expressions are the forms forge's own
    /// validator accepts - wildcards, names, ranges and aliases.
    #[test]
    fn the_board_section_net_catches_cron_markers() {
        for (text, why) in [
            ("`*/30 * * * *`.", "a backtick-wrapped expression ending in a period"),
            ("0 6 * * 1", "five plain fields"),
            ("(0 9 * * 1)", "a parenthesised expression"),
            ("0 9 * * MON", "a day name"),
            ("0 9 * * MON-FRI", "a day range"),
            ("@daily", "an alias"),
        ] {
            assert!(cron_expression(text).is_some(), "{text} is a cron expression ({why})");
        }
        assert!(
            cron_marker("Create a CRON job each morning").is_some(),
            "the scan lowercases, so a capitalised CRON is caught",
        );
        assert_eq!(trim_cron_token("`0`."), "0", "backticks and a period are trimmed");
        assert_eq!(trim_cron_token("`1`,"), "1", "backticks and a comma are trimmed");
        assert_eq!(trim_cron_token("(2);"), "2", "parentheses and a semicolon are trimmed");
        assert_eq!(cron_expression("word"), None, "prose is not a cron expression");
    }

    /// The board section, from its heading to the next top-level heading.
    fn board_section() -> &'static str {
        let start = DEFAULT_ORCHESTRATOR_CHARTER
            .find("## Keep the task board")
            .expect("the board section heading `## Keep the task board` is present");
        let tail = &DEFAULT_ORCHESTRATOR_CHARTER[start..];
        let end = tail.find("\n## ").unwrap_or(tail.len());
        &tail[..end]
    }

    /// The first cron marker the board-section net recognises in `text`: a
    /// cron word, a `wake:` parameter or a cron expression. The haystack is
    /// lowercased with the ASCII-only form on purpose - it preserves byte
    /// offsets, so the failure context can be sliced out of the original
    /// text.
    fn cron_marker(text: &str) -> Option<(String, usize)> {
        let haystack = text.to_ascii_lowercase();
        for token in ["cron", "wake:"] {
            if let Some(at) = haystack.find(token) {
                return Some((token.to_owned(), at));
            }
        }
        cron_expression(&haystack).map(|at| ("cron expression".to_owned(), at))
    }

    /// A whitespace-separated token with the punctuation prose wraps a
    /// schedule in: code-span ticks, a trailing period or comma, parentheses,
    /// semicolons and quotes.
    fn trim_cron_token(word: &str) -> &str {
        word.trim_matches(['`', '.', ',', '(', ')', ';', '"', '\''])
    }

    /// The byte offset of the first cron expression the board-section net
    /// recognises in `text`: every window of five whitespace-separated
    /// tokens, and every `@`-prefixed token, is stripped of its wrapping
    /// punctuation and handed to forge's own validator, so the net accepts
    /// exactly what `cron__create` would - names, ranges, aliases and all -
    /// and nothing else by construction. A numeric run such as `2 3 4 5 6`
    /// parses too; that is the trade for using the real validator, it fails
    /// loudly, and the board section carries no such run.
    fn cron_expression(text: &str) -> Option<usize> {
        let mut tokens: Vec<(usize, &str)> = Vec::new();
        let mut cursor = 0;
        for word in text.split_whitespace() {
            let at = cursor + text[cursor..].find(word)?;
            cursor = at + word.len();
            let trimmed = trim_cron_token(word);
            if !trimmed.is_empty() {
                tokens.push((at, trimmed));
            }
        }
        for (at, token) in &tokens {
            if token.starts_with('@')
                && forge_tools::cron::schedule::validate_cron_expr(token).is_ok()
            {
                return Some(*at);
            }
        }
        for window in tokens.windows(5) {
            let expr = window.iter().map(|(_, word)| *word).collect::<Vec<_>>().join(" ");
            if forge_tools::cron::schedule::validate_cron_expr(&expr).is_ok() {
                return Some(window[0].0);
            }
        }
        None
    }

    /// A window of `text` around `at`, so a failure names the lineage
    /// without dumping the whole charter.
    fn context_around(text: &str, at: usize) -> &str {
        let start = text[..at].char_indices().rev().nth(60).map_or(0, |(i, _)| i);
        let end = text[at..].char_indices().nth(120).map_or(text.len(), |(i, _)| at + i);
        &text[start..end]
    }
}
