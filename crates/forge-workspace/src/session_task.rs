//! Per-session actor. Owns one `Arc<AgentHandle>`'s event drain
//! (`AgentHandle::take_events`) plus a per-session `Command`
//! receiver. Translates each [`AgentEvent`] into the matching
//! [`SessionUpdate`] envelope and emits onto the workspace-wide
//! fan-out, which hands one update to every subscriber. Mutates
//! [`DomainSession`] inline before each
//! emit so workspace-side projections stay current.
//!
//! `SessionTask::run` is the sole consumer of the AgentHandle event
//! stream.

use std::sync::Arc;

use forge_agent::AgentHandle;
use forge_agent::client::AgentEvent;
use forge_primitives::SessionId;

use parking_lot::Mutex;
use tokio::sync::mpsc;
use tracing::Instrument;

use crate::SessionSlot;
use crate::domain_session::{DomainSession, PendingAutoContinue};
use crate::handoff;
use crate::protocol::{
    Command, NoticeSeverity, PendingInteractionSlot, PromptSource, SessionUpdate,
};
use crate::update_fanout::UpdateFanout;

pub(crate) struct SessionTask {
    pub(crate) key: SessionSlot,
    pub(crate) handle: Arc<AgentHandle>,
    pub(crate) command_rx: mpsc::UnboundedReceiver<Command>,
    pub(crate) domain: Arc<Mutex<DomainSession>>,
    pub(crate) update_tx: UpdateFanout,
    /// Tracks whether the first `Connected` has been emitted. The
    /// second-and-beyond Connected on the same task drives
    /// `SessionUpdate::SessionReplaced` instead (covers `/new`,
    /// login, logout flows).
    pub(crate) connected_once: bool,
    /// Weak reference to the parent [`crate::Workspace`]. Used inside
    /// [`Self::translate_event`]'s `Connected` arm to call back into
    /// `Workspace::record_connected_session`
    /// so the project catalog stays current as freshly-spawned
    /// sessions reach Connected. `Weak` avoids the Workspace<->Task
    /// reference cycle (Workspace holds Task's command_tx; Task
    /// holds Workspace).
    pub(crate) workspace: std::sync::Weak<crate::Workspace>,
    /// Compactions this run has crossed, for the handoff policy's
    /// `after_compactions` backstop.
    pub(crate) compaction_count: u32,
    /// The handoff this session arrived by, while its first ten turns are
    /// measured. `None` for a session that arrived another way - the counts
    /// exist to tune the trigger, and a session nobody handed to has
    /// nothing to compare against.
    pub(crate) successor: Option<handoff::SuccessorWatch>,
    /// Fires as this task drops - after `run`'s exit path has disconnected
    /// the subprocess (waited it out up to the close-wait budget, then
    /// SIGKILLed it) - so a despawn can hold its worktree removal until
    /// the session's own child is reaped. Held for every exit, early
    /// returns and panics included, so a waiter never hangs on a task that
    /// ended some other way.
    pub(crate) teardown_done: Option<tokio::sync::watch::Sender<bool>>,
}

/// The handoff an abort is armed for, and whether it owns a turn.
///
/// **One fact, not a caller's bool.** A deadline is armed for one judgment
/// prompt and has nothing to do once the CLI started it or the handoff was
/// settled, which the guard re-evaluates under the handles and domain locks.
/// `Deadline` and `Unstarted` end the committed turn their judgment prompt's
/// dispatch opened; `AlreadyServed` ends none, because the cancelled
/// `Result`'s fold already served it, and any commit the guard finds then
/// belongs to a newer prompt. `Unstarted` is a prompt the reader cancelled or
/// the CLI rejected before it started; `AlreadyServed` is the cancelled-Result
/// path.
#[derive(Clone, Copy)]
enum HandoffSettlement<'a> {
    /// The deadline for `judgment_uuid`: settle only while the handoff still
    /// awaits it and the CLI has not started it.
    Deadline { judgment_uuid: &'a str },
    /// `judgment_uuid` was cancelled or settled before it ran.
    Unstarted { judgment_uuid: &'a str },
    /// The cancelled Result's fold already served `judgment_uuid`'s turn.
    AlreadyServed { judgment_uuid: &'a str },
}

impl SessionTask {
    /// Release the seat on a pre-connect exit. The failed attempt is recorded
    /// while this task still owns the seat - the ownership re-check and the
    /// insert atomic under the pool lock - and before the slot is released,
    /// so a spawn that registers before the fenced clear consumes the record
    /// and clears at registration, while a successor registered first makes
    /// the record a no-op. The record is an idempotent set insert shared
    /// with Drop; the clear itself stays fenced on a live successor.
    fn release_pre_connect_exit(&self, workspace: &crate::Workspace) {
        if !self.connected_once {
            workspace.record_failed_pre_connect_attempt_if_current(
                &self.key,
                self.teardown_done.as_ref(),
                &self.handle,
            );
        }
        let released = workspace.release_session_if_current(&self.key, &self.handle);
        #[cfg(any(test, feature = "testing"))]
        if released
            && !self.connected_once
            && let Some(probe) = workspace.pre_connect_release_probe.lock().clone()
        {
            probe();
        }
        if released && !self.connected_once {
            workspace.clear_vault_seat_approvals_after_failed_attempt(&self.key);
        }
    }

    pub(crate) async fn run(mut self) {
        tracing::debug!(
            target: "forge_workspace::session_task",
            slot = %self.key.display(),
            "session task started"
        );
        // Take the agent's event receiver. The bridge seeds it on
        // spawn; if it's already been taken (future refactor double-
        // tapping), surface as ConnectionFailed + return.
        let Some(mut event_rx) = self.handle.take_events() else {
            tracing::error!(
                target: "forge_workspace::session_task",
                slot = %self.key.display(),
                "AgentHandle::take_events returned None; session task aborting"
            );
            self.emit(SessionUpdate::ConnectionFailed {
                key: self.key.clone(),
                message: "agent event receiver unavailable".to_owned(),
            });
            // The task never reached a connect, so the seat's attempt ends
            // here: record the failed attempt, release what this task owns
            // and clear its cached vault approvals, fenced on the same handle
            // identity as the ConnectionFailed arm.
            if let Some(workspace) = self.workspace.upgrade() {
                self.release_pre_connect_exit(&workspace);
            }
            return;
        };

        // Forge-side display_name is known the instant the workspace
        // picks an account. Emit ForgeAccountIdentity now so welcome
        // rendering shows the right label from the first frame.
        if let Some(display_name) = self.handle.display_name() {
            self.emit(SessionUpdate::ForgeAccountIdentity { key: self.key.clone(), display_name });
        }

        loop {
            tokio::select! {
                maybe_event = event_rx.recv() => {
                    let Some(event) = maybe_event else { break; };
                    let event = self.declared_models_for_session(event);
                    if !self.translate_event(event) {
                        break;
                    }
                }
                maybe_cmd = self.command_rx.recv() => {
                    let Some(cmd) = maybe_cmd else { break; };
                    self.execute_command(cmd);
                }
            }
        }
        tracing::info!(
            target: "forge_workspace::session_task",
            slot = %self.key.display(),
            "session task exiting (agent event channel closed)"
        );
        // The agent-event / command channel closed - this session's
        // subprocess is gone. Release it from the pool + command_senders
        // so a later cron fire / projects-pane click sees it as
        // not-running and re-spawns cleanly, instead of dispatching a
        // `Command::Prompt` to the now-closed channel (which fails with
        // `SessionClosed` and is silently dropped, quietly stopping
        // durable crons for the project). Guarded on handle identity so
        // a superseded task (its session re-spawned under the same key)
        // doesn't wipe its successor's live entries.
        if let Some(workspace) = self.workspace.upgrade() {
            // A channel that closes before the seat ever connected ends the
            // seat's attempt the way a failed spawn does: the failed attempt
            // is recorded before the release, and its cached vault approvals
            // go with it (fenced on a live successor). A deliberate release
            // already cleared them and took the pool entry, so nothing is
            // released there; a connected occupant's exit keeps them for heal.
            self.release_pre_connect_exit(&workspace);
        }
        // Take the bridge's client slot and run the SDK's graceful
        // shutdown. Without this, release / despawn / reader-death left
        // the `claude` subprocess (and its reader/writer/stderr tasks)
        // alive until forge exited - the bridge holds the `Client` and
        // `Client` has no `Drop` of its own.
        self.handle.disconnect().await;
    }

    /// Replace a Connected event's CLI-advertised `available_models`
    /// with the session's org's declared models before `translate_event`
    /// sees it (covering both the `Connected` and `SessionReplaced`
    /// emits). Synchronous - the rows are read from config, not fetched.
    fn declared_models_for_session(&self, event: AgentEvent) -> AgentEvent {
        let AgentEvent::Connected {
            session_id,
            cwd,
            current_model,
            available_models: _,
            mode,
            history_updates,
            compaction_count,
        } = event
        else {
            return event;
        };
        // Declared models replace discovery: the picker rows are the
        // org's accounts' declared models, authored in forge.toml.
        let (available_models, canonical_model) = match self.workspace.upgrade() {
            Some(workspace) => (
                workspace.declared_models_for_session(&self.key),
                workspace.canonical_model_for_session(&self.key),
            ),
            None => (Vec::new(), None),
        };
        // The project's declared model names the session: it is what
        // forge put in the launch settings' `model` and stamped as
        // `CLAUDE_CODE_SUBAGENT_MODEL`, and what every model-name
        // surface must show, rather than the id the engine resolved on its
        // own.
        let current_model = match canonical_model {
            Some(model) => forge_primitives::CurrentModel {
                requested_id: Some(model.clone()),
                display_name_short: model.clone(),
                display_name_long: model,
                ..current_model
            },
            None => current_model,
        };
        AgentEvent::Connected {
            session_id,
            cwd,
            current_model,
            available_models,
            mode,
            history_updates,
            compaction_count,
        }
    }

    /// Translate one `AgentEvent` into the matching `SessionUpdate`.
    /// Updates `DomainSession` in-place before each emit.
    ///
    /// Returns `true` to keep the run loop running; `false` when the
    /// event is terminal for this task and the loop must exit (so the
    /// exit path releases the session and disconnects the subprocess).
    pub(crate) fn translate_event(&mut self, event: AgentEvent) -> bool {
        // **A frame is stamped as it crosses, before either half reads it.**
        // The CLI stamps assistant frames and tool results and nothing else -
        // not the prompt that OPENS a turn, not a system frame, not the result
        // that ends one - so a page served those rows had no stamp to anchor a
        // running turn's clock on, and read 0.0s until an assistant frame
        // landed. The stamp is this task's own receipt: a frame that carries
        // one keeps it.
        let mut event = event;
        if let AgentEvent::SdkMessage { msg, .. } = &mut event {
            msg.stamp_if_absent(&crate::install::rfc3339_now());
        }
        // **A frame is attributed at the door, before either half reads it.**
        // The domain fold below reads the same parent a view does, and a task
        // frame the CLI sends unparented is indistinguishable from the seat's
        // own until this stamp names its card. One attribution here, and the
        // live-task hold and the chat's copy read one statement.
        if let AgentEvent::SdkMessage { msg, .. } = &mut event {
            self.attribute_dispatch(msg);
        }
        let connection_failed = matches!(&event, AgentEvent::ConnectionFailed { .. });
        let fatal_error = matches!(
            &event,
            AgentEvent::SdkMessage { msg: forge_primitives::Message::Error { .. }, .. }
        );
        // First, update DomainSession in-place.
        let nudge_armed;
        // Whether this event closed a turn normally, which is the one
        // boundary a handoff may act on. Captured here because the domain
        // lock is released before the handoff runs.
        let turn_completed;
        let turn_cancelled;
        let repo_nudge;
        let mut lost_prompts;
        let lost_claims;
        let judgment_prompt;
        {
            let mut guard = self.domain.lock();
            let moved = apply_event_to_domain(&mut guard, &event);
            nudge_armed = moved.nudge;
            repo_nudge = moved.repo_nudge;
            turn_completed = matches!(moved.turn_ended, Some(MovedTurnEnd::Complete { .. }));
            turn_cancelled = matches!(moved.turn_ended, Some(MovedTurnEnd::Cancelled));
            lost_prompts = moved.lost_prompts;
            lost_claims = moved.lost_claims;
            judgment_prompt = moved.judgment_prompt;
            // The two sets that move whole are announced from the scope the
            // fold wrote in, so what goes out is what the core now holds -
            // and only when the fold moved it.
            if moved.monitors {
                self.emit(SessionUpdate::MonitorsChanged {
                    key: self.key.clone(),
                    monitors: guard.monitors.clone(),
                });
            }
            if moved.background_tasks {
                self.emit(SessionUpdate::BackgroundTasksChanged {
                    key: self.key.clone(),
                    tasks: guard.task_rows(),
                });
            }
            if moved.commands {
                self.emit(SessionUpdate::SlashCommandsChanged {
                    key: self.key.clone(),
                    commands: guard.available_commands.clone(),
                });
            }
            if moved.agents {
                self.emit(SessionUpdate::SubagentsChanged {
                    key: self.key.clone(),
                    subagents: guard.available_agents.clone(),
                });
            }
            if moved.cards {
                self.emit(SessionUpdate::SubagentCardsChanged {
                    key: self.key.clone(),
                    cards: guard.cards_snapshot.clone(),
                });
            }
            if moved.processes {
                self.emit(SessionUpdate::ProcessesChanged {
                    key: self.key.clone(),
                    // The walk the store now holds, which the clear left
                    // empty: the shape a client draws no section from.
                    snapshot: forge_env::processes::ProcessSnapshot {
                        processes: Vec::new(),
                        scanned_at: std::time::SystemTime::now(),
                    },
                });
            }
            // **The Result's own row precedes its turn-end announcement.**
            // The transport's held conversation records a turn-end span as
            // the rows appended so far (`note_turn_end`), so the end frame
            // arriving first cut the terminating `result` frame out of every
            // settled delta and started the next turn's span inside the
            // previous turn. It is emitted here, once; the SdkMessage arm
            // below skips its own emit for `Message::Result`.
            if let AgentEvent::SdkMessage {
                msg: msg @ forge_primitives::Message::Result { .. },
                ..
            } = &event
            {
                self.emit(SessionUpdate::ChatAppended {
                    key: self.key.clone(),
                    msg: msg.clone(),
                    source: None,
                });
            }
            if let Some(ended) = &moved.turn_ended {
                match ended {
                    MovedTurnEnd::Complete { terminal_reason } => {
                        self.emit(SessionUpdate::TurnComplete {
                            key: self.key.clone(),
                            terminal_reason: terminal_reason.clone(),
                        });
                    }
                    MovedTurnEnd::Cancelled => {
                        self.emit(SessionUpdate::TurnCancelled { key: self.key.clone() });
                    }
                }
            }
        }
        // **The occupant's unsettled claims come back to the domain.** A
        // carried prompt's lifecycle still settles them, and a prompt that
        // ends releases by id; re-recording them is the backstop that leaves
        // nothing a vanished occupant held in flight (#3225, M2).
        if !lost_claims.is_empty() {
            let mut guard = self.domain.lock();
            for (uuid, claim) in lost_claims {
                guard.record_slack_claim(&uuid, claim);
            }
        }
        // The CLI reported a repository mutation: re-read the seat's tree on
        // the frame, and for a published change look the PR up again.
        if let Some(pr_stale) = repo_nudge
            && let Some(workspace) = self.workspace.upgrade()
        {
            if pr_stale {
                workspace.note_code_change_published(&self.key);
            } else {
                workspace.note_repository_activity(&self.key);
            }
        }
        // A handoff acts only on a turn boundary: never mid-turn, and never
        // on a transport-died one. A cancelled judgment turn is the reader
        // stopping the prompt the brief was coming from, which ends the
        // handoff rather than finishing it.
        if turn_completed {
            self.after_turn_ended();
        }
        if turn_cancelled {
            self.abort_cancelled_handoff();
        }

        // Mirror Connected into the project catalog so the Projects
        // pane's drilldown reflects newly-spawned sessions without
        // forcing a full disk re-scan.
        if let AgentEvent::Connected { session_id, cwd, .. } = &event
            && !cwd.is_empty()
            && let Some(workspace) = self.workspace.upgrade()
        {
            // Skip the catalog mirror for threads. The projects pane
            // draws a project's own sessions from this catalog and its
            // threads from `live_threads`, so a mirrored thread would be
            // listed as one of the project's sessions - and it arrives
            // here before its JSONL carries the forge:thread tag that
            // keeps the boot scan from listing it.
            if workspace.thread_lookup_for_session(&self.key).is_none() {
                workspace.record_connected_session(cwd, session_id, None);
            }
        }

        match event {
            AgentEvent::Connected {
                session_id,
                cwd,
                current_model,
                available_models,
                mode,
                history_updates,
                compaction_count,
            } => {
                // `hold_view_facts` above already folded the full read into
                // the card tracker; the chat copy and the
                // Connected/SessionReplaced history carry main frames only,
                // so no dispatched frame reaches a page or the live stream
                // (a cold row reads its sidecar on demand).
                let read: Vec<forge_primitives::Message> = history_updates
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|message| {
                        forge_primitives::messages::dispatch_parent(message).is_none()
                    })
                    .collect();
                // **The read becomes a window HERE, and the update carries
                // it.** A resume hands over the whole transcript, and every
                // consumer of it - the transport's copy seeded from the
                // update, every subscriber taking a clone of the update -
                // cuts it to the same window anyway. So the read's own size
                // (2.5GiB on the seat #2150 was filed from) may not ride the
                // update or be paid again per consumer: one cut, and the
                // window is what is handed over.
                let (mut window, shed) = crate::conversation_window::Window::tail_of(&read);
                let left_behind = shed.frames;
                // **The handover has no page to fold into yet.** The debt the
                // cut took from the newest turn rides the frames, so the
                // first counter it still carries absorbs it before the update
                // crosses - a resume of a thought-heavy turn otherwise serves
                // only the suffix.
                window.carry_thinking(shed);
                // **And the cut itself rides along.** A consumer holding the
                // window alone reads it as the conversation's front, and a
                // client's walk below the window would stop there rather than
                // crossing into the transcript - the floor a cursor below the
                // window is measured against is exactly what the window left
                // behind.
                //
                // The read goes before the window's second copy is taken, so
                // the peak is the window's rather than the transcript plus it.
                drop(read);
                let mut history = window.messages().to_vec();
                // **The resumed history's fired prompts keep their blocks**,
                // attached to the window that is handed on rather than to the
                // whole transcript: the lookup is one store read for the rows
                // a seat actually serves, and the seat's first page draws
                // what a reload would.
                if let Some(workspace) = self.workspace.upgrade() {
                    workspace.attach_cron_blocks(&self.key, &mut history);
                }
                // **What the resumed transcript already carries**, through
                // both carriers the scanner writes: a forge id on the row,
                // the id the CLI keeps in a queued prompt's `source_uuid`,
                // and - for a row the CLI minted its own id for - the words,
                // which is the read's own pairing rule. A prompt whose
                // `started` frame the old occupant never read is still in
                // its queue; re-running a row the transcript holds would
                // duplicate the turn, so the carry settles it as already
                // sent instead (#3190).
                let replayed = ReplayedPrompts::of(&history);
                self.compaction_count = compaction_count;
                // The slot the task was spawned under, which the CLI's
                // own id never moves: it names the occupant, this names
                // the seat.
                let key = self.key.clone();
                // The session came up, so whatever failed here last is
                // over. This arm is where that clears rather than the
                // spawn entry: production hoists a domain straight into
                // `domain_handles` and never registers one, so a clear on
                // registration would never run at all.
                //
                // **A death the reader has not been shown does not hold
                // this record down.** It rides `died` and its own reason on
                // the row, so the lifecycle goes back to telling the truth
                // about NOW - a recovered, working seat reading Failed is
                // the same lie the issue was filed against, mirrored.
                if let Some(workspace) = self.workspace.upgrade() {
                    workspace.clear_spawn_failure(&key);
                    workspace.note_seat_connected(&key);
                }
                // Nothing re-keys on `Connected`: the task is
                // registered under the slot the CLI never moves, so
                // `pool`, `command_senders` and `domain_handles` are
                // already under the key every `Command` addresses. The
                // id is recorded against the slot's row below, which is
                // what a restart resumes the occupant from.
                // Thread sessions get their tag JSONL row written by
                // `apply_thread_tag_or_rollback`, which spawns a
                // detached tokio task. The helper checks live_threads
                // for a matching entry; for orchestrators + non-thread
                // sessions this is a no-op (early return on
                // `thread_lookup_for_session` returning None).
                //
                // Critical: the helper fires on BOTH first-Connected
                // and subsequent Connecteds (the /new / login /
                // logout flow that enters via `connected_once`).
                // Each Connected carries a fresh session_id and the
                // thread's tag must travel to the new JSONL - a
                // post-/new JSONL left untagged is listed by the boot
                // scan as one of the project's own sessions instead of
                // being hidden as a thread's. Captured before the
                // if/else because both branches consume the `cwd` field.
                //
                // The detached task does an initial retry loop on
                // `Io(NotFound)` (claude writes the JSONL lazily on
                // first turn, so an idle-spawned thread has no file
                // at Connected). If retries exhaust on NotFound, the
                // thread still transitions to Running with
                // `needs_tag = true`; the opportunistic retry in
                // `handle_deliver_thread_prompt` catches the tag
                // when the first turn arrives. Non-NotFound errors
                // (permission denied, disk full, etc.) DO roll back:
                // release session + emit Removed.
                //
                // TODO(forge): orchestrator sessions are currently never tagged
                // with `forge:orchestrator`, which the catalog tolerates but
                // nobody relies on. Explicit orchestrator tagging is a spec gap
                // we should close (apply the same retry pattern via a
                // sibling tag-or-warn path that does NOT roll
                // back on failure - just warns).
                let cwd_for_tag = cwd.clone();
                // Captured before the branches below set it: a `/new`,
                // login or logout arrives as a Connected on a task that
                // has already connected once, and its row predates it.
                let replacing = self.connected_once;
                if replacing {
                    // A successor that is replaced before its ten turns is
                    // no longer the session the handoff wrote for. A
                    // reconnect of that same occupant keeps the watch: the
                    // ten prompts are still its own. **The departing
                    // successor is measured first**, so a seat swapped out
                    // early still says how far its brief carried it.
                    if self.successor.as_ref().is_none_or(|watch| watch.to != session_id) {
                        self.measure_successor_early();
                    }
                    // A running handoff needs no separate end here: the
                    // connect's own `clear_runtime_identity` drops it with
                    // the occupant it belonged to, and the gate below hands
                    // back what the swap held.
                }
                if self.connected_once {
                    // Drop oneshots from the previous identity so parked
                    // forwarder tasks exit instead of waiting on
                    // tool_call_ids the new session will never produce.
                    // Each one is announced: a view drawing a dock from the
                    // request it folded would otherwise keep offering a
                    // prompt the core has let go.
                    let dropped: Vec<(String, Option<u64>)> = self
                        .domain
                        .lock()
                        .pending_interactions
                        .drain()
                        .map(|(tool_id, slot)| {
                            // A question names the round it was parked as, so
                            // the views dropping it drop the same one.
                            let question_index = match slot {
                                PendingInteractionSlot::Question { request, .. } => {
                                    Some(request.question_index)
                                }
                                PendingInteractionSlot::Permission { .. } => None,
                            };
                            (tool_id, question_index)
                        })
                        .collect();
                    for (tool_id, question_index) in dropped {
                        self.emit(SessionUpdate::PendingInteractionResolved {
                            key: self.key.clone(),
                            tool_id,
                            question_index,
                            answered_with: None,
                        });
                    }
                    // **The replaced identity's tool asks go with it.** They
                    // sit in registries keyed by the slot, and their waiting
                    // handlers are detached tasks nothing drops - so without
                    // this sweep the next occupant would inherit a config
                    // write, Slack post, vault call or document open it never
                    // raised, and could answer it in the dead occupant's name.
                    if let Some(workspace) = self.workspace.upgrade() {
                        workspace.abandon_asks_for(&self.key);
                        // Everything parked for the replaced identity has no
                        // session left to drain it, so the bucket is dropped
                        // and any message in it is acknowledged back to its
                        // sender.
                        workspace.expire_parked_for_slot(
                            &self.key,
                            crate::peers::PeerFailureReason::TargetConnectionFailed,
                        );
                    }
                    // Same reason: the replaced identity never produces a
                    // Result, so the buffer this turn's review actions sit
                    // in would never be drained.
                    let caller = self.domain.lock().key.clone();
                    self.drain_review_activity_for(&caller);
                    // Session-scoped `/dictate` state dies with the
                    // identity too: a view mints a blank bucket for
                    // the replaced session, so an override left here
                    // would style a session that no longer exists
                    // while the readout claims the crate defaults.
                    // The device pick is NOT here - it is workspace
                    // state shared by every session and outlives the
                    // replacement.
                    {
                        let mut domain = self.domain.lock();
                        domain.dictate_overrides = crate::dictate::DictateOverrides::default();
                    }
                    // The store is not the first-Connected path's alone:
                    // every replacement adopts an id forge did not choose,
                    // and a boot resolves this session from its row.
                    if let Some(workspace) = self.workspace.upgrade() {
                        workspace.note_running_session_id(&self.key, &session_id);
                        // The listener set is keyed by seat, so a swap leaves
                        // it alone: the successor has to be told it is heard.
                        workspace.voice_occupant_changed(&self.key);
                    }
                    self.emit(SessionUpdate::SessionReplaced {
                        key: key.clone(),
                        session_id: SessionId::new(session_id.clone()),
                        cwd,
                        current_model,
                        available_models,
                        mode,
                        history,
                        dropped: left_behind,
                        compaction_count,
                    });
                    // After SessionReplaced so the echo lands on the
                    // bucket it kept: the cleared values re-affirm the
                    // blank state.
                    self.emit(SessionUpdate::DictateOverrides {
                        key: key.clone(),
                        overrides: crate::dictate::DictateOverrides::default(),
                    });
                    // **Only the successor the brief names consumes it.** A
                    // login or logout can replace the occupant while the swap
                    // is in flight, and that session is not the one the brief
                    // was written for - so it neither takes the brief nor
                    // draws a row it did not join, and the window stays for
                    // the occupant it names.
                    let awaited_successor = self.workspace.upgrade().is_some_and(|workspace| {
                        workspace
                            .pending_brief_for(&key)
                            .is_some_and(|brief| brief.to == session_id)
                    });
                    // The swap's gate opens before the brief is delivered, so
                    // the brief itself is not taken by it - and what waited
                    // during the swap follows the brief, in arrival order.
                    //
                    // **Only the session the window names closes it**, and
                    // only the attempt this task is the closer of: a login or
                    // logout can land mid-swap, and its connect is not the
                    // successor the holds are waiting for.
                    let closed =
                        self.close_adopted_window(&key, Some(&session_id), "successor_connect");
                    if awaited_successor {
                        self.deliver_pending_brief(&key, &session_id);
                    }
                    // **The successor's measurement is armed HERE**, on the
                    // connect a handoff actually lands as - the replacement
                    // branch, not the first connect a boot would take. Its
                    // brief turn is the next boundary and is not one of the
                    // ten. A later reconnect of the same occupant keeps the
                    // watch it already has rather than restarting the ten.
                    if awaited_successor || self.successor.is_none() {
                        self.successor = self.workspace.upgrade().and_then(|workspace| {
                            workspace.handoff_for_successor(&key, &session_id).map(
                                |(record, predecessor_reads)| handoff::SuccessorWatch {
                                    to: record.to,
                                    turns: 0,
                                    predecessor_reads,
                                    measure_at_boundary: false,
                                },
                            )
                        });
                    }
                    // **The old occupant's waiting prompts go to the
                    // successor, not to an ending row.** Their claim is in
                    // flight until the prompt starts, so a swap that simply
                    // ended them would release them for a later sweep to
                    // re-offer instead of running them now (#3190). They
                    // come before what the window held: they were accepted
                    // first.
                    //
                    // **A prompt the window re-held is the window's.** Its
                    // carry may also have left a queue entry under the same
                    // id; routing both would run the words twice and settle
                    // one claim on two routes. The held copy is the one that
                    // runs, so the queue's copy leaves first (#3225, I2).
                    if let Some(closed) = &closed {
                        let held: std::collections::HashSet<&str> =
                            closed.held.iter().map(|prompt| prompt.uuid.as_str()).collect();
                        lost_prompts.retain(|prompt| !held.contains(prompt.uuid.as_str()));
                    }
                    self.redispatch_lost_queued(std::mem::take(&mut lost_prompts), &replayed);
                    if let (Some(workspace), Some(closed)) = (self.workspace.upgrade(), closed) {
                        self.deliver_held_prompts(&workspace, &key, closed.held);
                    }
                } else {
                    // **A git thread whose worktree is gone is failed BEFORE
                    // it is kicked, announced or handed its parked prompts.**
                    // Those are this branch's side effects, and doing them
                    // first announced a dead thread live and dispatched
                    // crons, Gotify, Slack and peer prompts into a session
                    // the failure then released (#1593).
                    if let Some(workspace) = self.workspace.upgrade() {
                        // **The connect reset the domain, so the row follows
                        // it while this task still owns the slot.** The
                        // missing-worktree failure below releases the
                        // session, and a released slot takes no row write
                        // from its old task; parked here, the row reads
                        // Idle rather than the last occupant's Working.
                        self.sync_seat_working(&workspace);
                        if workspace.fail_thread_without_worktree(&self.key) {
                            return false;
                        }
                    }
                    self.connected_once = true;
                    // When the connecting session is a project's orchestrator and
                    // persists threads that are not live yet, dispatch
                    // one SpawnThread per row. Idempotent via the
                    // live_threads gate - a reconnect after a transient
                    // failure skips re-spawn.
                    if let Some(workspace) = self.workspace.upgrade() {
                        let force_new = self.domain.lock().spawned_force_new;
                        maybe_respawn_threads_on_connected(&workspace, &self.key, force_new);
                        maybe_kick_thread_on_connected(&workspace, &self.key);
                        maybe_kick_orchestrator_on_connected(&workspace, &self.key, &self.domain);
                        // A session that arrived by a handoff is measured for
                        // its first ten turns, which is what says whether the
                        // brief carried enough. This is the boot/resume
                        // path: any brief turn is already in the transcript,
                        // so nothing is skipped here.
                        self.successor = workspace
                            .handoff_for_successor(&self.key, &session_id)
                            .map(|(record, predecessor_reads)| handoff::SuccessorWatch {
                                to: record.to,
                                turns: 0,
                                predecessor_reads,
                                measure_at_boundary: false,
                            });
                    }
                    // A boot resolves a session from the store, so the id
                    // the CLI adopted is recorded rather than left to the
                    // next boot to guess wrong.
                    if let Some(workspace) = self.workspace.upgrade() {
                        workspace.note_running_session_id(&self.key, &session_id);
                        // A `/resume` on a seat with no live task arrives
                        // here rather than through `SessionReplaced`, so the
                        // successor is told it is heard on this path too.
                        workspace.voice_occupant_changed(&self.key);
                    }
                    self.emit(SessionUpdate::Connected {
                        key: key.clone(),
                        session_id: SessionId::new(session_id.clone()),
                        cwd,
                        current_model,
                        available_models,
                        mode,
                        history,
                        dropped: left_behind,
                        compaction_count,
                    });
                    // Everything parked for this session's slot while
                    // it was asleep, delivered in arrival order: peer
                    // prompts, then crons, then Gotify, then Slack. Each
                    // re-dispatches as a regular `Command::Prompt` so the
                    // prompt-delivery path handles it uniformly with
                    // user-typed prompts.
                    // **A window opened before this task existed** - a
                    // `/new` or `/resume` on a seat with no live task -
                    // closes on its first connect, under whatever id the
                    // spawn adopted.
                    //
                    // **By attempt, not by name.** The window names the id
                    // the caller asked for, but a spawn whose resume and
                    // same-id create are both refused connects under a fresh
                    // id. On a seat with no prior occupant this connect is
                    // that spawn's successor whatever it was named, so the
                    // adopted attempt alone is the identity; matching the
                    // name here stranded the window on the fallback's id
                    // (#3225, C1).
                    //
                    // **Closed before the parked bucket drains**, so what
                    // the seat parked arrives first and routes straight to
                    // its own path - a peer keeps its sender - instead of
                    // being held behind the window's own holds. The window's
                    // holds were accepted after the parked ones and follow.
                    let held = self
                        .close_adopted_window(&key, None, "first_connect")
                        .map_or_else(Vec::new, |closed| closed.held);
                    self.drain_parked();
                    if let Some(workspace) = self.workspace.upgrade()
                        && !held.is_empty()
                    {
                        self.deliver_held_prompts(&workspace, &key, held);
                    }
                }
                // A connect on a slot whose last occupant died is not a
                // silent swap: the reader is told which session died and
                // whether this one resumed it or replaced it under a new id.
                // Announced once, by the first connect that answers the
                // death, whichever id it lands under; the record itself
                // stays until a reader is shown the seat AND this
                // announcement has gone out.
                if let Some(workspace) = self.workspace.upgrade()
                    && let Some(dead) = workspace.unannounced_death(&key)
                {
                    let text = if dead.as_str() == session_id.as_str() {
                        format!("The agent's session ended; forge resumed it ({session_id}).")
                    } else {
                        format!(
                            "The agent's session ended; forge restarted it under a new id ({dead} -> {session_id})."
                        )
                    };
                    self.notice_to(&key, NoticeSeverity::Error, text);
                }
                // Re-tag must fire on BOTH first-Connected and
                // post-/new Connected paths: a /new writes a fresh
                // JSONL, and an untagged one is listed by the boot scan
                // as one of the project's own sessions.
                if let Some(workspace) = self.workspace.upgrade() {
                    // The spawn's row provenance rides the domain, so a
                    // rollback can tell a row this spawn minted from one
                    // a resume inherited. A replacement Connected is a
                    // `/new` re-tag of an established thread, whose row
                    // predates this connection and is not this one's to
                    // take.
                    let minted_row = !replacing && self.domain.lock().spawn_wrote_row;
                    workspace.apply_thread_tag_or_rollback(
                        &key,
                        &session_id,
                        &cwd_for_tag,
                        minted_row,
                        Arc::clone(&self.handle),
                    );
                }
                // **After the occupant's own frame**: a replacement's waiting
                // prompts were already taken for its successor above, and a
                // first connect has no prior queue, so nothing is expected
                // here. A death's queue settles in the `ConnectionFailed`
                // arm, not here; what reaches this call is only the
                // unexpected, and a row drawn before the frame would be
                // wiped before a reader saw it.
                //
                // **The handoff's own brief prompt ends with the handoff
                // this connect replaced.** It is not a carry: the successor
                // gets the handoff's ending, not a turn about a brief that
                // never started.
                if let Some(prompt) = judgment_prompt {
                    let reason = "the handoff ended before its brief prompt ran";
                    let (state, source) = forge_not_sent(reason, "the handoff's own prompt");
                    self.domain.lock().record_queue_ending(
                        prompt.text.clone(),
                        reason.to_owned(),
                        prompt.source,
                    );
                    self.emit(SessionUpdate::PromptQueued {
                        key: key.clone(),
                        uuid: prompt.uuid.clone(),
                        source: prompt.source,
                        text: prompt.text,
                    });
                    self.emit(SessionUpdate::PromptLifecycle {
                        key: self.key.clone(),
                        uuid: prompt.uuid,
                        state,
                        source,
                    });
                }
                self.settle_lost_queued(lost_prompts);
            }
            AgentEvent::ConnectionFailed { message, kind } => {
                let key = self.key.clone();
                // Before the release below takes the session with it: a
                // view reading the slot afterwards has nothing left to say
                // the attempt happened.
                if let Some(workspace) = self.workspace.upgrade() {
                    workspace.record_spawn_failure(&key, &message);
                    // An occupant that had been up and ended here died; the
                    // connect that next lands on the slot is told so and says
                    // which session it answers for. What rides on the row
                    // until a reader is shown the seat is the DEATH, not this
                    // failure - the recovering connect clears the failure as
                    // it always did, and `record_death` keeps the reason for
                    // the row. A spawn that never connected records none:
                    // nothing was running.
                    if self.connected_once {
                        // Read the occupant under a scoped guard and release
                        // it before the death handling: healing and the
                        // unhealed-death vault clear take the pool lock, and
                        // holding the seat's domain across them inverts the
                        // workspace lock order (pool -> command_senders ->
                        // domain).
                        let occupant = {
                            let guard = self.domain.lock();
                            guard.session_id.clone()
                        };
                        if let Some(occupant) = occupant {
                            // WARN, and with the slot on it: this is the one
                            // line that says a seat's session ended, and a
                            // reader triaging it needs to know which seat.
                            tracing::warn!(
                                target: "forge_workspace::session_task",
                                event_name = "session_ended",
                                slot = %key.display(),
                                session_id = %occupant,
                                error = %message,
                                "the session's subprocess ended; the seat keeps the death until a reader is shown it",
                            );
                            workspace.note_seat_death(&key, &message, self.teardown_done.as_ref());
                            workspace.record_death(&key, occupant, &message);
                        }
                    } else {
                        // A seat that never connected has no death to
                        // carry, so without this line its first failure
                        // exists only on the row - and a machine missing
                        // the engine's binary fails every spawn that way.
                        tracing::warn!(
                            target: "forge_workspace::session_task",
                            event_name = "spawn_failed",
                            slot = %key.display(),
                            error = %message,
                            "the session never connected; the seat's row holds the failure",
                        );
                    }
                    // **A healing seat's new occupant that never came up is
                    // a failed attempt, not a first spawn to surface.** The
                    // heal progress standing on the slot is what tells the
                    // two apart.
                    if !self.connected_once && workspace.heal_progress(&key).is_some() {
                        workspace.note_seat_death(&key, &message, self.teardown_done.as_ref());
                    }
                }
                // A `/new` or `/resume` that fails to respawn ends the
                // live turn without a Result, so flush the turn's own
                // bookkeeping here.
                // **The occupant is gone, and the domain says so.** The
                // `session_id` is set at `Connected`; leaving it set here made
                // a dead seat still read live, so a later handoff abort routed
                // a held prompt into the gone seat instead of settling it
                // locally (#3225, D).
                self.domain.lock().session_id = None;
                let caller = self.domain.lock().key.clone();
                self.drain_review_activity_for(&caller);
                // A spawn that never connected still holds everything
                // parked for its slot: drop the bucket and acknowledge any
                // message in it back to its sender, before the
                // user-visible ConnectionFailed lands.
                if let Some(workspace) = self.workspace.upgrade() {
                    workspace.expire_parked_for_slot(
                        &self.key,
                        crate::peers::PeerFailureReason::TargetConnectionFailed,
                    );
                    // A handoff whose successor never came up has no
                    // occupant to give its brief to; the row stays and
                    // `/resume <old-id>` is the recovery. A prompt held for
                    // that successor - a handoff's or a plain respawn's - is
                    // told it did not run rather than vanishing with the
                    // swap.
                    workspace.clear_pending_brief(&self.key);
                    let (window, held) =
                        match self.close_adopted_window(&self.key, None, "connection_failed") {
                            Some(closed) => (Some(closed.kind), closed.held),
                            None => (None, Vec::new()),
                        };
                    // **The window that failed words its settle.** A plain
                    // `/new` or `/resume` is no handoff, and a reader told it
                    // was one goes looking for a brief that never existed.
                    let reason = match window {
                        Some(crate::handoff::WindowKind::Respawn) => {
                            "the replacement failed before this prompt could run"
                        }
                        _ => "the handoff failed before this prompt could run",
                    };
                    // **The event's moved queue can carry a held prompt's
                    // own copy.** The ending below is the one row it gets,
                    // so the copy leaves the moved list first - the same
                    // exclusion the replacement's Connected makes - and a
                    // later teardown finds no entry to end it again
                    // (#3225, rule B's settlement corollary, P2).
                    if !held.is_empty() {
                        let held_ids: std::collections::HashSet<&str> =
                            held.iter().map(|prompt| prompt.uuid.as_str()).collect();
                        lost_prompts.retain(|prompt| !held_ids.contains(prompt.uuid.as_str()));
                    }
                    for prompt in held {
                        // Nothing held here will run: take any queue copy
                        // under its id out and give its claim back, wherever
                        // it is held.
                        workspace.settle_held_prompt(
                            &self.key,
                            &prompt.uuid,
                            prompt.slack_delivery.as_ref(),
                        );
                        // **A peer's sender hears it, the way the parked
                        // bucket answers one.** A cron or a person's prompt
                        // has no sender but the seat, so the seat is told.
                        if let Some(sender) = &prompt.sender {
                            workspace.notice_undelivered_message(
                                sender,
                                &self.key,
                                crate::peers::PeerFailureReason::TargetConnectionFailed,
                            );
                            continue;
                        }
                        // The composer's mark for this press has no row coming
                        // either. Its own refusal carries the reason, so no
                        // notice is drawn beside it.
                        let (state, source) =
                            forge_not_sent(reason, "the occupant went before the prompt started");
                        self.record_queue_ending(&prompt.text, reason, prompt.source);
                        self.emit(SessionUpdate::PromptLifecycle {
                            key: self.key.clone(),
                            uuid: prompt.uuid,
                            state,
                            source,
                        });
                    }
                    // Thread async spawn failure: classify the
                    // failure, dispatch a typed
                    // ThreadSpawnFailedNotice envelope to the orchestrator's
                    // chat if the classifier identifies a worktree-
                    // creation failure, and roll back the
                    // ThreadEntry regardless of classifier outcome
                    // (parity with the sync rollback in
                    // handle_spawn_thread). Orchestrator-session and
                    // non-thread callers see no behavioural change
                    // - this branch is a no-op for them.
                    workspace.handle_async_thread_spawn_failure(&key, &message, kind);
                }
                // Before the failure frame, while the page's pile is still
                // standing: the row draws over the pile's own card, and the
                // card settles with it.
                self.settle_lost_queued(lost_prompts);
                self.emit(SessionUpdate::ConnectionFailed { key: key.clone(), message });
                // **No machine turn survives the session's death.** A handoff
                // whose successor never came up and a compaction both end with
                // the subprocess, and a seat left holding the blocker would be
                // one nobody can type into. After the failure, so a client
                // reads the death first and the stand-down second.
                self.emit(SessionUpdate::MachineTurn { key: self.key.clone(), machine: None });
                // Terminal for this task: the spawn failed before any
                // Connected, so the pooled handle is dead and must not
                // survive it - otherwise the pool fast path hands the
                // dead handle back to every later click / cron fire /
                // peer ask and the retry "succeeds" into nothing.
                // Release both registrations (the resolved key the
                // workspace maps hold; `release_session_if_current` no-ops
                // on an absent key. The run loop then exits, so Drop's
                // expiry backstop fires too.
                if let Some(workspace) = self.workspace.upgrade() {
                    // A spawn or heal attempt that fails before the seat
                    // connects clears its cached vault read approvals, with
                    // or without a session task: this task's ending covers
                    // the attempt that reached a task, and the pre-task spawn
                    // failure doors clear theirs. The failed attempt is
                    // recorded before the release so a successor registering
                    // before this task's fenced clear still clears at
                    // registration. A later spawn under the same label cannot
                    // inherit them. A connected occupant that died keeps them
                    // for crash-and-heal; the heal attempt is a fresh task
                    // with `connected_once` false, so failing before connect
                    // clears them.
                    self.release_pre_connect_exit(&workspace);
                }
                return false;
            }
            AgentEvent::PermissionRequest { session_id, request } => {
                let tool_call_id = request.tool_call.tool_call_id.clone();
                let wire_request = request;
                let (response_tx, response_rx) =
                    tokio::sync::oneshot::channel::<forge_primitives::PermissionOutcome>();
                {
                    let mut guard = self.domain.lock();
                    guard.pending_interactions.insert(
                        tool_call_id.clone(),
                        PendingInteractionSlot::Permission {
                            tx: response_tx,
                            request: Box::new(wire_request.clone()),
                        },
                    );
                }
                if let Some(workspace) = self.workspace.upgrade() {
                    workspace.note_ask(&self.key);
                }
                // Delivered to whoever is attached; the send's report on
                // whether an answering subscriber took it no longer decides
                // the ask. It stays parked until the person answers or the
                // occupant goes, and a client that attaches later reads it
                // from `pending_asks`.
                let _ = self.update_tx.send_answering(SessionUpdate::PermissionRequest {
                    key: self.key.clone(),
                    tool_id: tool_call_id.clone(),
                    request: wire_request,
                });
                // The forwarder is the only consumer of `response_rx`: it
                // carries the person's answer, or the teardown's, to the
                // bridge.
                spawn_permission_response_forwarder(
                    Arc::clone(&self.handle),
                    response_rx,
                    session_id,
                    tool_call_id.clone(),
                );
            }
            AgentEvent::QuestionRequest { session_id, request } => {
                let tool_call_id = request.tool_call.tool_call_id.clone();
                let wire_request = request;
                let (response_tx, response_rx) =
                    tokio::sync::oneshot::channel::<forge_primitives::QuestionOutcome>();
                {
                    let mut guard = self.domain.lock();
                    guard.pending_interactions.insert(
                        tool_call_id.clone(),
                        PendingInteractionSlot::Question {
                            tx: response_tx,
                            request: Box::new(wire_request.clone()),
                        },
                    );
                }
                if let Some(workspace) = self.workspace.upgrade() {
                    workspace.note_ask(&self.key);
                }
                // Delivered to whoever is attached; the send's report on
                // whether an answering subscriber took it no longer decides
                // the ask. It stays parked until the person answers or the
                // occupant goes, and a client that attaches later reads it
                // from `pending_asks`.
                let _ = self.update_tx.send_answering(SessionUpdate::QuestionRequest {
                    key: self.key.clone(),
                    tool_id: tool_call_id.clone(),
                    request: wire_request,
                });
                // The forwarder is the only consumer of `response_rx`: it
                // carries the person's answer, or the teardown's, to the
                // bridge.
                spawn_question_response_forwarder(
                    Arc::clone(&self.handle),
                    response_rx,
                    session_id,
                    tool_call_id.clone(),
                );
            }
            AgentEvent::McpOperationError { error, .. } => {
                self.emit(SessionUpdate::McpOperationError { key: self.key.clone(), error });
            }
            AgentEvent::PromptCancelResolved { uuid, cancelled } => {
                // A confirmed cancel drops the row here as well as at the
                // client: the CLI's own terminal frame for the prompt may be
                // the only other word, and a reader that asked to drop it must
                // not be left guessing.
                if cancelled {
                    // The row the ending is about, read before the drop takes
                    // it: a page attaching after the live frames reads the
                    // words and the reason from the seat's own record.
                    let leaving = self.domain.lock().queued_prompt(&uuid).cloned();
                    self.domain.lock().drop_queued_prompt(&uuid);
                    // **A cancelled prompt never runs.** Its delivery claim
                    // goes back to its sweep beside the drop, or the message
                    // reads as delivered while nothing carries it (#3225,
                    // M2).
                    self.settle_slack_claim(&uuid, false);
                    if let Some(prompt) = leaving {
                        self.record_queue_ending(
                            &prompt.text,
                            "the CLI cancelled it before it ran",
                            prompt.source,
                        );
                    }
                }
                self.emit(SessionUpdate::PromptCancelResolved {
                    key: self.key.clone(),
                    uuid: uuid.clone(),
                    cancelled,
                });
                // **A cancelled judgment prompt ends the handoff.** It can be
                // a real pile row (the client offers Backspace/Delete on it),
                // and a prompt that never runs never produces the turn whose
                // Result would finish the handoff.
                let is_judgment = {
                    let domain = self.domain.lock();
                    domain.handoff.judgment_uuid.as_deref() == Some(uuid.as_str())
                };
                if cancelled && is_judgment {
                    self.abort_handoff(
                        "the handoff's brief was cancelled; this session continues",
                        HandoffSettlement::Unstarted { judgment_uuid: uuid.as_str() },
                    );
                }
            }
            AgentEvent::SetModeFailed { mode, message, .. } => {
                self.emit(SessionUpdate::SetModeFailed { key: self.key.clone(), mode, message });
            }
            AgentEvent::SetModelFailed { session_id, model, message } => {
                if let Some(workspace) = self.workspace.upgrade() {
                    workspace.rollback_model_rebind(&self.key, &session_id, &model);
                }
                self.emit(SessionUpdate::SetModelFailed { key: self.key.clone(), model, message });
            }
            AgentEvent::TurnError { message, class, .. } => {
                self.emit(SessionUpdate::TurnError {
                    key: self.key.clone(),
                    message,
                    class: Some(class),
                    terminal_reason: None,
                });
            }
            AgentEvent::ContextUsage {
                session_id,
                percentage,
                max_tokens,
                total_tokens,
                effective_max_tokens,
            } => {
                self.emit(SessionUpdate::ContextUsageSnapshot {
                    key: self.key.clone(),
                    percentage,
                    max_tokens,
                });
                self.evaluate_handoff_trigger(
                    &session_id,
                    percentage,
                    total_tokens,
                    effective_max_tokens,
                );
            }
            AgentEvent::McpSnapshot { servers, error, .. } => {
                self.emit(SessionUpdate::McpSnapshot { key: self.key.clone(), servers, error });
            }
            AgentEvent::SdkMessage { msg, .. } => {
                // The judgment turn is forge's own prompt, so the last
                // assistant text before it ends is the half it wrote.
                self.capture_judgment(&msg);
                // A rate-limit window that is not `allowed` proves the
                // bound account exhausted: report it so the gateway
                // cools the account down and drops this session's
                // binding - the CLI's next request re-selects. The
                // trigger is literal: `allowed_warning` and unknown
                // statuses rotate too, because a warning already means
                // the window is closing. The binding is keyed by the
                // segment the child's base URL was stamped with, which
                // is the id the child runs under.
                if let forge_primitives::Message::RateLimitEvent { rate_limit_info, .. } = &msg
                    && rate_limit_info.status != forge_primitives::RateLimitStatus::Allowed
                    && let Some(workspace) = self.workspace.upgrade()
                {
                    let reset_at = rate_limit_info.resets_at.and_then(|t| u64::try_from(t).ok());
                    if let Some(session_id) = self.session_id_string() {
                        workspace.gateway.report_rate_limit(
                            self.key.org(),
                            self.key.project(),
                            &session_id,
                            reset_at,
                        );
                    }
                }
                // **The turn's boundary was served in the fold.** Both
                // `Message::Result` - including a cancelled one, which lands
                // as `error_during_execution` - and `Message::Error` close
                // the oldest outstanding turn through `DomainSession::end_turn`;
                // a prompt committed before the frame landed stays
                // outstanding. What remains here is the review drain the
                // boundary triggers.
                if matches!(
                    msg,
                    forge_primitives::Message::Result { .. }
                        | forge_primitives::Message::Error { .. }
                ) {
                    let caller = self.domain.lock().key.clone();
                    // Turn end: flush this session's accumulated review
                    // actions into one batched notice per review, routed to
                    // each review's submit origin.
                    self.drain_review_activity_for(&caller);
                }
                // The init frame is where the CLI says what it can do. The
                // pile needs `msg_lifecycle_v1`: without it nothing settles a
                // queued row, so the seat stops recording them rather than
                // birthing cards that can never drain. Read here rather than
                // in a view, because what a view then draws follows from what
                // the core recorded.
                if let forge_primitives::Message::System { subtype, data, .. } = &msg
                    && subtype == "init"
                {
                    let advertised =
                        data.get("capabilities").and_then(serde_json::Value::as_array).is_some_and(
                            |caps| caps.iter().any(|cap| cap.as_str() == Some("msg_lifecycle_v1")),
                        );
                    let first_sight = {
                        let mut guard = self.domain.lock();
                        let first = guard.lifecycle_frames.is_none();
                        if first {
                            guard.lifecycle_frames = Some(advertised);
                        }
                        first
                    };
                    if first_sight && !advertised {
                        // **The first prompt can already be waiting.** The
                        // capability is only known from this frame, and the
                        // CLI's first user message lands before it - so a
                        // prompt recorded while the flag was `None` would
                        // never be settled by a frame. Draw every prompt's
                        // row now - a delivery's included, since the typed
                        // update is no longer its carrier - and settle the
                        // pile. The machinery's own prompts keep the row they
                        // forged at dispatch.
                        let held = { self.domain.lock().take_queued_prompts() };
                        let mut still_sending = Vec::new();
                        for prompt in held {
                            // **A carry recorded before its own send is not
                            // this drain's.** Settling it here would emit
                            // Sent and commit its claim before the CLI has
                            // heard of it; the entry stays for the dispatch
                            // that settles it once the send returns (#3225,
                            // M3, R6).
                            if prompt.pending_send {
                                still_sending.push(prompt);
                                continue;
                            }
                            if prompt.source != PromptSource::Forge {
                                self.emit_prompt_row(
                                    &prompt.text,
                                    &prompt.attachments,
                                    &prompt.uuid,
                                    prompt.source,
                                );
                            }
                            // No start will ever come for this prompt, and
                            // its row is drawn: the delivery ran.
                            self.settle_slack_claim(&prompt.uuid, true);
                            // The state only drains the card and releases the
                            // held row; no CLI frame follows on this seat, so
                            // the state says it is the core's fallback rather
                            // than the CLI's word.
                            let (state, source) =
                                forge_sent("this CLI reports no start, so the core drew it");
                            self.emit(SessionUpdate::PromptLifecycle {
                                key: self.key.clone(),
                                uuid: prompt.uuid,
                                state,
                                source,
                            });
                            // **A frame-less CLI's turn is its words, whatever
                            // the source.** These prompts were sent before
                            // the capability was known, so their transcript
                            // rows exist; the read path counts a row by its
                            // words and never by its source, so this site
                            // does the same rather than excluding a Forge
                            // kick the successor's transcript holds.
                            if handoff::counts_as_successor_turn(&prompt.text) {
                                self.count_successor_prompt();
                            }
                        }
                        // Back in the queue, in order, for that dispatch.
                        self.domain.lock().restore_queued_prompts(still_sending);
                        tracing::warn!(
                            target: "forge_workspace::session_task",
                            slot = %self.key.display(),
                            event_name = "lifecycle_frames_absent",
                            outcome = "pile_disabled",
                            "this session's CLI does not advertise msg_lifecycle_v1, so queued \
                             prompts cannot be followed here; the pile is not drawn for this seat, \
                             its waiting rows drew on this frame and later prompts draw at dispatch",
                        );
                    }
                }
                // A prompt's queue state is state, not conversation: the
                // prompt's own presence in the record is the transcript's
                // enqueue row and the `queued_command` attachment, and
                // retaining three frames per prompt would put three rows for
                // it into every view's transcript under rule 25. It advances
                // the pile and is emitted, then the conversation path below is
                // skipped entirely.
                if let forge_primitives::Message::CommandLifecycle { command_uuid, state, .. } =
                    &msg
                {
                    // **The judgment prompt's own start is what makes the
                    // next turn end its turn.** Without that, the end of any
                    // other turn (a continuation, a prompt sent before the
                    // decision) would be read as the reply the brief is
                    // built from.
                    let judgment_settled_short = {
                        let mut domain = self.domain.lock();
                        let is_judgment =
                            domain.handoff.judgment_uuid.as_deref() == Some(command_uuid.as_str());
                        let started_before = domain.handoff.judgment_started;
                        if is_judgment && matches!(state.as_str(), "started" | "completed") {
                            domain.handoff.judgment_started = true;
                        }
                        is_judgment
                            && (matches!(state.as_str(), "cancelled" | "discarded" | "refused")
                                // A `completed` with no `started` before it is a
                                // prompt the CLI settled without running.
                                || (state == "completed" && !started_before))
                    };
                    // **The page takes every prompt's row here, when the CLI
                    // starts it** (#2816): the queue announced the words while
                    // they waited, and a row forged at dispatch sat above the
                    // answer the running turn was still writing. A delivery
                    // draws the same way - its row is the CLI's order, not a
                    // forge echo at dispatch. Only the machinery's own prompt
                    // is left out: it already carries the row forged at
                    // dispatch. Read before the advance, because `started` is
                    // a settled state and the entry leaves the pile as its row
                    // arrives.
                    let started_queued = (state == "started")
                        .then(|| self.domain.lock().queued_prompt(command_uuid).cloned())
                        .flatten();
                    let started_row = started_queued
                        .as_ref()
                        .filter(|prompt| prompt.source != PromptSource::Forge)
                        .cloned();
                    // **A successor turn starts here, not at dispatch.** A
                    // prompt queued into a running turn is accepted by the
                    // transport earlier and the CLI starts it later; counting
                    // the dispatch let the watch reach ten on nine turns,
                    // measuring a short transcript and calling it an early
                    // swap. The fold counts transcript rows, so the watch
                    // counts the CLI's start.
                    let started_turn = started_queued
                        .as_ref()
                        .is_some_and(|prompt| handoff::counts_as_successor_turn(&prompt.text));
                    // The row a refusal is about, read before the advance takes
                    // it out of the pile: its words and sender are what a page
                    // attaching after the live frame needs for the ending.
                    let settling = (!matches!(state.as_str(), "queued" | "started" | "completed"))
                        .then(|| self.domain.lock().queued_prompt(command_uuid).cloned())
                        .flatten();
                    let known = { self.domain.lock().advance_queued_prompt(command_uuid, state) };
                    if started_turn {
                        self.count_successor_prompt();
                    }
                    // **A judgment prompt the CLI settles without running
                    // ends the handoff**, for the same reason a reader's
                    // cancel does: no turn will ever finish it.
                    if judgment_settled_short {
                        self.abort_handoff(
                            &format!("the handoff's brief was {state}; this session continues"),
                            HandoffSettlement::Unstarted { judgment_uuid: command_uuid.as_str() },
                        );
                    }
                    // Only the states that IMPLY a row: a prompt's `completed`
                    // or `cancelled` follows the row's own removal at
                    // `started`, so logging those would be one false alarm per
                    // prompt, and an alarm nobody can act on is noise.
                    if !known && matches!(state.as_str(), "queued" | "started") {
                        tracing::debug!(
                            target: "forge_workspace::session_task",
                            slot = %self.key.display(),
                            uuid = %command_uuid,
                            state = %state,
                            "lifecycle frame for a prompt this session never recorded",
                        );
                    }
                    // **Before the lifecycle frame**, so a view holds the row
                    // and drains it when the state lands rather than drawing
                    // the announcement's bare words first.
                    if let Some(prompt) = started_row {
                        self.emit_prompt_row(
                            &prompt.text,
                            &prompt.attachments,
                            &prompt.uuid,
                            prompt.source,
                        );
                    }
                    // One vocabulary: a CLI word this build knows maps into
                    // it; a word it does not know leaves the row waiting,
                    // with the raw word in the source note rather than a
                    // settlement guessed from a parse miss.
                    let (drawn, source) = cli_lifecycle(state).unwrap_or_else(|| {
                        (
                            crate::protocol::PromptState::Queued,
                            crate::protocol::LifecycleSource::Forge {
                                note: format!(
                                    "the CLI reported '{state}', which this build does not know"
                                ),
                            },
                        )
                    });
                    // **The read carries the same ending.** The frame below
                    // speaks once; a page attaching after it draws the pile
                    // from the seat read, so the words and the reason have to
                    // be held there too.
                    if let (crate::protocol::PromptState::NotSent { reason }, Some(prompt)) =
                        (&drawn, settling)
                    {
                        self.record_queue_ending(&prompt.text, reason, prompt.source);
                    }
                    // **The claim settles at the prompt's own lifecycle.** A
                    // started prompt is the successor taking the words; a
                    // terminal state that never started ends it. `completed`
                    // after a start finds the claim already taken, so the
                    // settlement is once whichever pair arrives.
                    if state == "started" {
                        self.settle_slack_claim(command_uuid, true);
                    } else if state == "completed"
                        || matches!(drawn, crate::protocol::PromptState::NotSent { .. })
                    {
                        self.settle_slack_claim(command_uuid, false);
                    }
                    self.emit(SessionUpdate::PromptLifecycle {
                        key: self.key.clone(),
                        uuid: command_uuid.clone(),
                        state: drawn,
                        source,
                    });
                } else {
                    // **A compaction boundary is a frame like any other.** It
                    // stays in the conversation the transport holds; the count
                    // is the scalar the handoff policy reads.
                    if matches!(&msg, forge_primitives::Message::CompactBoundary { .. }) {
                        self.compaction_count = self.compaction_count.saturating_add(1);
                    }
                    // The frame was attributed as it crossed, before the
                    // domain fold read it; the copy a view draws carries the
                    // same statement.
                    // `None` either way: a frame off the wire is the CLI's
                    // own, and carries no sender.
                    //
                    // **A `Result`'s row was emitted before its turn-end
                    // announcement above**, so it is not emitted twice here.
                    if !matches!(&msg, forge_primitives::Message::Result { .. }) {
                        self.emit(SessionUpdate::ChatAppended {
                            key: self.key.clone(),
                            msg,
                            source: None,
                        });
                    }
                }
            }
            AgentEvent::HookObservation {
                tool_use_id,
                permission_mode,
                effort,
                agent_id,
                agent_type,
                ..
            } => {
                self.emit(SessionUpdate::HookObservation {
                    key: self.key.clone(),
                    tool_use_id,
                    permission_mode,
                    effort,
                    agent_id,
                    agent_type,
                });
            }
            AgentEvent::HostToolSurfaceMissing { expected, reported, missing, .. } => {
                let missing_count = missing.len();
                let sample_limit = 10;
                let sample: Vec<&str> =
                    missing.iter().take(sample_limit).map(String::as_str).collect();
                let listed = if missing_count > sample.len() {
                    format!(
                        "{} (+{} more)",
                        sample.join(", "),
                        missing_count.saturating_sub(sample.len()),
                    )
                } else {
                    sample.join(", ")
                };
                let sample_note =
                    if listed.is_empty() { String::new() } else { format!(": {listed}") };
                let missing_verb = if missing_count == 1 { "is" } else { "are" };
                let text = format!(
                    "this session's engine reported {reported} of the {expected} forge host tools \
                     declared to it; {missing_count} {missing_verb} missing{sample_note}. The \
                     engine binary does not speak forge's hostTools/host_tool_call seam; update \
                     the claude-headless engine binary.",
                );
                self.notice_to(&self.key, NoticeSeverity::Error, text);
            }
        }
        // **The row's stored state follows the one live predicate.** One
        // sync here covers every path through this event - a turn opening
        // or settling, a queued prompt starting or ending, the CLI's
        // background set changing, a new occupant connecting - and
        // `set_seat_state` skips a state the row already holds. **A death
        // writes nothing here**: neither `ConnectionFailed` nor the CLI's
        // last-gasp `Message::Error` frame may overwrite the last-known
        // working state the heal decides from.
        if !connection_failed
            && !fatal_error
            && let Some(workspace) = self.workspace.upgrade()
        {
            self.sync_seat_working(&workspace);
        }
        // Last, so the failure's own frames are emitted before the words
        // that answer them draw below them: the continuation goes out here
        // rather than from a sweep, the seat's next turn starting while
        // the failure is still the newest thing a reader has seen.
        if nudge_armed && let Some(workspace) = self.workspace.upgrade() {
            workspace.fire_auto_continue(&self.key);
        }
        true
    }

    /// Put the row's stored seat state in step with the domain's working
    /// predicate. The handles guard is held across the ownership check and
    /// the domain guard across the read and the write: a released or
    /// superseded task still drains buffered events, and its predicate must
    /// not write a successor's or a released slot's row. The store skips a
    /// state the row already holds (lock order: domain_handles -> domain ->
    /// db).
    fn sync_seat_working(&self, workspace: &Arc<crate::Workspace>) {
        let handles = workspace.domain_handles.lock();
        if !handles.get(&self.key).is_some_and(|held| Arc::ptr_eq(held, &self.domain)) {
            return;
        }
        let guard = self.domain.lock();
        if guard.replacement_pending {
            return;
        }
        let working = guard.working();
        workspace.record_seat_working(&self.key, working);
    }

    /// Record a prompt as waiting and announce it: the row's words and sender
    /// ride [`SessionUpdate::PromptQueued`], where the lifecycle frames carry
    /// only the id and the state.
    ///
    /// Returns `false` for a session whose CLI has said it does not carry
    /// those frames: a row nothing can settle is worse than no row, and the
    /// caller draws the prompt at dispatch instead, the way it did before the
    /// pile existed.
    fn record_queued(
        &self,
        uuid: &str,
        source: PromptSource,
        text: &str,
        attachments: &[forge_primitives::ImageAttachment],
    ) -> bool {
        {
            let mut guard = self.domain.lock();
            if guard.lifecycle_frames == Some(false) {
                return false;
            }
            // **Idempotent by id.** The carry records a re-dispatch before
            // routing it, so the prompt is already in the queue when the
            // task takes the command and records it again; a second entry
            // would leave a card no frame can settle.
            if guard.queued_prompt(uuid).is_some() {
                return true;
            }
            guard.record_queued_prompt(uuid, source, text, attachments.to_vec());
        }
        self.emit(SessionUpdate::PromptQueued {
            key: self.key.clone(),
            uuid: uuid.to_owned(),
            source,
            text: text.to_owned(),
        });
        true
    }

    /// [`Self::record_queued`] for the carry: recorded whatever the CLI
    /// advertises.
    ///
    /// **The carry's promise is that a routed-but-untaken prompt still
    /// settles on teardown**, and the queue entry is what the ending rides.
    /// A lifecycle-less CLI reports nothing, so [`Self::record_queued`]
    /// would skip it and the promise would vanish; the prompt path drops the
    /// entry and settles its card when it draws the row at dispatch instead
    /// of leaving a card no frame can settle.
    fn record_queued_for_carry(
        &self,
        uuid: &str,
        source: PromptSource,
        text: &str,
        attachments: &[forge_primitives::ImageAttachment],
    ) {
        record_queued_for_carry(
            &self.domain,
            &self.update_tx,
            &self.key,
            uuid,
            source,
            text,
            attachments,
        );
    }

    /// The row a prompt draws, whoever sent it.
    ///
    /// **Emitted at `started` wherever the CLI can follow a queue** (#2816):
    /// the CLI takes a prompt sent while a turn runs at its own start - at
    /// that turn's end, or absorbed into the running turn - and emits
    /// `command_lifecycle: started` then, so a row forged at dispatch drew
    /// above the answer still being written. The held copy needs it here for
    /// the other half: the CLI never echoes a stdin prompt on the wire, so
    /// this frame is the page's only carrier of the words - a person's own,
    /// and a delivery's alike.
    ///
    /// **Two fallbacks draw at dispatch**, because no `started` is coming: a
    /// CLI that cannot follow a queue, and a dispatch that fails after the
    /// prompt was recorded. An occupant that dies or is replaced draws the
    /// queued rows on the connect or the failure frame instead.
    ///
    /// **A cron's row carries its schedule as data**, the `cron` block the
    /// dispatch recorded: the live frame and the row a reload reads back off
    /// the transcript carry the same field, filled from the one pairing
    /// record, so a view draws both paths the same way. The prompt the model
    /// received stays the raw text, and so does the row's prose - the block
    /// is the only carrier of the schedule.
    fn emit_prompt_row(
        &self,
        text: &str,
        attachments: &[forge_primitives::ImageAttachment],
        uuid: &str,
        source: PromptSource,
    ) {
        // **The record takes the RAW prompt.** The transcript persists what
        // forge sent, so a cron delivery's row in the file says `run the
        // sweep`; recording display text would park the read's queue at a
        // record no row can match (#3073).
        self.domain.lock().record_delivered_prompt(uuid, text);
        let images = forge_primitives::display_blocks(attachments);
        let mut framed = forge_primitives::Message::display_only_user_with_blocks(
            text.to_owned(),
            images,
            uuid.to_owned(),
        );
        if source == PromptSource::Cron {
            self.attach_cron_block(&mut framed);
        }
        framed.stamp_if_absent(&crate::install::rfc3339_now());
        self.emit(SessionUpdate::ChatAppended {
            key: self.key.clone(),
            msg: framed,
            source: Some(source),
        });
    }

    /// Put the fired prompt's schedule block on its row, read from the same
    /// pairing record the read path attaches it from.
    ///
    /// Best-effort: a seat whose workspace has gone, or a store that lost the
    /// fire, draws the prompt without the block - the fallback it had before
    /// the pairing existed.
    fn attach_cron_block(&self, framed: &mut forge_primitives::Message) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        workspace.attach_cron_blocks(&self.key, std::slice::from_mut(framed));
    }

    /// Hand the prompts a closed window held to the session that just
    /// connected, in arrival order.
    ///
    /// Each lands under the id it was accepted with; a Slack claim it carries
    /// is settled by where it landed - committed when the successor took the
    /// prompt, released when nothing did - and a peer's sender hears a
    /// failure the way the parked bucket answers one.
    fn deliver_held_prompts(
        &self,
        workspace: &Arc<crate::Workspace>,
        key: &SessionSlot,
        held: Vec<crate::handoff::HeldPrompt>,
    ) {
        for prompt in held {
            let sender = prompt.sender.clone();
            let first = prompt.text.lines().next().unwrap_or_default().to_owned();
            if self.continuation_lost_its_occupant(&prompt.uuid) {
                // The continuation speaks for the occupant that went; the
                // successor would start a turn about a history it does not
                // carry (#3190).
                tracing::debug!(
                    target: "forge_workspace::session_task",
                    event_name = "auto_continue_dropped_on_carry",
                    slot = %key.display(),
                    uuid = %prompt.uuid,
                    "a continuation's occupant was replaced before it ran; the carry drops it",
                );
                workspace.settle_held_prompt(key, &prompt.uuid, prompt.slack_delivery.as_ref());
                continue;
            }
            // **The id the hold carried, not a fresh one.** The live row and
            // the transcript row share it, and a cron's pairing is stored
            // under it - a new id here would orphan the row's schedule
            // (#1815).
            //
            // **Recorded before it is routed.** If the task exits before it
            // takes the queued command, the channel drops it - but the queue
            // still holds it, and teardown settles the queue rather than
            // letting the press vanish (#3190).
            self.record_queued_for_carry(
                &prompt.uuid,
                prompt.source,
                &prompt.text,
                &prompt.attachments,
            );
            // **The claim rides the queue.** Recorded with the prompt before
            // it is routed, so the CLI's own lifecycle frames settle it - a
            // started prompt commits it, a pre-start ending releases it.
            // Committing here instead counted a delivery done the moment it
            // was queued (#3225).
            if let Some(claim) = &prompt.slack_delivery {
                self.domain.lock().record_slack_claim(&prompt.uuid, claim.clone());
            }
            // `route`, not `dispatch`: this is a re-delivery of words already
            // recorded, not a new press, so it takes no dispatch entry's
            // command handling.
            let uuid = prompt.uuid.clone();
            let ending_text = prompt.text.clone();
            let ending_source = prompt.source;
            if let Err(error) = workspace.route(Command::PromptUnder {
                key: key.clone(),
                text: prompt.text,
                attachments: prompt.attachments,
                uuid: uuid.clone(),
                source: prompt.source,
                dispatch_id: None,
            }) {
                // It will never run: take the queue copy the carry just
                // recorded out, give its claim back, and settle the one
                // ending this prompt gets (#3225, rule B's settlement
                // corollary, P2).
                workspace.settle_held_prompt(key, &uuid, prompt.slack_delivery.as_ref());
                tracing::warn!(
                    target: "forge_workspace::session_task",
                    event_name = "held_prompt_delivery_failed",
                    slot = %key.display(),
                    %error,
                    "a prompt held for a successor could not be delivered",
                );
                let reason = "the prompt could not be handed to the successor";
                let (state, source) =
                    forge_not_sent(reason, "the successor's session took no command");
                self.record_queue_ending(&ending_text, reason, ending_source);
                self.emit(SessionUpdate::PromptLifecycle {
                    key: self.key.clone(),
                    uuid: uuid.clone(),
                    state,
                    source,
                });
                if let Some(sender) = sender {
                    workspace.notice_undelivered_message(
                        &sender,
                        key,
                        crate::peers::PeerFailureReason::TargetConnectionFailed,
                    );
                } else {
                    self.notice_to(
                        key,
                        NoticeSeverity::Error,
                        format!("a prompt held for a successor could not be delivered: {first}"),
                    );
                }
            } else {
                // The successor took the prompt and runs it: the board
                // clock's hold is answered.
                workspace.held_prompt_carried(key, &uuid);
            }
        }
    }

    /// Hand the prompts the old occupant never started to its successor.
    ///
    /// **They were accepted, not sent.** A delivery's claim stays in flight
    /// until the prompt starts, so ending an unstarted prompt here would
    /// release the claim for a later sweep to re-offer rather than run it
    /// now: the successor is the seat the words were meant for, and the id
    /// travels with the prompt - the transcript row and the live row share
    /// it, and a cron's pairing is stored under it, so a fresh one would
    /// orphan the row's schedule (#3190, #1815).
    ///
    /// **At-least-once is the floor.** A prompt the trailing history already
    /// carries is settled as sent instead of running again; one whose row
    /// the window tail shed still runs a second time, which is the trade a
    /// read that cannot see the whole transcript forces.
    fn redispatch_lost_queued(
        &self,
        prompts: Vec<crate::protocol::QueuedPrompt>,
        replayed: &ReplayedPrompts,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            self.settle_lost_queued(prompts);
            return;
        };
        let mut unhanded = Vec::new();
        for prompt in prompts {
            if replayed.contains(&prompt) {
                // **The transcript already carries it.** The old occupant
                // started this prompt and its `started` frame went unread;
                // the successor's replayed window holds the row, so the card
                // settles as sent rather than the turn running twice
                // (#3190). The delivery did run, so its claim is committed -
                // settling the attempt by id keeps it exactly once. The take
                // is scoped out of the guard: the commit reads and writes
                // stores, and a pump delivering to this seat waits on the
                // slot's mutex behind it.
                let claim = self.domain.lock().take_slack_claim(&prompt.uuid);
                if let Some(claim) = claim {
                    claim.commit(&workspace);
                }
                let (state, source) = forge_sent("the transcript already carries this prompt");
                self.emit(SessionUpdate::PromptLifecycle {
                    key: self.key.clone(),
                    uuid: prompt.uuid,
                    state,
                    source,
                });
                continue;
            }
            if self.continuation_lost_its_occupant(&prompt.uuid) {
                // **A continuation speaks for the occupant that failed.**
                // Routed into a successor it would start a turn about a
                // history that successor does not carry, and its dispatch
                // would commit a turn nothing serves; the prompt path drops
                // the same prompt on the same grounds (#3190).
                tracing::debug!(
                    target: "forge_workspace::session_task",
                    event_name = "auto_continue_dropped_on_carry",
                    slot = %self.key.display(),
                    uuid = %prompt.uuid,
                    "a continuation's occupant was replaced before it ran; the carry drops it",
                );
                // Nothing runs, so any claim riding it goes back too.
                self.settle_slack_claim(&prompt.uuid, false);
                continue;
            }
            // **Recorded before it is routed.** If the task exits before it
            // takes the queued command, the channel drops it - but the queue
            // still holds it, and teardown settles the queue rather than
            // letting the press vanish (#3190).
            self.record_queued_for_carry(
                &prompt.uuid,
                prompt.source,
                &prompt.text,
                &prompt.attachments,
            );
            // `route`, not `dispatch`: this is a re-delivery of words already
            // recorded, not a new press, so it takes no dispatch entry's
            // command handling.
            if let Err(error) = workspace.route(Command::PromptUnder {
                key: self.key.clone(),
                text: prompt.text.clone(),
                attachments: prompt.attachments.clone(),
                uuid: prompt.uuid.clone(),
                source: prompt.source,
                dispatch_id: None,
            }) {
                tracing::warn!(
                    target: "forge_workspace::session_task",
                    event_name = "replaced_occupant_prompt_redelivery_failed",
                    slot = %self.key.display(),
                    uuid = %prompt.uuid,
                    %error,
                    "a prompt waiting when the occupant was replaced could not be handed to the successor",
                );
                unhanded.push(prompt);
            }
        }
        self.settle_lost_queued(unhanded);
    }

    /// Settle the prompts still in the queue when the occupant went with no
    /// successor to carry them: a failed spawn, a task that died, or a
    /// replacement whose successor never connected. A successor's connect
    /// re-dispatches them instead ([`Self::redispatch_lost_queued`]), so
    /// nothing settled here was ever carried.
    ///
    /// **No row is forged for one that never started.** A live row would have
    /// no read carrier: the transcript keeps only the enqueue attachment and
    /// no start, so a reload would drop it and the two paths would disagree.
    /// The pile's ending line carries the words instead, the same carrier a
    /// refused or discarded prompt uses, and the card settles with it.
    fn settle_lost_queued(&self, prompts: Vec<crate::protocol::QueuedPrompt>) {
        for prompt in prompts {
            // **The queue copy leaves with this ending.** Some callers hand
            // entries the domain no longer holds; a route failure hands one
            // its dispatch just re-added - either way, the ending below is
            // the prompt's only one, so no later settle may find it again
            // (#3225, rule B's settlement corollary, P2).
            self.domain.lock().drop_queued_prompt(&prompt.uuid);
            // **A routed prompt that never started gives its claim back.**
            // The queue entry is the claim's record, so settling the entry
            // settles the claim exactly once. The take is scoped out of the
            // guard: the release is store work.
            let claim = self.domain.lock().take_slack_claim(&prompt.uuid);
            if let (Some(claim), Some(workspace)) = (claim, self.workspace.upgrade()) {
                claim.release(&workspace);
            }
            // **The words are re-announced so the ending line can carry them.**
            // A replacement may already have reset the page's queue to an
            // empty read; the announcement restores the row the discarded
            // state then turns into the one line. A page that still holds the
            // row ignores it by uuid.
            let (state, source) = forge_not_sent(
                "the session ended before this prompt ran",
                "the occupant went with the prompt still waiting",
            );
            self.record_queue_ending(
                &prompt.text,
                "the session ended before this prompt ran",
                prompt.source,
            );
            self.emit(SessionUpdate::PromptQueued {
                key: self.key.clone(),
                uuid: prompt.uuid.clone(),
                source: prompt.source,
                text: prompt.text,
            });
            self.emit(SessionUpdate::PromptLifecycle {
                key: self.key.clone(),
                uuid: prompt.uuid,
                state,
                source,
            });
        }
    }

    pub(crate) fn execute_command(&mut self, cmd: Command) {
        // **A judgment prompt whose handoff ended before it arrived is
        // dropped.** The connect that ended the handoff had no queue entry to
        // settle - the command was still in this channel - so its id is
        // remembered; running it would hand the successor the procedure turn
        // of a handoff that is over (#3225).
        let abandoned_judgment = matches!(
            &cmd,
            Command::PromptUnder { uuid, .. }
                if {
                    let mut domain = self.domain.lock();
                    let abandoned = domain.abandoned_judgment.as_deref() == Some(uuid.as_str());
                    if abandoned {
                        domain.abandoned_judgment = None;
                    }
                    abandoned
                }
        );
        if abandoned_judgment {
            if let Command::PromptUnder { uuid, text, source, .. } = &cmd {
                let reason = "the handoff ended before its brief prompt ran";
                let (state, origin) = forge_not_sent(reason, "the handoff's own prompt");
                self.record_queue_ending(text, reason, *source);
                self.emit(SessionUpdate::PromptLifecycle {
                    key: self.key.clone(),
                    uuid: uuid.clone(),
                    state,
                    source: origin,
                });
            }
            return;
        }
        // **The judgment prompt is the one the swap's gate lets through.**
        // Recognised by the id the handoff recorded for it, so nothing else
        // can pass on its word.
        let judgment_prompt = matches!(
            &cmd,
            Command::PromptUnder { uuid, .. }
                if self.domain.lock().handoff.judgment_uuid.as_deref() == Some(uuid.as_str())
        );
        // A person's prompt arriving while the seat swaps its occupant waits
        // for the successor, exactly as a peer or cron delivery does. It is
        // held before its queued row is recorded, because no session is
        // going to run it here.
        if !judgment_prompt && held_while_swapping(&cmd, &self.key, &self.workspace) {
            return;
        }
        // A prompt's queued row is recorded here, where its id is minted (or
        // is already the caller's) and its source is known: the lifecycle
        // frames that follow name only the id and the state, so this is the
        // one moment that can say what is waiting and who sent it.
        // **Whether this prompt is counted where its dispatch-time row is
        // drawn.** A CLI that reports no starts draws the row here, so the
        // successor watch counts the turn here - but only once the send
        // returns, because a prompt the CLI never took leaves no transcript row
        // to count. **By its words, not its source**: the read path counts
        // every non-synthetic user row whose text passes
        // `counts_as_successor_turn`, so a Forge kick is a turn here too.
        let (cmd, count_at_dispatch, claim_at_dispatch, pre_recorded) = match cmd {
            Command::Prompt { key, text, attachments } => {
                let uuid = forge_sdk::request_id::next_prompt_id();
                let recorded = self.record_queued(&uuid, PromptSource::You, &text, &attachments);
                if !recorded {
                    self.emit_prompt_row(&text, &attachments, &uuid, PromptSource::You);
                }
                let count = !recorded && handoff::counts_as_successor_turn(&text);
                (
                    Command::PromptUnder {
                        key,
                        text,
                        attachments,
                        uuid,
                        source: PromptSource::You,
                        dispatch_id: None,
                    },
                    count,
                    false,
                    false,
                )
            }
            Command::PromptUnder { key, text, attachments, uuid, source, dispatch_id } => {
                // The continuation speaks for the occupant that failed. A
                // `/new` or `/resume` the queue drains ahead of it leaves a
                // replacement under the words, which point at a history the
                // replacement does not carry - so the prompt is dropped
                // rather than handed to it.
                if self.continuation_lost_its_occupant(&uuid) {
                    // The seat's own work, not forge's health: the drop is
                    // the intended outcome, so the record stays behind
                    // RUST_LOG rather than claiming a problem.
                    tracing::debug!(
                        target: "forge_workspace::session_task",
                        event_name = "auto_continue_dropped_occupant_replaced",
                        slot = %self.key.display(),
                        uuid = %uuid,
                        "a continuation's occupant was replaced before it ran; the prompt is dropped",
                    );
                    return;
                }
                let recorded = self.record_queued(&uuid, source, &text, &attachments);
                // **A CLI that cannot follow a queue draws its row here.**
                // A delivery takes the same fallback: nothing else draws it
                // now that the typed update is no longer a row's carrier.
                // The machinery's own prompt keeps the row it forged at
                // dispatch.
                if !recorded && source != PromptSource::Forge {
                    self.emit_prompt_row(&text, &attachments, &uuid, source);
                }
                // **The carry may have recorded it anyway.** Its entry stays
                // until the send returns: a CLI that reports no start
                // settles it at the dispatch, and a failed send must end it
                // unsent rather than leave a Sent card behind (#3225, M3).
                let pre_recorded = !recorded && self.domain.lock().queued_prompt(&uuid).is_some();
                let count = !recorded && handoff::counts_as_successor_turn(&text);
                (
                    Command::PromptUnder { key, text, attachments, uuid, source, dispatch_id },
                    count,
                    // A CLI that reports no start will send no lifecycle
                    // frame: the dispatch itself is the prompt's start, and
                    // the claim settles there rather than waiting for a frame
                    // that never comes.
                    !recorded,
                    pre_recorded,
                )
            }
            other => (other, false, false, false),
        };
        match cmd {
            Command::RespondPermission { key: _, tool_id, outcome } => {
                // Peek the slot kind first; only remove on a kind
                // match so a mismatched response leaves the real
                // waiter intact.
                let mut guard = self.domain.lock();
                let kind_matches = matches!(
                    guard.pending_interactions.get(&tool_id),
                    Some(PendingInteractionSlot::Permission { .. }),
                );
                if kind_matches
                    && let Some(PendingInteractionSlot::Permission { tx, .. }) =
                        guard.pending_interactions.remove(&tool_id)
                {
                    drop(guard);
                    let answered_with = permission_words(&outcome);
                    if tx.send(outcome).is_err() {
                        tracing::warn!(
                            target: "forge_workspace::session_task",
                            slot = %self.key.display(),
                            tool_id = %tool_id,
                            "permission oneshot receiver dropped before response could be sent"
                        );
                    }
                    self.emit(SessionUpdate::PendingInteractionResolved {
                        key: self.key.clone(),
                        tool_id,
                        question_index: None,
                        answered_with,
                    });
                } else if let Some(other) = guard.pending_interactions.get(&tool_id) {
                    tracing::warn!(
                        target: "forge_workspace::session_task",
                        slot = %self.key.display(),
                        tool_id = %tool_id,
                        slot = ?other,
                        "RespondPermission expected Permission slot; got different kind. Outcome dropped, slot preserved."
                    );
                } else {
                    tracing::warn!(
                        target: "forge_workspace::session_task",
                        slot = %self.key.display(),
                        tool_id = %tool_id,
                        "RespondPermission found no pending interaction (already responded or expired)"
                    );
                }
            }
            Command::RespondQuestion { key: _, tool_id, outcome } => {
                // Peek-before-remove - mirror of RespondPermission.
                let mut guard = self.domain.lock();
                let kind_matches = matches!(
                    guard.pending_interactions.get(&tool_id),
                    Some(PendingInteractionSlot::Question { .. }),
                );
                if kind_matches
                    && let Some(PendingInteractionSlot::Question { tx, request, .. }) =
                        guard.pending_interactions.remove(&tool_id)
                {
                    drop(guard);
                    let answered_with = question_words(&outcome);
                    if tx.send(outcome).is_err() {
                        tracing::warn!(
                            target: "forge_workspace::session_task",
                            slot = %self.key.display(),
                            tool_id = %tool_id,
                            "question oneshot receiver dropped"
                        );
                    }
                    self.emit(SessionUpdate::PendingInteractionResolved {
                        key: self.key.clone(),
                        tool_id,
                        question_index: Some(request.question_index),
                        answered_with,
                    });
                } else if let Some(other) = guard.pending_interactions.get(&tool_id) {
                    tracing::warn!(
                        target: "forge_workspace::session_task",
                        slot = %self.key.display(),
                        tool_id = %tool_id,
                        slot = ?other,
                        "RespondQuestion got non-Question slot. Outcome dropped, slot preserved."
                    );
                } else {
                    tracing::warn!(
                        target: "forge_workspace::session_task",
                        slot = %self.key.display(),
                        tool_id = %tool_id,
                        "RespondQuestion found no pending interaction"
                    );
                }
            }
            // Answered by this task's own state machine: a handoff asks for
            // its brief in a turn of its own and only swaps at a turn end.
            // **The entry opens the handoff; the exit completes it.** A call
            // with no note is where a handoff starts; a call carrying the
            // note is the skill's last act, accepted only while this seat is
            // already handing over.
            Command::Handoff { key: _, brief: Some(note) } => self.complete_handoff(note),
            Command::Handoff { key: _, brief: None } => {
                self.request_handoff(forge_primitives::HandoffReason::Manual, None);
            }
            other => {
                let sid = self.session_id_string();
                // **The successor's id, and only once the command is
                // admitted.** `/new` mints and durably records the id it
                // starts under; minting before the in-flight check wrote
                // that id, and the seat's Idle row with it, for a command
                // the check then refused (#3225, M4).
                let given_id = match &other {
                    Command::NewSession { session_id, .. } => session_id.clone(),
                    Command::ResumeSession { session_id, .. } => Some(session_id.clone()),
                    _ => None,
                };
                let replacement =
                    matches!(&other, Command::NewSession { .. } | Command::ResumeSession { .. });
                // **The build's own dispatch is marked on the command.**
                // Matching the window's successor alone admitted any command
                // naming that id, so a double-submitted `/resume <same-id>`
                // dispatched a second replacement (#3225, R3). The mark is
                // the predicate; the successor stays the cross-check.
                let handoff_build =
                    matches!(&other, Command::NewSession { handoff_build: true, .. });
                let mut minted: Option<String> = None;
                // Whether this dispatch marked the domain `replacement_pending`
                // and parked the row: the Err branch below clears it again
                // when the respawn never reached the CLI.
                let mut replacement_admitted = false;
                // **An occupant swap leaves the seat open with no work.**
                // The successor starts parked; the old occupant's work is
                // abandoned with its process, so the row is written Idle
                // directly rather than from the predicate, and the new
                // occupant's own first event syncs it again. Whichever prompt
                // it is sent next is the turn that flips the row.
                if replacement && let Some(workspace) = self.workspace.upgrade() {
                    // **A respawn opens the swap window too.** `/new` and
                    // `/resume` replace the process under the seat with no
                    // handoff to open its gate, and a delivery arriving
                    // between this command and its successor's connect would
                    // otherwise be written into the process on its way out -
                    // or refused by the gap between the two - while the
                    // delivery's claim is already in flight (#3190). The
                    // successor id is the one this command minted or named:
                    // the window closes on that occupant's connect, not on a
                    // login or logout that lands first.
                    //
                    // **One replacement at a time.** A window already open
                    // means a successor is in flight: a second `/new` or
                    // `/resume` is refused with a named notice and starts no
                    // second spawn, rather than overwriting the id the first
                    // connect will match (#3225, C1).
                    //
                    // **A task that has not connected yet still counts.**
                    // One from `start_without_task` has adopted its spawn's
                    // window while `connected_once` is false; gating on the
                    // flag alone let a second command skip the guard, strand
                    // that window and spawn a second successor for the one
                    // seat (#3225, I1).
                    let adopted = self.domain.lock().adopted_attempt;
                    if self.connected_once || adopted.is_some() {
                        let successor = if let Some(successor) = given_id.clone() {
                            successor
                        } else {
                            // **Refuse before minting.** An open window
                            // means this command will not start; a mint
                            // here would record an id on a row another
                            // successor already owns the seat against
                            // (#3225, M4).
                            if workspace.window_in_progress(&self.key) {
                                self.notice_to(
                                    &self.key,
                                    NoticeSeverity::Error,
                                    "a replacement is already in flight on this seat; this \
                                         /new or /resume was not started",
                                );
                                return;
                            }
                            let Some(fresh) = self.fresh_session_id() else {
                                self.notice_to(
                                    &self.key,
                                    NoticeSeverity::Error,
                                    "a /new on this seat could not mint a session id; it \
                                         was not started",
                                );
                                return;
                            };
                            minted = Some(fresh.clone());
                            fresh
                        };
                        match workspace.begin_respawn(&self.key, &successor) {
                            Ok(attempt) => {
                                self.domain.lock().adopted_attempt = Some(attempt);
                            }
                            // **The handoff build's own successor dispatch.**
                            // Its window is already open and names this very
                            // id; the command carries the build's own mark,
                            // so a user command naming the same id is still
                            // a second replacement and is refused below.
                            Err(_)
                                if handoff_build
                                    && adopted.is_some_and(|attempt| {
                                        workspace.successor_is(&self.key, attempt, &successor)
                                    }) => {}
                            Err(_) => {
                                self.notice_to(
                                    &self.key,
                                    NoticeSeverity::Error,
                                    "a replacement is already in flight on this seat; this \
                                     /new or /resume was not started",
                                );
                                return;
                            }
                        }
                    } else if given_id.is_none() {
                        // **No window to own, but the CLI still needs the
                        // id it starts under.** Nothing can refuse this
                        // command now, so the mint is safe here (#3225,
                        // M4).
                        minted = self.fresh_session_id();
                    }
                    self.domain.lock().replacement_pending = true;
                    workspace.record_seat_state(&self.key, crate::store::sessions::SeatState::Idle);
                    replacement_admitted = true;
                }
                // The id the respawned child runs under: the one a handoff
                // supplied or `/new` minted above, the transcript's own for
                // `/resume`. Its gateway segment is stamped from it below, so
                // the binding names the occupant the CLI actually runs as.
                let fresh = match &other {
                    Command::NewSession { session_id, .. } => session_id.clone().or(minted.clone()),
                    _ => None,
                };
                let respawn_id = match &other {
                    Command::NewSession { .. } => fresh.clone(),
                    Command::ResumeSession { session_id, .. } => Some(session_id.clone()),
                    _ => None,
                };
                // A thread's mission lives in its conversation, so a
                // `/new` that emptied it would leave the thread running
                // with no idea what it is for. The launch settings for a
                // `/new` are built without it, so re-deliver the charter
                // the store holds for this slot.
                //
                // Threads only here: an orchestrator has no stored row to read one
                // from, and `stamp_respawn_overrides` below rebuilds its
                // charter and its `ORCHESTRATOR_DELEGATION_PREAMBLE` instead.
                let mut other = other;
                if let Command::NewSession { launch_settings, .. } = &mut other
                    && let Some(charter) =
                        self.workspace.upgrade().and_then(|ws| ws.stored_charter_for(&self.key))
                {
                    launch_settings.charter = Some(charter);
                }
                let documents_root_write = if let Some(respawn_id) = respawn_id.as_deref()
                    && let Some(workspace) = self.workspace.upgrade()
                    && let Command::NewSession { launch_settings, .. }
                    | Command::ResumeSession { launch_settings, .. } = &mut other
                {
                    workspace.stamp_respawn_overrides(
                        &self.key,
                        respawn_id,
                        &self.handle,
                        launch_settings,
                    )
                } else {
                    None
                };
                // **A prompt that never reaches the CLI leaves the queue.**
                // Its card would otherwise wait on a frame no CLI will send,
                // and its words would have no row. Kept before the move; the
                // machinery's own prompt is left out of the row below because
                // the row it forged at dispatch already carries the words,
                // but its queue entry is dropped with every other source: a
                // drained prompt is counted as a turn, so one the CLI never
                // took must not still be in the pile.
                let failed = match &other {
                    Command::PromptUnder { text, attachments, uuid, source, .. }
                        if *source != PromptSource::Forge =>
                    {
                        Some((text.clone(), attachments.clone(), uuid.clone(), *source))
                    }
                    _ => None,
                };
                let dispatched = match &other {
                    Command::PromptUnder { uuid, .. } => Some(uuid.clone()),
                    _ => None,
                };
                // **A `SetModel` moves the seat's gateway binding here,
                // against the occupant this task runs under.** A queued
                // `/new` or `/resume` already moved the registration and
                // retired the predecessor's segment, so the rebind must use
                // the task's own session id at execution time, not a
                // route-time pool snapshot. With no session id the dispatch
                // is refused below and no rebind runs.
                let set_model_rebind = match (&other, sid.as_deref()) {
                    (Command::SetModel { model, .. }, Some(session)) => {
                        if let Some(workspace) = self.workspace.upgrade() {
                            workspace.rebind_gateway_for_model(&self.key, session, model);
                            Some((session.to_owned(), model.clone()))
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Err(err) = execute_command_via_handle(
                    &self.handle,
                    &self.key,
                    sid.as_deref(),
                    fresh,
                    other,
                ) {
                    // **A replacement that never reached the CLI started
                    // nothing.** The old occupant keeps running, so the
                    // marker clears and the row follows the domain's own
                    // predicate again rather than staying Idle for a
                    // successor that never came (and `sync_seat_working`
                    // skipping for the rest of the seat's life). The write
                    // is under the same domain guard as every other
                    // predicate writer.
                    if replacement_admitted && let Some(workspace) = self.workspace.upgrade() {
                        let mut guard = self.domain.lock();
                        guard.replacement_pending = false;
                        let working = guard.working();
                        workspace.record_seat_working(&self.key, working);
                    }
                    // A `SetModel` that never reached the CLI rolls back the
                    // binding its rebind moved (or unbinds the segment it
                    // bound), on the same segment it moved. With no session
                    // id no rebind ran, so there is nothing to roll back.
                    if let Some((session, model)) = set_model_rebind
                        && let Some(workspace) = self.workspace.upgrade()
                    {
                        workspace.rollback_model_rebind(&self.key, &session, &model);
                    }
                    // The old occupant stays when the dispatch fails, so the
                    // remembered root goes back to the one it had before the
                    // stamp unless a later write has superseded it.
                    if let Some(write) = documents_root_write
                        && let Some(workspace) = self.workspace.upgrade()
                    {
                        workspace.rollback_documents_root(write);
                    }
                    let mut unstarted_prompt = None;
                    let held = dispatched.as_deref().is_some_and(|uuid| {
                        let mut guard = self.domain.lock();
                        let queued = guard.queued_prompt(uuid).cloned();
                        let held = queued.is_some();
                        guard.drop_queued_prompt(uuid);
                        if held {
                            unstarted_prompt = queued;
                        }
                        held
                    });
                    // **The claim goes back whether or not a queue entry
                    // exists.** A lifecycle-less CLI records no entry at
                    // dispatch, so a release gated on `held` left the
                    // dispatcher-recorded claim in flight for ever, refreshed
                    // by every sweep (#3225, W3).
                    let unstarted_claim = dispatched
                        .as_deref()
                        .and_then(|uuid| self.domain.lock().take_slack_claim(uuid));
                    // The dispatch failed, so a carried delivery never
                    // reached the CLI: give its claim back to the sweep.
                    if let (Some(claim), Some(workspace)) =
                        (unstarted_claim, self.workspace.upgrade())
                    {
                        claim.release(&workspace);
                    }
                    // A Forge prompt has no row of its own here: only the
                    // lifecycle below is its carrier.
                    let forge_source = failed.is_none();
                    if let Some((text, attachments, uuid, source)) = failed
                        && held
                    {
                        self.emit_prompt_row(&text, &attachments, &uuid, source);
                        // The dispatch failed, so the prompt never reached
                        // the CLI: its own refusal says so, and the row
                        // above keeps the words visible.
                        let (state, origin) = forge_not_sent(
                            "the CLI could not be sent this prompt",
                            "the dispatch to the agent failed",
                        );
                        self.record_queue_ending(
                            &text,
                            "the CLI could not be sent this prompt",
                            source,
                        );
                        self.emit(SessionUpdate::PromptLifecycle {
                            key: self.key.clone(),
                            uuid,
                            state,
                            source: origin,
                        });
                    }
                    // **A pre-recorded carry that never reached the CLI
                    // ends unsent.** Its row was drawn above only for a user
                    // source, so the machinery's own prompt gets the
                    // lifecycle alone: no start frame will ever come, and a
                    // Sent card would say nothing ran (#3225, M3). The
                    // pending-send marker is the same statement when the
                    // capability was still unknown at the dispatch: the
                    // entry was a carry, and no start frame follows a send
                    // that failed.
                    if forge_source
                        && let Some(prompt) = unstarted_prompt
                        && (pre_recorded || prompt.pending_send)
                    {
                        let (state, origin) = forge_not_sent(
                            "the CLI could not be sent this prompt",
                            "the dispatch to the agent failed",
                        );
                        self.record_queue_ending(
                            &prompt.text,
                            "the CLI could not be sent this prompt",
                            prompt.source,
                        );
                        self.emit(SessionUpdate::PromptLifecycle {
                            key: self.key.clone(),
                            uuid: prompt.uuid,
                            state,
                            source: origin,
                        });
                    }
                    tracing::warn!(
                        target: "forge_workspace::session_task",
                        slot = %self.key.display(),
                        error = %err,
                        "agent command dispatch failed; bridge channel closed?"
                    );
                    // Surface it - a view may already have committed
                    // optimistic state (Thinking, a flipped chip) that
                    // unwinds only when the failure is visible.
                    self.emit(SessionUpdate::TurnError {
                        key: self.key.clone(),
                        message: err.to_string(),
                        class: None,
                        terminal_reason: None,
                    });
                } else {
                    if count_at_dispatch {
                        // **Only a prompt the CLI took is a turn.** The row
                        // drawn above a failed send is a NotSent row; the
                        // transcript will hold no user turn for it.
                        self.count_successor_prompt();
                    }
                    // **A frame-less CLI's dispatch is its start.** No
                    // lifecycle frame will follow it, so the claim settles
                    // here, on the send that landed.
                    if claim_at_dispatch && let Some(uuid) = dispatched.as_deref() {
                        self.settle_slack_claim(uuid, true);
                    }
                    // **A pre-recorded carry leaves the queue now that the
                    // send landed**, and its card settles as sent with it.
                    if pre_recorded && let Some(uuid) = dispatched.as_deref() {
                        let present = {
                            let mut guard = self.domain.lock();
                            let present = guard.queued_prompt(uuid).is_some();
                            guard.drop_queued_prompt(uuid);
                            present
                        };
                        if present {
                            let (state, source_note) =
                                forge_sent("this CLI reports no start, so the core drew it");
                            self.emit(SessionUpdate::PromptLifecycle {
                                key: self.key.clone(),
                                uuid: uuid.to_owned(),
                                state,
                                source: source_note,
                            });
                        }
                    }
                    // **The send has happened, so the marker's job is
                    // done.** With the capability still unknown at the
                    // dispatch the entry stays, and the init drain that
                    // learns the CLI reports no starts must be free to
                    // settle it (#3225, R6).
                    if let Some(uuid) = dispatched.as_deref() {
                        self.domain.lock().clear_queued_prompt_pending_send(uuid);
                    }
                }
            }
        }
    }

    /// Whether `uuid` is the continuation forge sent for this seat and the
    /// occupant it was sent for is no longer the one here.
    ///
    /// **The marker is spent only when the prompt is known lost.** The first
    /// dispatch's own check sees the arming intact (it is the occupant's
    /// own), and a swap after that dispatch must still recognise the
    /// continuation to drop it; clearing on the first look would let the
    /// carry hand it to the successor (#3190). A later auto-continue
    /// overwrites the marker, and a prompt that ran leaves it matching
    /// nothing queued.
    fn continuation_lost_its_occupant(&self, uuid: &str) -> bool {
        let mut guard = self.domain.lock();
        let Some((sent, armed_for)) = guard.auto_continue_queued.as_ref() else {
            return false;
        };
        if sent != uuid {
            return false;
        }
        let lost = armed_for.as_ref() != guard.session_id.as_ref();
        if lost {
            guard.auto_continue_queued = None;
        }
        lost
    }

    /// Settle the Slack claim `uuid` carries: committed when the CLI started
    /// the prompt, released when the prompt ended before starting.
    ///
    /// **The claim rides the queue, not the route.** A routed prompt's
    /// delivery is not done until the successor's CLI takes it; settling at
    /// route would count a message delivered that a dying occupant never
    /// ran. `take` makes it exactly once, so a `started` followed by a
    /// `completed` commits once.
    fn settle_slack_claim(&self, uuid: &str, commit: bool) {
        let Some(claim) = self.domain.lock().take_slack_claim(uuid) else { return };
        let Some(workspace) = self.workspace.upgrade() else { return };
        if commit {
            claim.commit(&workspace);
        } else {
            claim.release(&workspace);
        }
    }

    /// Close the replacement window this task adopted: the one it opened for
    /// its own `/new`/`/resume`/handoff, or the one its spawn adopted.
    ///
    /// `session_id` is the connecting occupant for a successor's close; a
    /// connect under any other id takes nothing. The close is by attempt, so
    /// a superseded task's teardown can never take a later spawn's window.
    fn close_adopted_window(
        &self,
        key: &SessionSlot,
        session_id: Option<&str>,
        via: &'static str,
    ) -> Option<crate::handoff::ClosedWindow> {
        let attempt = self.domain.lock().adopted_attempt?;
        let workspace = self.workspace.upgrade()?;
        let closed = match session_id {
            Some(session_id) => workspace.close_successor(key, attempt, session_id),
            // The task that adopted the attempt is the one closer entitled
            // to take an adopted window; a settler's `close_window` refuses
            // it (#3225, W1).
            None => workspace.close_owned_window(key, attempt, via),
        };
        if closed.is_some() {
            self.domain.lock().adopted_attempt = None;
        }
        closed
    }

    /// Snapshot the session id stamped on `DomainSession`, formatted
    /// as a `String`. Most agent commands need the wire session_id;
    /// returns `None` when the bridge hasn't emitted its first
    /// `Connected` yet.
    fn session_id_string(&self) -> Option<String> {
        self.domain.lock().session_id.as_ref().map(std::string::ToString::to_string)
    }

    /// Send `update` to the workspace fan-out; log when no subscriber
    /// took it, so a regression there leaves a trail.
    // TODO(forge): gate emits on a per-task session epoch so a superseded
    // task (its slot re-spawned by a resume or an account switch) can't
    // emit a stale update onto its successor during the brief
    // post-supersession drain. Slot keying neither creates nor widens
    // that window - the successor holds the same slot either way - and
    // the switch stays idle-gated, so it is low-risk today.
    fn emit(&self, update: SessionUpdate) {
        if !self.update_tx.send(update) {
            tracing::warn!(
                target: "forge_workspace::session_task",
                slot = %self.key.display(),
                "no SessionUpdate subscriber took the event"
            );
        }
    }

    /// One of the core's own lines about `key`, with a fresh id so the live
    /// frame and the message it becomes are one row.
    fn notice_to(&self, key: &SessionSlot, severity: NoticeSeverity, text: impl Into<String>) {
        self.emit(SessionUpdate::Notice {
            key: key.clone(),
            id: crate::protocol::new_notice_id(),
            severity,
            text: text.into(),
        });
    }

    /// Record the ending a page that attaches later reads, beside the frame
    /// the attached pages draw now.
    fn record_queue_ending(&self, text: &str, reason: &str, source: PromptSource) {
        self.domain.lock().record_queue_ending(text.to_owned(), reason.to_owned(), source);
    }

    /// Flush `caller`'s buffered review activity into its batched
    /// notices. Every path a turn can end on calls this, so it has to be
    /// idempotent: `drain_review_activity` removes the buffer, and a
    /// caller with nothing buffered yields no notices. A turn that ended
    /// normally therefore leaves the teardown drains with nothing to do.
    ///
    /// `caller` is explicit because the replacement path drains a key
    /// that `DomainSession.key` is about to move off, and the buffer
    /// entry becomes unreachable once it has.
    fn drain_review_activity_for(&self, caller: &SessionSlot) {
        let Some(workspace) = self.workspace.upgrade() else { return };
        for update in workspace.drain_review_activity(caller) {
            self.emit(update);
        }
    }

    /// The id a `/new` starts under: a fresh one, recorded against the row
    /// this session belongs to, so a restart re-enters the new session
    /// rather than the one `/new` replaced. `None` when the session has no
    /// row to record against, which leaves the CLI to pick its own id.
    fn fresh_session_id(&self) -> Option<String> {
        Some(self.workspace.upgrade()?.fresh_session_id_for(&self.key))
    }

    /// Give a successor the brief its swap wrote, as its first turn. The
    /// brief forges its own row, which the client draws as the handoff
    /// procedure.
    fn deliver_pending_brief(&mut self, key: &SessionSlot, occupant: &str) {
        let Some(workspace) = self.workspace.upgrade() else { return };
        let Some(pending) = workspace.take_pending_brief(key) else { return };
        if pending.to != occupant {
            tracing::debug!(
                target: "forge_workspace::session_task",
                event_name = "handoff_brief_occupant_mismatch",
                slot = %key.display(),
                written_for = %pending.to,
                occupant = %occupant,
                "the handoff brief was written for another occupant; it is not given",
            );
            return;
        }
        // The brief is a handoff procedure prompt, so it mints under the
        // procedure prefix like the judgment prompt; every `forge_nudge_`
        // check still matches it, and the judgment is recognised by its exact
        // `judgment_uuid`.
        let uuid = forge_sdk::request_id::next_handoff_prompt_id();
        // The brief's own first line names the pair that handed over; kept
        // before the text moves into the dispatch.
        let first = pending.text.lines().next().unwrap_or_default().to_owned();
        if let Err(error) = workspace.dispatch_handoff_brief(key, pending.text, uuid) {
            tracing::warn!(
                target: "forge_workspace::session_task",
                event_name = "handoff_brief_delivery_failed",
                slot = %key.display(),
                %error,
                "the handoff brief could not be delivered to its successor",
            );
            // **The successor is told.** A seat that connected and got no
            // brief looks like a session that started empty; the brief's first
            // line names the session that handed over, and `/resume` is the
            // recovery.
            self.notice_to(
                key,
                NoticeSeverity::Error,
                format!(
                    "the handoff brief could not be delivered to this session ({first}); \
                     resume the session that handed over with /resume"
                ),
            );
        }
    }

    /// The skill's last act: the note the successor's brief carries.
    ///
    /// **Only while this seat is already handing over.** The entry is
    /// `/handoff` or the automatic trigger; a call with no handoff in flight has no
    /// turn to belong to and is stated as refused, never turned into a start.
    fn complete_handoff(&mut self, note: String) {
        let mut domain = self.domain.lock();
        // **`parked` alone is not a running handoff.** A request parked for a
        // busy turn has no procedure turn yet, so an exit call cannot belong
        // to it; the facade's gate refuses that call before it arrives.
        if !domain.handoff.awaiting {
            drop(domain);
            self.notice_to(
                &self.key,
                NoticeSeverity::Error,
                "agents__handoff completes a running handoff; a handoff starts at /handoff \
                 or at the automatic trigger (fill or compaction)",
            );
            return;
        }
        domain.handoff.supplied = Some(note);
    }

    /// A handoff was asked for. The seat must be otherwise idle - no turn,
    /// no queued prompt, nothing parked on an answer - or the request waits
    /// for the next turn end: a handoff is never injected into a turn, and
    /// its prompt must run as a turn of its own.
    fn request_handoff(
        &mut self,
        reason: forge_primitives::HandoffReason,
        fill: Option<handoff::FillReading>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else { return };
        // A handoff's swap or a `/new`/`/resume` respawn already replacing the
        // occupant: neither leaves a seat for a handoff to run on.
        if workspace.window_in_progress(&self.key) {
            tracing::debug!(
                target: "forge_workspace::session_task",
                event_name = "handoff_requested_during_swap",
                slot = %self.key.display(),
                "a replacement window is already open on this seat; this request is dropped",
            );
            return;
        }
        {
            let mut domain = self.domain.lock();
            if domain.handoff.in_progress() {
                tracing::debug!(
                    target: "forge_workspace::session_task",
                    event_name = "handoff_already_running",
                    slot = %self.key.display(),
                    "a handoff is already running; this request is dropped",
                );
                return;
            }
            if !domain.is_idle_for_handoff() {
                domain.handoff.reason = Some(reason);
                domain.handoff.fill = fill;
                domain.handoff.parked = true;
                return;
            }
            // The reason rides to the row even on the immediate path.
            domain.handoff.reason = Some(reason);
            domain.handoff.fill = fill;
        }
        self.begin_handoff();
    }

    /// Start the handoff's own turn.
    ///
    /// **The swap's gate opens HERE**, at the decision, not when the brief is
    /// built: everything the seat is sent from this point waits for the
    /// successor, and only the judgment prompt is let through.
    fn begin_handoff(&mut self) {
        if self.session_id_string().is_none() {
            self.notice_to(
                &self.key,
                NoticeSeverity::Error,
                "a handoff needs a connected session; this seat has none yet",
            );
            return;
        }
        let Some(workspace) = self.workspace.upgrade() else { return };
        // **One window at a time on a seat.** A swap or respawn already
        // building is a state in which this task's own request state reads as
        // idle, so the gate is the authority, not the domain.
        if workspace.window_in_progress(&self.key) {
            tracing::debug!(
                target: "forge_workspace::session_task",
                event_name = "handoff_begin_during_swap",
                slot = %self.key.display(),
                "a replacement window is already open on this seat; this handoff is dropped",
            );
            return;
        }
        // **The seat is re-checked here, not only where the request was
        // parked.** A prompt can be committed between that park and this
        // boundary; beginning on top of it is what folds the judgment prompt
        // into someone else's turn.
        {
            let mut domain = self.domain.lock();
            if !domain.is_idle_for_handoff() {
                domain.handoff.parked = true;
                return;
            }
        }
        // The check above and this open are not one lock; a second open is
        // refused rather than taking a seat another window owns in between,
        // which is the answer that must not spawn a second successor.
        let Ok(attempt) =
            workspace.open_replacement_for_task(&self.key, crate::handoff::WindowKind::Handoff)
        else {
            tracing::debug!(
                target: "forge_workspace::session_task",
                event_name = "handoff_begin_lost_the_seat",
                slot = %self.key.display(),
                "another window took the seat between the check and the begin",
            );
            return;
        };
        {
            let mut domain = self.domain.lock();
            domain.handoff.swap_token = Some(attempt);
            domain.adopted_attempt = Some(attempt);
        }
        // **The procedure's own marker.** The judgment prompt is the handoff
        // turn's opener, so a view draws it as the procedure rather than as an
        // ordinary machinery nudge; the longer prefix is that marker and still
        // reads as the machinery's to every existing check.
        let uuid = forge_sdk::request_id::next_handoff_prompt_id();
        {
            let mut domain = self.domain.lock();
            domain.handoff.awaiting = true;
            domain.handoff.judgment_uuid = Some(uuid.clone());
            domain.handoff.judgment_started = false;
        }
        // **The seat stands down before its own prompt lands.** A page already
        // open learns the handoff here; the record carries the same fact for a
        // page that attaches after this frame.
        self.emit(SessionUpdate::MachineTurn {
            key: self.key.clone(),
            machine: Some(forge_primitives::runtime_view::MachineTurn::Handoff),
        });
        let text = handoff::judgment_prompt();
        let deadline_uuid = uuid.clone();
        if let Err(error) = workspace.dispatch_handoff_prompt(&self.key, text, uuid) {
            {
                let mut domain = self.domain.lock();
                domain.handoff = crate::domain_session::HandoffState::default();
                domain.adopted_attempt = None;
            }
            self.emit(SessionUpdate::MachineTurn { key: self.key.clone(), machine: None });
            // Nothing is coming to hand over to, so the gate must not keep
            // holding prompts for it.
            let held = workspace
                .close_owned_window(&self.key, attempt, "handoff_dispatch_failed")
                .map_or_else(Vec::new, |c| c.held);
            if !held.is_empty() {
                tracing::warn!(
                    target: "forge_workspace::session_task",
                    event_name = "handoff_prompts_dropped",
                    slot = %self.key.display(),
                    held = held.len(),
                    "the handoff could not ask for its brief; prompts held for it were dropped",
                );
            }
            for prompt in held {
                // Nothing held here will run: a Slack delivery it carried -
                // or one routed before the hold, whose record is the
                // domain's - goes back to its sweep.
                workspace.settle_held_prompt(
                    &self.key,
                    &prompt.uuid,
                    prompt.slack_delivery.as_ref(),
                );
                // The press never ran, so its composer mark settles here with
                // its reason on the item itself.
                let (state, source) = forge_not_sent(
                    "the handoff failed before this prompt could run",
                    "the occupant never asked for its brief",
                );
                self.record_queue_ending(
                    &prompt.text,
                    "the handoff failed before this prompt could run",
                    prompt.source,
                );
                self.emit(SessionUpdate::PromptLifecycle {
                    key: self.key.clone(),
                    uuid: prompt.uuid.clone(),
                    state,
                    source,
                });
                if let Some(sender) = &prompt.sender {
                    workspace.notice_undelivered_message(
                        sender,
                        &self.key,
                        crate::peers::PeerFailureReason::TargetConnectionFailed,
                    );
                }
            }
            self.emit(SessionUpdate::TurnError {
                key: self.key.clone(),
                message: format!("the handoff could not ask for its brief: {error}"),
                class: None,
                terminal_reason: None,
            });
            return;
        }
        // **The last backstop.** A prompt that never starts produces no turn
        // whose Result would finish the handoff, and the CLI may advertise no
        // lifecycle frames at all - so a judgment that has not started by the
        // deadline ends the handoff rather than holding the gate for the life
        // of the seat.
        let workspace = Arc::clone(&workspace);
        let domain = Arc::clone(&self.domain);
        let update_tx = self.update_tx.clone();
        let key = self.key.clone();
        tokio::spawn(async move {
            tokio::time::sleep(handoff::JUDGMENT_DEADLINE).await;
            // **The timer takes no liveness read of its own: the guard
            // checks that the handoff still awaits its brief and the CLI has
            // not started it, and settles only then.**
            Self::abort_handoff_state(
                &workspace,
                &domain,
                &update_tx,
                &key,
                "the handoff's brief never started; this session continues",
                HandoffSettlement::Deadline { judgment_uuid: deadline_uuid.as_str() },
            );
        });
    }

    /// The same frame, naming the dispatch that owns it.
    ///
    /// A sub-agent's frames carry the dispatch their parent fired, and only
    /// the outermost dispatch is a card, so a deeper frame names no expansion;
    /// a `permission_denied` frame names the agent and no dispatch at all.
    /// Both walk the tracker's parent links to the owning card, and a frame
    /// whose chain reaches none is left alone.
    ///
    /// **The attribution happens as the frame crosses**, before the domain
    /// fold, because the folds downstream read the parent too: a task frame
    /// the CLI sends unparented is the seat's own until this stamp says
    /// otherwise, and the live-task hold would take a sub-agent's command for
    /// the session's.
    fn attribute_dispatch(&self, msg: &mut forge_primitives::Message) {
        let (held, owner) = {
            let domain = self.domain.lock();
            let tracker = &domain.card_tracker;
            match &*msg {
                forge_primitives::Message::Assistant { parent_tool_use_id, .. }
                | forge_primitives::Message::User { parent_tool_use_id, .. }
                | forge_primitives::Message::StopHookSummary { parent_tool_use_id, .. } => {
                    let held = parent_tool_use_id.as_deref().filter(|id| !id.trim().is_empty());
                    (
                        held.map(str::to_owned),
                        held.and_then(|id| tracker.owning_dispatch(id)).map(str::to_owned),
                    )
                }
                // A refusal the CLI sent names the agent and no dispatch; an
                // already-stamped one names the dispatch. The agent is the
                // task id the roster opened a dispatch's call with.
                forge_primitives::Message::PermissionDenied { extras, .. } => {
                    let parent = crate::conversation_turns::stamped_parent(extras)
                        .filter(|id| !id.trim().is_empty());
                    let owner = match parent {
                        Some(parent) => tracker.owning_dispatch(parent),
                        None => extras
                            .get("agent_id")
                            .and_then(serde_json::Value::as_str)
                            .and_then(|agent| tracker.dispatch_of(agent)),
                    };
                    (parent.map(str::to_owned), owner.map(str::to_owned))
                }
                // **A task's own lifecycle frame names the call whose task it
                // is, or only the task, which the roster links to that call -
                // and never a dispatch.** So a command an instance ran drew
                // its ending as a session-level notice while the call it
                // ends sits inside the instance's card. The call the instance
                // made is the link. Frames that name the dispatch itself are
                // the dispatch's own rows: its call row reads them, so they
                // stay in the chat.
                forge_primitives::Message::TaskStarted { tool_use_id, extras, .. }
                | forge_primitives::Message::TaskProgress { tool_use_id, extras, .. }
                | forge_primitives::Message::TaskNotification { tool_use_id, extras, .. } => {
                    if already_attributed(extras) {
                        return;
                    }
                    let call = tool_use_id.as_deref().filter(|id| !id.trim().is_empty());
                    let owner = call
                        .and_then(|call| tracker.owning_dispatch(call))
                        .filter(|owner| Some(*owner) != call);
                    (None, owner.map(str::to_owned))
                }
                forge_primitives::Message::TaskUpdated { task_id, extras, .. } => {
                    if already_attributed(extras) {
                        return;
                    }
                    let call = tracker.call_of_task(task_id);
                    let owner = call
                        .and_then(|call| tracker.owning_dispatch(call))
                        .filter(|owner| Some(*owner) != call);
                    (None, owner.map(str::to_owned))
                }
                _ => return,
            }
        };
        let Some(owner) = owner else {
            // The frame keeps the parent the wire gave it; a nested id draws
            // nowhere, so the tracker's own record is the only trace.
            if let Some(held) = held.as_deref() {
                tracing::debug!(
                    target: "forge_workspace::subagent_cards",
                    event_name = "subagent_frame_without_a_card",
                    parent = %held,
                    "a parented frame resolves to no card; it keeps the parent the wire gave it",
                );
            }
            return;
        };
        if held.as_deref() == Some(owner.as_str()) {
            return;
        }
        match msg {
            forge_primitives::Message::Assistant { parent_tool_use_id, .. }
            | forge_primitives::Message::User { parent_tool_use_id, .. }
            | forge_primitives::Message::StopHookSummary { parent_tool_use_id, .. } => {
                *parent_tool_use_id = Some(owner);
            }
            forge_primitives::Message::PermissionDenied { extras, .. }
            | forge_primitives::Message::TaskStarted { extras, .. }
            | forge_primitives::Message::TaskProgress { extras, .. }
            | forge_primitives::Message::TaskUpdated { extras, .. }
            | forge_primitives::Message::TaskNotification { extras, .. } => {
                extras.insert(
                    crate::conversation_turns::DISPATCH_PARENT.to_owned(),
                    serde_json::Value::String(owner),
                );
            }
            _ => {}
        }
    }

    /// Hold the assistant text of a running judgment turn.
    fn capture_judgment(&self, message: &forge_primitives::Message) {
        let forge_primitives::Message::Assistant { message: envelope, parent_tool_use_id, .. } =
            message
        else {
            return;
        };
        // **A sub-agent's text is not the turn's note.** An agentic judgment
        // turn spawns Task work, and its frames arrive in the same stream;
        // letting one overwrite the note would hand the successor a thread's
        // line as the brief.
        if forge_primitives::names_a_dispatch(parent_tool_use_id.as_deref()) {
            return;
        }
        let mut domain = self.domain.lock();
        if !domain.handoff.awaiting {
            return;
        }
        if let Some(text) = handoff::assistant_text(&envelope.content) {
            domain.handoff.judgment = Some(text);
        }
    }

    /// Act on a turn that ended normally: finish a running handoff, or start
    /// one that arrived while the turn was running.
    fn after_turn_ended(&mut self) {
        // The Result's fold already served the boundary's turn and cleared
        // its mirrors (`DomainSession::end_turn`), so the idle gate below
        // reads the ended turn as settled.
        self.measure_successor_at_boundary();
        let (awaiting, started, lifecycle_correlates, parked, reason) = {
            let mut domain = self.domain.lock();
            let awaiting = domain.handoff.awaiting;
            let started = domain.handoff.judgment_started;
            // A CLI that never advertised the lifecycle frames cannot say
            // which prompt a turn belongs to; the idle gate is then the
            // whole of the correlation.
            let correlates = domain.lifecycle_frames == Some(true);
            let parked = if awaiting { false } else { std::mem::take(&mut domain.handoff.parked) };
            (awaiting, started, correlates, parked, domain.handoff.reason.unwrap_or_default())
        };
        if awaiting {
            if lifecycle_correlates && !started {
                // Some other turn ended - the continuation a failed turn
                // fired, or a prompt sent before the handoff. It is not the
                // judgment turn, so its prose is not the brief.
                tracing::debug!(
                    target: "forge_workspace::session_task",
                    event_name = "handoff_judgment_turn_not_ours",
                    slot = %self.key.display(),
                    "a turn ended without the judgment prompt starting; the handoff waits",
                );
                return;
            }
            let judgment = {
                let mut domain = self.domain.lock();
                // **A note is whatever the turn ended on.** forge prescribes
                // no shape for it, so any non-empty note is the brief; the
                // exit call's note wins when both sources have one.
                let supplied = domain.handoff.supplied.take();
                let captured = domain.handoff.judgment.take();
                // **Whether the exit call carried a note at all**, which is not
                // the same as whether its note carried content: a shell like
                // `## Next` parses to nothing but is not an absent call.
                let from_tool_call = supplied.is_some();
                let from_turn_text = captured.is_some();
                domain.handoff.judgment_started = false;
                // **The exit call is the deliberate act; a turn that simply
                // ended is not.** Both are accepted for their text, but a note
                // taken from the closing text is marked so the successor can
                // tell it from one its predecessor chose to pass.
                if let Some(text) = supplied.filter(|text| handoff::parses_as_note(text)) {
                    handoff::parse_judgment(&text)
                } else if let Some(text) = captured.filter(|text| handoff::parses_as_note(text)) {
                    let why = if from_tool_call {
                        "the exit call's note carried no content; this is the session's closing \
                         text"
                    } else {
                        "the exit call carried no note; this is the session's closing text"
                    };
                    tracing::info!(
                        target: "forge_workspace::session_task",
                        event_name = "handoff_note_from_turn_text",
                        slot = %self.key.display(),
                        from_tool_call,
                        chars = text.chars().count(),
                        "the turn's closing text is the judgment half; the exit call's own note \
                         was absent or carried no content",
                    );
                    let mut sections = handoff::parse_judgment(&text);
                    sections.insert(
                        0,
                        forge_primitives::HandoffSection {
                            label: "source".to_owned(),
                            lines: vec![why.to_owned()],
                        },
                    );
                    sections
                } else {
                    // **The successor is told the note is missing; this is the
                    // trail that says so.** Either source can be a shell with
                    // no content - a headings-only reply parses to nothing -
                    // so the two fields name what forge had in hand.
                    tracing::warn!(
                        target: "forge_workspace::session_task",
                        event_name = "handoff_note_rejected",
                        slot = %self.key.display(),
                        from_tool_call,
                        from_turn_text,
                        "the handoff turn produced no note; the successor is told the note did \
                         not arrive",
                    );
                    handoff::missing_note()
                }
            };
            self.swap(reason, judgment);
            return;
        }
        if parked {
            self.begin_handoff();
            return;
        }
        self.maybe_trigger_handoff();
    }

    /// A cancelled judgment turn ends the handoff rather than finishing it:
    /// the reader stopped the prompt the brief was coming from, so the seat
    /// keeps its session and what waited during the swap goes back to it.
    fn abort_cancelled_handoff(&mut self) {
        let (awaiting, started, correlates, judgment_uuid) = {
            let domain = self.domain.lock();
            (
                domain.handoff.awaiting,
                domain.handoff.judgment_started,
                domain.lifecycle_frames == Some(true),
                domain.handoff.judgment_uuid.clone(),
            )
        };
        if !awaiting || (correlates && !started) {
            return;
        }
        // Awaiting a brief always names its judgment prompt; without the id
        // the guard has nothing to match and the abort settles nothing.
        let Some(judgment_uuid) = judgment_uuid else { return };
        self.abort_handoff(
            "the handoff's brief was cancelled; this session continues",
            HandoffSettlement::AlreadyServed { judgment_uuid: judgment_uuid.as_str() },
        );
    }

    /// End a handoff that will not finish: clear its state, close its gate,
    /// hand back what the gate held, and tell the seat why.
    ///
    /// **Every way the judgment prompt can settle without running lands
    /// here.** A prompt the reader cancels, or the CLI refuses or discards,
    /// never produces the turn whose Result would finish the handoff - and
    /// left alone it would hold the gate open and drop every later handoff
    /// for the life of the seat.
    fn abort_handoff(&mut self, why: &str, abort: HandoffSettlement<'_>) {
        let Some(workspace) = self.workspace.upgrade() else { return };
        Self::abort_handoff_state(&workspace, &self.domain, &self.update_tx, &self.key, why, abort);
    }

    /// End a running handoff from wherever can reach the seat's state: the
    /// task itself for a cancel or a settlement, and the deadline task when
    /// the judgment prompt never starts.
    fn abort_handoff_state(
        workspace: &Arc<crate::Workspace>,
        domain: &Arc<parking_lot::Mutex<crate::domain_session::DomainSession>>,
        update_tx: &crate::update_fanout::UpdateFanout,
        key: &SessionSlot,
        why: &str,
        abort: HandoffSettlement<'_>,
    ) {
        // **Only the slot's live domain owns its row and its handoff
        // frames.** A task or a detached deadline holds the domain it was
        // spawned with; once another domain owns the slot (a heal, a close
        // and reopen) or the slot was released, the abort still settles that
        // old domain and closes its own window, writes no row, routes no
        // hold, and sends no handoff frames (`PromptQueued`, `MachineTurn`,
        // `Notice`) - only each held prompt's `NotSent` ending leaves on this
        // slot (a prompt with a sender still gets its undelivered notice on
        // the sender's seat), so the press is not left waiting. The handles
        // guard is held across the settle and the row write so the ownership
        // check cannot race a replacement (lock order: domain_handles ->
        // domain -> db).
        let handles_guard = workspace.domain_handles.lock();
        let owns = handles_guard.get(key).is_some_and(|held| Arc::ptr_eq(held, domain));
        let (queued_judgment, swap_token) = {
            let mut guard = domain.lock();
            // **The handoff must still be the one this abort is armed for.**
            // The lock is taken under the handles guard, so the check and
            // the settle are one critical section: a deadline that finds
            // its brief started, or any abort whose handoff was settled (or
            // replaced) in the gap, returns having changed nothing - no
            // reset, no ended turn, no row write and no frame. The same
            // state says whether the judgment prompt's committed turn is
            // the abort's: the `Deadline` and `Unstarted` paths end a
            // prompt whose dispatch commit is still open, while the
            // cancelled-Result fold already served its turn.
            let (still_awaiting, owns_turn) = match abort {
                HandoffSettlement::Deadline { judgment_uuid } => (
                    guard.handoff.awaiting
                        && !guard.handoff.judgment_started
                        && guard.handoff.judgment_uuid.as_deref() == Some(judgment_uuid),
                    true,
                ),
                HandoffSettlement::Unstarted { judgment_uuid } => (
                    guard.handoff.awaiting
                        && guard.handoff.judgment_uuid.as_deref() == Some(judgment_uuid),
                    true,
                ),
                HandoffSettlement::AlreadyServed { judgment_uuid } => (
                    guard.handoff.awaiting
                        && guard.handoff.judgment_uuid.as_deref() == Some(judgment_uuid),
                    false,
                ),
            };
            if !still_awaiting {
                return;
            }
            // **The judgment prompt is the handoff's own.** A brief that
            // never started is still in the queue, and the reset below erases
            // the id that let the prompt path recognise it - so it would
            // later be carried to a successor as an ordinary Forge prompt.
            // Take it out here and settle it with the handoff.
            let judgment = guard.handoff.judgment_uuid.clone();
            let queued = judgment.as_deref().and_then(|uuid| guard.queued_prompt(uuid).cloned());
            if let Some(uuid) = judgment.as_deref() {
                guard.drop_queued_prompt(uuid);
            }
            // The window this handoff opened, read before the reset: only it
            // is this abort's to close.
            let swap_token = guard.handoff.swap_token;
            guard.handoff = crate::domain_session::HandoffState::default();
            // **The marker is cleared only after the window closes.** A
            // ConnectionFailed or Drop in the gap between a clear here and
            // the close would find no marker and settle nothing, while the
            // abort went on to re-deliver into a dying seat (#3225, W4).
            // **The judgment prompt's committed turn settles here** when this
            // abort owns it: the prompt was routed at `begin_handoff`, so its
            // commit is open, and these paths end the handoff without the
            // Result that would serve it; a seat left with an outstanding
            // turn bails out of every later trigger at the idle gate. The
            // cancelled-Result path already served its turn in the fold,
            // and serving again could take a newer prompt that committed in
            // the gap; only a turn this abort owns is settled.
            if owns_turn {
                guard.end_turn();
            }
            // **The settle the domain just did is the row's too, when this
            // domain still owns the slot.** The `Deadline` and `Unstarted`
            // abort paths produce no Result, so no turn end writes the row;
            // the cancelled-Result path runs inside the Result event and its
            // event-end sync also writes the row. The write happens under
            // the same guard, and only while the slot still maps to this
            // domain, so a concurrent route cannot slip between the
            // predicate read and the write and a successor's row is never
            // overwritten; it lands before the held prompts are re-delivered
            // (their `route` commits new turns and must have the last word).
            let working = guard.working();
            if owns {
                workspace.record_seat_working(key, working);
            }
            (queued, swap_token)
        };
        drop(handles_guard);
        // **The ownership re-check before any seat-level frame leaves.**
        // Releasing the handles guard lets a heal, an open-spawn or a close
        // change the slot before these sends; this abort's seat-level frames
        // name the handoff the old occupant owned. The map lock is taken
        // again and dropped at once - never held across `workspace.route`,
        // which would invert the spawn path's `pool -> domain_handles`
        // order. An absent or a different entry both mean the slot is no
        // longer this abort's: a released or replaced seat takes no
        // `PromptQueued`, `MachineTurn` or `Notice`, and no re-delivery;
        // only each held prompt's `NotSent` ending leaves on this slot; a
        // held peer prompt still gets its undelivered notice on the sender's
        // seat. The window close below is keyed on this handoff's own
        // attempt, so it still closes only that window, and each hold is
        // settled locally so no claim is left in flight.
        let (seat_moved, replaced) = {
            let handles = workspace.domain_handles.lock();
            match handles.get(key) {
                Some(held) if Arc::ptr_eq(held, domain) => (false, false),
                Some(_) => (true, true),
                None => (true, false),
            }
        };
        if !seat_moved {
            // The handoff's own prompt ends with it: its card settles here,
            // and the successor is never handed it as an ordinary turn.
            if let Some(prompt) = queued_judgment {
                let reason = "the handoff ended before its brief prompt ran";
                let (state, source) = forge_not_sent(reason, "the handoff's own prompt");
                domain.lock().record_queue_ending(
                    prompt.text.clone(),
                    reason.to_owned(),
                    prompt.source,
                );
                let _ = update_tx.send(SessionUpdate::PromptQueued {
                    key: key.clone(),
                    uuid: prompt.uuid.clone(),
                    source: prompt.source,
                    text: prompt.text,
                });
                let _ = update_tx.send(SessionUpdate::PromptLifecycle {
                    key: key.clone(),
                    uuid: prompt.uuid,
                    state,
                    source,
                });
            }
            // **The seat takes input again.** Every abort lands here - a
            // cancelled judgment prompt, one the CLI refused or discarded, and
            // the deadline - and a composer left standing down for a handoff
            // that ended is a seat nobody can type into.
            let _ = update_tx.send(SessionUpdate::MachineTurn { key: key.clone(), machine: None });
        }
        // **Only the window this handoff opened is closed here.** A later
        // spawn may own the seat's window by now, and its holds are not this
        // abort's to settle: the close names the attempt, so another window
        // is untouched. A handoff that opened none has nothing to close.
        let held = swap_token
            .and_then(|attempt| workspace.close_owned_window(key, attempt, "handoff_abort"))
            .map_or_else(Vec::new, |closed| closed.held);
        // **The marker clears after the close**, so the window is settled
        // exactly once: a failure landing after this point finds the close
        // already done (#3225, W4).
        {
            let mut guard = domain.lock();
            if guard.adopted_attempt == swap_token {
                guard.adopted_attempt = None;
            }
        }
        // Whether this seat still has an occupant to take the hand-back. A
        // dead seat takes nothing: its holds end with the abort instead of
        // being routed into a session that is already gone (#3225, W4).
        //
        // **The field is cleared when the occupant dies.** `session_id` is
        // set at `Connected`, cleared in the `ConnectionFailed` arm and when
        // a released seat's domain leaves the map, so `is_some()` is false
        // once the session is gone - the contract this branch relies on
        // (#3225, D).
        let seat_live = !seat_moved && domain.lock().session_id.is_some();
        if !seat_moved
            && !update_tx.send(SessionUpdate::Notice {
                key: key.clone(),
                id: crate::protocol::new_notice_id(),
                severity: NoticeSeverity::Info,
                text: why.to_owned(),
            })
        {
            tracing::warn!(
                target: "forge_workspace::session_task",
                slot = %key.display(),
                "no SessionUpdate subscriber took the handoff-abort notice"
            );
        }
        for prompt in held {
            let sender = prompt.sender.clone();
            // Kept for the ending a hand-back failure records: the dispatch
            // below takes the words.
            let prompt_text = prompt.text.clone();
            let prompt_source = prompt.source;
            let claim = prompt.slack_delivery.clone();
            // **The id the hold carried, not a fresh one.** The hand-back
            // records, routes and settles one prompt, so all three name the
            // same id; a minted one left the queue entry and the ending the
            // press sees keyed to different ids (#3225).
            let uuid = prompt.uuid.clone();
            if seat_moved {
                // **A moved seat takes no re-delivery.** Another domain owns
                // the slot now or the slot was released, so routing by slot
                // would hand these words to an occupant this handoff never
                // held them for; the hold still settles so no claim or clock
                // is left behind, and the press sees one NotSent for its own
                // id.
                let (reason, note) = if replaced {
                    (
                        "the handoff ended after its seat was replaced",
                        "another domain owns the slot",
                    )
                } else {
                    ("the handoff ended after its seat was released", "the slot has no occupant")
                };
                let (state, source) = forge_not_sent(reason, note);
                workspace.settle_held_prompt(key, &uuid, claim.as_ref());
                domain.lock().record_queue_ending(prompt_text, reason.to_owned(), prompt_source);
                let _ = update_tx.send(SessionUpdate::PromptLifecycle {
                    key: key.clone(),
                    uuid: uuid.clone(),
                    state,
                    source,
                });
                tracing::debug!(
                    target: "forge_workspace::handoff",
                    event_name = "handoff_abort_dropped_held_prompt",
                    slot = %key.display(),
                    uuid = %uuid,
                    source = ?prompt_source,
                    "a prompt held by an aborted handoff belonged to a seat that moved or was released; it is dropped",
                );
                if let Some(sender) = &sender {
                    workspace.notice_undelivered_message(
                        sender,
                        key,
                        crate::peers::PeerFailureReason::TargetConnectionFailed,
                    );
                }
                continue;
            }
            if !seat_live {
                // Nothing live can take the hand-back: settle the hold here
                // rather than routing it into a seat that is already dying
                // (#3225, W4).
                workspace.settle_held_prompt(key, &uuid, claim.as_ref());
                let reason = "the handoff ended with no live session to take this prompt";
                let (state, source) = forge_not_sent(reason, "no occupant took it");
                domain.lock().record_queue_ending(
                    prompt_text.clone(),
                    reason.to_owned(),
                    prompt_source,
                );
                let _ = update_tx.send(SessionUpdate::PromptLifecycle {
                    key: key.clone(),
                    uuid: uuid.clone(),
                    state,
                    source,
                });
                if let Some(sender) = &sender {
                    workspace.notice_undelivered_message(
                        sender,
                        key,
                        crate::peers::PeerFailureReason::TargetConnectionFailed,
                    );
                }
                continue;
            }
            // **Recorded before it is routed.** A task that exits before it
            // takes this hand-back would drop it with the channel; in the
            // queue, teardown settles it (#3190).
            record_queued_for_carry(
                domain,
                update_tx,
                key,
                &uuid,
                prompt_source,
                &prompt_text,
                &prompt.attachments,
            );
            // **The claim rides the queued prompt.** The live session's
            // lifecycle frames settle it; committing at route would count a
            // delivery done before it ran (#3225).
            if let Some(claim) = &claim {
                domain.lock().record_slack_claim(&uuid, claim.clone());
            }
            // `route`, not `dispatch`: this is a re-delivery of words already
            // recorded, not a new press, so it takes no dispatch entry's
            // command handling.
            if let Err(error) = workspace.route(Command::PromptUnder {
                key: key.clone(),
                text: prompt.text,
                attachments: prompt.attachments,
                uuid: uuid.clone(),
                source: prompt.source,
                dispatch_id: None,
            }) {
                // It will never run: take the queue copy the hand-back just
                // recorded out and give its claim back, wherever it is held;
                // the ending below is its only one (#3225, rule B's
                // settlement corollary, P2).
                workspace.settle_held_prompt(key, &uuid, claim.as_ref());
                tracing::warn!(
                    target: "forge_workspace::session_task",
                    event_name = "handoff_held_prompt_redelivery_failed",
                    slot = %key.display(),
                    %error,
                    "a prompt held during an aborted handoff could not be handed back",
                );
                // The hand-back failed, so the original press never runs and
                // its composer mark settles here. Its own refusal carries the
                // reason, so no notice is drawn beside it.
                let (state, source) = forge_not_sent(
                    "the aborted handoff could not hand this prompt back",
                    "no occupant took it",
                );
                domain.lock().record_queue_ending(
                    prompt_text.clone(),
                    "the aborted handoff could not hand this prompt back".to_owned(),
                    prompt_source,
                );
                let _ = update_tx.send(SessionUpdate::PromptLifecycle {
                    key: key.clone(),
                    uuid: prompt.uuid.clone(),
                    state,
                    source,
                });
                if let Some(sender) = sender {
                    workspace.notice_undelivered_message(
                        &sender,
                        key,
                        crate::peers::PeerFailureReason::TargetConnectionFailed,
                    );
                }
            }
        }
    }

    /// Count a prompt the CLI has started against the successor's ten, and mark
    /// the tenth for measurement.
    ///
    /// **Prompts, not dispatches.** A prompt queued into a running turn is
    /// accepted earlier and started later; the transcript row appears at the
    /// start, so the watch counts it there. `successor_counts` reads those
    /// rows, and the caller decides what is a turn with
    /// `counts_as_successor_turn`, the same predicate the fold uses: a
    /// person's send, a peer message, a cron fire and a board chase all
    /// count; the brief, the judgment prompt and the harness's notices do
    /// not.
    fn count_successor_prompt(&mut self) {
        let Some(watch) = self.successor.as_mut() else { return };
        watch.turns += 1;
        if watch.turns >= handoff::SUCCESSOR_TURNS {
            watch.measure_at_boundary = true;
        }
    }

    /// Measure the successor at the first turn end after its tenth prompt has
    /// started, when the transcript holds all ten rows.
    fn measure_successor_at_boundary(&mut self) {
        let due = self.successor.as_ref().is_some_and(|watch| watch.measure_at_boundary);
        if !due {
            return;
        }
        self.measure_successor_early();
    }

    /// Record the successor's measurement now: at its tenth turn, or when the
    /// seat is replaced before then. **The reading is the one that successor
    /// produced**, and dropping the watch at a swap threw it away; `turns` on
    /// the record says how far it got. A successor with no turn at all writes
    /// nothing, because zeros would read as the best possible brief.
    fn measure_successor_early(&mut self) {
        let Some(watch) = self.successor.take() else { return };
        let Some(workspace) = self.workspace.upgrade() else { return };
        let cwd = workspace.cwd_for_session(&self.key).unwrap_or_default();
        workspace.measure_successor(self.key.clone(), watch.to, cwd, watch.predecessor_reads);
    }

    /// The automatic trigger: at a turn boundary with no handoff running,
    /// ask the CLI for this seat's own fill reading.
    ///
    /// **Asked at every boundary, page or no page.** A view refreshes the
    /// reading, but an unattended thread has no view, so a trigger that read
    /// only what a page had asked for would never fire on exactly the
    /// sessions that run longest. A failed ask skips this boundary and says
    /// so at debug; the denominator is never guessed.
    fn maybe_trigger_handoff(&mut self) {
        let Some(workspace) = self.workspace.upgrade() else { return };
        if !workspace.handoff_policy_for(&self.key).enabled {
            return;
        }
        // A window already open on this seat - a handoff's swap or a plain
        // `/new`/`/resume` respawn - is the one this boundary must not race:
        // `swap` clears the request state, so an in-flight build reads as
        // idle here and would fire a second handoff.
        if workspace.window_in_progress(&self.key) {
            return;
        }
        {
            let mut domain = self.domain.lock();
            if domain.handoff.in_progress() || !domain.is_idle_for_handoff() {
                return;
            }
            // Re-armed rather than skipped when a probe is already out: a
            // reading that never came (the bridge's own timeout swallows it)
            // would otherwise leave the trigger stuck off for the life of
            // the session.
            domain.handoff.probing = true;
        }
        let Some(session_id) = self.session_id_string() else {
            self.domain.lock().handoff.probing = false;
            return;
        };
        if let Err(error) = self.handle.get_context_usage(session_id) {
            self.domain.lock().handoff.probing = false;
            tracing::debug!(
                target: "forge_workspace::session_task",
                event_name = "handoff_reading_ask_failed",
                slot = %self.key.display(),
                %error,
                "the fill reading could not be asked for; no handoff trigger this turn",
            );
        }
    }

    /// Judge a reading the trigger asked for: a fill at or over the
    /// configured share, or a compaction the fill trigger did not stop.
    fn evaluate_handoff_trigger(
        &mut self,
        reading_for: &str,
        reported: Option<u8>,
        total_tokens: Option<u64>,
        effective_max_tokens: Option<u64>,
    ) {
        // **A reading for another occupant is the previous session's.** The
        // probe is asynchronous, so a swap can land while one is out; that
        // answer says nothing about the session here and must not judge it
        // (nor spend the boundary's probe).
        if self.session_id_string().as_deref() != Some(reading_for) {
            tracing::debug!(
                target: "forge_workspace::session_task",
                event_name = "handoff_reading_stale_occupant",
                slot = %self.key.display(),
                reading_for = %reading_for,
                "a fill reading arrived for a session this seat no longer runs; ignored",
            );
            return;
        }
        {
            let mut domain = self.domain.lock();
            if !std::mem::take(&mut domain.handoff.probing) {
                return;
            }
        }
        let Some(workspace) = self.workspace.upgrade() else { return };
        let policy = workspace.handoff_policy_for(&self.key);
        if !policy.enabled {
            return;
        }
        let fill = fill_of(reported, total_tokens, effective_max_tokens);
        let compaction_count = self.compaction_count;
        let reason = if compaction_count >= policy.after_compactions {
            // The backstop: a huge turn crossed the window and the CLI
            // compacted before a boundary could carry the handoff.
            Some(forge_primitives::HandoffReason::Compaction)
        } else if fill.is_some_and(|fill| fill.fires(policy.at_percent)) {
            Some(forge_primitives::HandoffReason::Fill)
        } else {
            None
        };
        let Some(reason) = reason else { return };
        // **Through the request, not straight into `begin_handoff`.** The
        // probe is asynchronous: a turn may have opened while it was out,
        // and this path is where that turn parks the handoff instead of
        // having the judgment prompt folded into it. The reading rides with
        // the request so a dropped one cannot overwrite a running handoff's.
        self.request_handoff(reason, fill);
    }

    /// Replace this seat's occupant with a new session that continues from
    /// the brief, on the same order `/new` uses.
    fn swap(
        &mut self,
        reason: forge_primitives::HandoffReason,
        judgment: Vec<forge_primitives::HandoffSection>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else { return };
        let (from, fill, token) = {
            let mut domain = self.domain.lock();
            let from = domain.session_id.as_ref().map(std::string::ToString::to_string);
            let fill = domain.handoff.fill;
            let token = domain.handoff.swap_token;
            domain.handoff = crate::domain_session::HandoffState::default();
            (from, fill, token)
        };
        let Some(from) = from else {
            // Nothing to hand over: close the gate this beginning opened and
            // answer what it was holding, or the seat holds prompts for a
            // successor nothing is bringing. **The seat keeps its session**, so
            // the machine turn ends here as well - no successor arrives whose
            // record would clear it.
            self.emit(SessionUpdate::MachineTurn { key: self.key.clone(), machine: None });
            let held = token
                .and_then(|attempt| {
                    workspace.close_owned_window(&self.key, attempt, "handoff_no_occupant")
                })
                .map_or_else(Vec::new, |closed| closed.held);
            if self.domain.lock().adopted_attempt == token {
                self.domain.lock().adopted_attempt = None;
            }
            for prompt in held {
                // Nothing held here will run: a Slack delivery it carried -
                // or one routed before the hold, whose record is the
                // domain's - goes back to its sweep.
                workspace.settle_held_prompt(
                    &self.key,
                    &prompt.uuid,
                    prompt.slack_delivery.as_ref(),
                );
                // The press never ran, so its composer mark settles here with
                // its reason on the item itself.
                let (state, source) = forge_not_sent(
                    "the handoff did not run, so this prompt waits no longer",
                    "the seat had no occupant to hand over",
                );
                self.record_queue_ending(
                    &prompt.text,
                    "the handoff did not run, so this prompt waits no longer",
                    prompt.source,
                );
                self.emit(SessionUpdate::PromptLifecycle {
                    key: self.key.clone(),
                    uuid: prompt.uuid.clone(),
                    state,
                    source,
                });
                if let Some(sender) = &prompt.sender {
                    workspace.notice_undelivered_message(
                        sender,
                        &self.key,
                        crate::peers::PeerFailureReason::TargetConnectionFailed,
                    );
                }
            }
            self.emit(SessionUpdate::Notice {
                key: self.key.clone(),
                id: crate::protocol::new_notice_id(),
                severity: NoticeSeverity::Error,
                text: "a handoff needs a connected session; this seat has none yet".to_owned(),
            });
            return;
        };
        // **A successor swapped out before its ten turns is still measured.**
        // The watch says whether its brief carried, and a seat that swaps
        // again is the case that used to throw the reading away.
        self.measure_successor_early();
        // **A successful swap emits no machine-turn frame on purpose.** The
        // successor's `SessionReplaced` makes every client re-read the record,
        // and the record answers `machine: null` because the handoff state was
        // cleared above - so the seat stays down until its new occupant's own
        // record lands, drawn under the spawn blocker rather than a stale line.
        let policy = workspace.handoff_policy_for(&self.key);
        let cwd = workspace.cwd_for_session(&self.key).unwrap_or_default();
        // Minted, not recorded: the id reaches the slot's row on Connected.
        // A recorded id whose spawn failed is one the next boot resumes into
        // an empty session, which a handoff record would then claim to have
        // joined.
        let to = handoff::mint_session_id();
        // **The window closes on this occupant alone.** A login or logout
        // can connect mid-swap, and its id must not take the brief or the
        // holds the build is about to start a successor for.
        if let Some(token) = token
            && !workspace.set_successor(&self.key, token, &to)
        {
            tracing::warn!(
                target: "forge_workspace::session_task",
                event_name = "handoff_successor_name_refused",
                slot = %self.key.display(),
                "the swap window refused its successor name; the successor watches for any connect",
            );
        }
        // The base settings alone: the NewSession arm re-delivers the
        // charter, rebuilds the orchestrator's blocks and stamps the new occupant's
        // gateway binding, exactly as it does for `/new`.
        let launch_settings = workspace.launch_settings_for(&self.key, &cwd);
        let charter = workspace.stored_charter_for(&self.key);
        let role = if self.key.is_orchestrator() {
            handoff::Role::Orchestrator
        } else {
            handoff::Role::Thread {
                charter_opening: charter
                    .as_deref()
                    .and_then(|charter| charter.lines().next())
                    .map(|line| line.chars().take(200).collect()),
            }
        };
        let request = handoff::SwapRequest {
            slot: self.key.clone(),
            from,
            to,
            token,
            reason,
            fill,
            at_percent: policy.at_percent,
            role,
            judgment,
            cwd,
            launch_settings,
        };
        workspace.start_handoff(request);
    }

    /// Drain everything parked for this session's slot on its first
    /// `Connected`, in arrival order. The take is the session's own
    /// `(org, project, label)` bucket, so a payload parked for a team
    /// thread never lands on the project's orchestrator.
    fn drain_parked(&self) {
        let Some(workspace) = self.workspace.upgrade() else { return };
        let parked = workspace.take_parked_for_slot(&self.key);
        self.deliver_parked_peers(&workspace, parked.peer);
        self.deliver_parked_crons(&workspace, parked.cron);
        self.deliver_parked_gotify(&workspace, parked.gotify);
        self.deliver_parked_slack(&workspace, parked.slack);
    }

    /// Deliver the peer prompts parked for this session's slot. Each is
    /// re-dispatched as a normal `Command::PromptUnder` against `self.key`.
    /// The existing prompt-delivery path handles it identically to a
    /// user-typed prompt - the only difference is the prose body
    /// carries the `[Message id=m-…]` wrapper
    /// that `crate::envelope::detect_inbound` matches, which
    /// the chat renders as a styled peer block at the CLI's `started`.
    fn deliver_parked_peers(
        &self,
        workspace: &Arc<crate::Workspace>,
        pending: Vec<crate::parked::ParkedPeer>,
    ) {
        if pending.is_empty() {
            return;
        }
        // Same typed peer-envelope echo the running-target dispatch path
        // does. Fire BEFORE the LLM-side dispatch so the user-turn
        // ordering is natural. The sender is not used here: it rides the
        // parked entry for the expiry path alone.
        for entry in pending {
            let crate::parked::ParkedPeer { wrapped, uuid, .. } = entry;
            crate::spawn::push_peer_user_turn_into_chat(workspace, &self.key, &wrapped, &uuid);
            let text = wrapped.to_prose();
            if let Err(err) = workspace.dispatch_workspace_prompt_under(
                &self.key,
                text,
                PromptSource::Peer,
                &uuid,
            ) {
                tracing::warn!(
                    target: "forge_workspace::session_task",
                    slot = %self.key.display(),
                    error = ?err,
                    "deliver_parked_peers: dispatch failed; prompt dropped"
                );
                crate::spawn::send_dispatch_turn_error(workspace, self.key.clone(), &err);
            }
        }
    }

    /// Deliver the cron prompts parked for this session's slot - the
    /// bucket a due cron filled while the slot was asleep. Each keeps its
    /// schedule pairing (missed-marked when overdue) and is re-dispatched
    /// as a plain `Command::PromptUnder`; its row draws at the CLI's `started`.
    fn deliver_parked_crons(
        &self,
        workspace: &Arc<crate::Workspace>,
        pending: Vec<crate::crons::PendingCron>,
    ) {
        if pending.is_empty() {
            return;
        }
        for cron in pending {
            let text = crate::spawn::missed_cron_text(&cron.text, cron.missed);
            let uuid = cron.uuid;
            workspace.remember_cron_name(
                &self.key,
                &uuid,
                &cron.cron_id,
                cron.description.as_deref(),
            );
            if let Err(err) = workspace.dispatch_workspace_prompt_under(
                &self.key,
                text,
                PromptSource::Cron,
                &uuid,
            ) {
                tracing::warn!(
                    target: "forge_workspace::session_task",
                    slot = %self.key.display(),
                    error = ?err,
                    "deliver_parked_crons: dispatch failed; prompt dropped",
                );
                crate::spawn::send_dispatch_turn_error(workspace, self.key.clone(), &err);
            }
        }
    }

    /// Deliver the Gotify notifications parked for this session's slot.
    /// Each keeps its typed update and is re-dispatched as a plain
    /// `Command::PromptUnder`, landing as an ordinary user turn whose row
    /// draws at the CLI's `started`. Mirrors [`Self::deliver_parked_crons`].
    fn deliver_parked_gotify(
        &self,
        workspace: &Arc<crate::Workspace>,
        pending: Vec<crate::gotify::GotifyNotification>,
    ) {
        if pending.is_empty() {
            return;
        }
        for notification in pending {
            // Push the typed update, then dispatch its prose as a plain user
            // turn (mirrors the running-target path in
            // spawn::deliver_gotify_message); the row draws at `started`.
            let uuid = forge_sdk::request_id::next_prompt_id();
            crate::spawn::push_gotify_notification_into_chat(
                workspace,
                &self.key,
                &notification,
                &uuid,
            );
            if let Err(err) = workspace.dispatch_workspace_prompt_under(
                &self.key,
                notification.to_prose(),
                PromptSource::Gotify,
                &uuid,
            ) {
                tracing::warn!(
                    target: "forge_workspace::session_task",
                    slot = %self.key.display(),
                    error = ?err,
                    "deliver_parked_gotify: dispatch failed; prompt dropped"
                );
                crate::spawn::send_dispatch_turn_error(workspace, self.key.clone(), &err);
            }
        }
    }

    /// Deliver the Slack batches parked for this session's slot. Each batch
    /// carries the identity its claim was taken under; each conversation's group keeps
    /// its typed update and is re-dispatched through the claiming door so the
    /// claim is recorded on the domain and every later ending settles it,
    /// landing as an ordinary user turn whose row draws at the CLI's
    /// `started`. Mirrors [`Self::deliver_parked_gotify`].
    fn deliver_parked_slack(
        &self,
        workspace: &Arc<crate::Workspace>,
        pending: Vec<crate::parked::ParkedSlack>,
    ) {
        if pending.is_empty() {
            return;
        }
        for batch in pending {
            // Regroup each batch into the per-conversation block it was read
            // as, keeping the stored identity on every dispatch.
            let mut by_conversation: std::collections::BTreeMap<String, Vec<_>> =
                std::collections::BTreeMap::new();
            for message in batch.messages {
                by_conversation.entry(message.conversation.clone()).or_default().push(message);
            }
            for messages in by_conversation.into_values() {
                let Some(first) = messages.first() else { continue };
                let prose = forge_tools::slack::bundle::to_prose(
                    &messages,
                    workspace.slack.slack_stale_after(&first.workspace),
                    std::time::SystemTime::now(),
                );
                let uuid = forge_sdk::request_id::next_prompt_id();
                crate::spawn::push_slack_message_into_chat(workspace, &self.key, &prose, &uuid);
                // **The drain records the park's claim on the domain.** The
                // park never committed its marks - it answered `Held` so the
                // pump's cursor waited below them (#3284) - and the
                // dispatcher records a claim built from the stored identity;
                // a refused or failed route releases it, and any in-task
                // ending (cancel, refused, discarded, ConnectionFailed,
                // teardown) settles it through `settle_slack_claim`. A local
                // release here would be a second one (#3225, B, M1). A
                // never-committed claim carries no identity beyond its
                // messages: `slack_delivery_release` gives back whatever
                // mark the message carries, which is what a re-asking sweep
                // needs to see it re-offered.
                let claim = crate::handoff::SlackHeldDelivery {
                    project: batch.project.clone(),
                    team_role: batch.team_role.clone(),
                    messages,
                    // **The park carried the pump's thread stamp.** The pump
                    // decided it from the class the pass matched, but could
                    // not write it for a delivery that may never run; the
                    // claim settles it when the parked prompt starts, and an
                    // expired park writes nothing at all. A mentions-only park
                    // carries `records: false`, so it still keeps its
                    // one-after-restart duplicate rather than hiding a reply.
                    thread_stamp: batch.thread_stamp.clone(),
                };
                if let Err(err) = workspace.dispatch_workspace_prompt_claiming(
                    &self.key,
                    prose,
                    PromptSource::Slack,
                    &uuid,
                    Some(claim),
                ) {
                    tracing::warn!(
                        target: "forge_workspace::session_task",
                        slot = %self.key.display(),
                        error = ?err,
                        "deliver_parked_slack: dispatch failed; prompt dropped"
                    );
                    crate::spawn::send_dispatch_turn_error(workspace, self.key.clone(), &err);
                }
            }
        }
    }
}

/// Whether a frame already names the card it belongs under. A task-lifecycle
/// frame the CLI or a later wire starts stamping keeps that statement rather
/// than being re-resolved here.
fn already_attributed(extras: &forge_primitives::messages::Extras) -> bool {
    crate::conversation_turns::stamped_parent(extras).is_some_and(|id| !id.trim().is_empty())
}

/// Drop hook: on SessionTask exit (any reason - graceful close,
/// crash, panic), drop whatever is parked for this session's slot - a
/// message waiting on a session that no longer exists is acknowledged
/// back to its sender rather than delivered to nobody.
///
/// Uses the stored `Weak<Workspace>` reference so a Workspace drop
/// before the task drops doesn't double-fire or panic.
impl Drop for SessionTask {
    fn drop(&mut self) {
        // Teardown backstop for the routes out of `run` that produce no
        // terminal envelope: the command channel closing on a release or
        // despawn, and the runtime dropping the task. Child death needs
        // no backstop - `reader_loop` emits ConnectionFailed on both of
        // its exit arms (stream error and stream close), and that arm
        // drains review activity before terminating the task.
        //
        // **Whether the seat is behind this task.** Captured before the
        // signal is answered, so it can be compared with the slot's current
        // one: a superseded task must not expire the bucket a live successor
        // is about to drain, and the window is no guard for that once a first
        // connect has closed it.
        let workspace = self.workspace.upgrade();
        let seat_is_current = workspace.as_ref().is_some_and(|workspace| {
            workspace.is_current_task(&self.key, self.teardown_done.as_ref())
        });
        // **A pre-connect failure travels with the seat.** The exit arms
        // record it before releasing the slot; Drop records the same
        // idempotent entry before answering the teardown, covering an exit
        // that bypassed them (a panic, a dropped runtime), so a spawn that
        // reaps this pooled entry and registers a successor cannot miss it:
        // registration consumes the record and clears the seat's cached
        // approvals under the pool lock, whatever order the two tasks run.
        // The ownership re-check and the insert are atomic under that same
        // pool lock, so a successor that registered first makes this a
        // no-op rather than leaving a stale record behind for a later heal
        // resume to clear the occupant's kept approvals. A connected
        // occupant's crash keeps its approvals.
        if !self.connected_once
            && let Some(workspace) = workspace.as_ref()
        {
            workspace.record_failed_pre_connect_attempt_if_current(
                &self.key,
                self.teardown_done.as_ref(),
                &self.handle,
            );
        }
        // The teardown signal fires here rather than at `run`'s tail so
        // every exit resolves it - a waiter (the despawn's worktree
        // removal) must not hang on a task that ended some other way.
        if let Some(done) = self.teardown_done.take() {
            let _ = done.send_replace(true);
        }
        let caller = self.domain.lock().key.clone();
        self.drain_review_activity_for(&caller);
        if let Some(workspace) = self.workspace.upgrade() {
            // A task that ends mid-swap closes the window it adopted; a
            // superseded task closing by seat alone would take the window a
            // later spawn opened in the gap between its release and this
            // drop.
            let (window, held) = match self.close_adopted_window(&self.key, None, "teardown") {
                Some(closed) => (Some(closed.kind), closed.held),
                None => (None, Vec::new()),
            };
            // **The parked bucket is the seat's, not this task's.** Only the
            // task the seat currently runs behind may expire it: a
            // predecessor dropping late would acknowledge peers and drop
            // Slack/Gotify a live successor is about to drain.
            if seat_is_current && !workspace.window_in_progress(&self.key) {
                workspace.expire_parked_for_slot(
                    &self.key,
                    crate::peers::PeerFailureReason::TargetConnectionFailed,
                );
            }
            if !held.is_empty() {
                tracing::warn!(
                    target: "forge_workspace::session_task",
                    event_name = "handoff_prompts_dropped_on_teardown",
                    slot = %self.key.display(),
                    held = held.len(),
                    "the session task ended during a swap; prompts held for its successor were dropped",
                );
            }
            // The window that was open names where the task's own ending
            // caught it; a respawn is no handoff.
            let note = match window {
                Some(crate::handoff::WindowKind::Respawn) => "the task ended during a replacement",
                _ => "the task ended during a handoff",
            };
            for prompt in &held {
                // Nothing held here will run: a Slack delivery it carried -
                // or one routed before the hold, whose record is the
                // domain's - goes back to its sweep.
                workspace.settle_held_prompt(
                    &self.key,
                    &prompt.uuid,
                    prompt.slack_delivery.as_ref(),
                );
                // The press never ran, so its composer mark settles here with
                // its reason on the item itself.
                let (state, source) =
                    forge_not_sent("the session ended before this prompt ran", note);
                self.record_queue_ending(
                    &prompt.text,
                    "the session ended before this prompt ran",
                    prompt.source,
                );
                let _ = self.update_tx.send(SessionUpdate::PromptLifecycle {
                    key: self.key.clone(),
                    uuid: prompt.uuid.clone(),
                    state,
                    source,
                });
                if let Some(sender) = &prompt.sender {
                    workspace.notice_undelivered_message(
                        sender,
                        &self.key,
                        crate::peers::PeerFailureReason::TargetConnectionFailed,
                    );
                }
            }
            // **A prompt recorded for the carry but never taken** dies with
            // the command channel; the queue is what still holds it, so the
            // teardown settles those too - its press gets an ending rather
            // than vanishing with the task (#3190). The window's held ids
            // are already out of the queue: their ending above took them,
            // so nothing below can end the same prompt twice (#3225, P2).
            let (queued, claims) = { self.domain.lock().drop_background_tasks() };
            // **A dying task's unsettled claims go back now.** Nothing will
            // settle them after this drop; each prompt's ending rides the
            // queue settle below (#3225, M2).
            for (_, claim) in claims {
                claim.release(&workspace);
            }
            self.settle_lost_queued(queued);
            #[cfg(any(test, feature = "testing"))]
            if let Some(probe) = workspace.session_drop_probe.lock().clone() {
                probe();
            }
            // **Every exit releases the pool, not only `run`'s tail.** A
            // task that ends by panic, a dropped runtime or an early return
            // never reaches that tail, and its pooled handle outlived it:
            // every later spawn fast-pathed a seat with nothing behind it
            // (#2683). The identity check keeps a superseded task from
            // taking its successor's entry.
            let released = workspace.release_session_if_current(&self.key, &self.handle);
            // **An attempt that never connected ends with its cached
            // approvals here too.** A panic or dropped runtime never runs
            // the tail exit that clears them, and the seat's failed attempt
            // must not leave a cache a later spawn under the same label
            // inherits. A connected occupant's drop keeps them for heal; a
            // superseded task's release returned false above.
            //
            // **A racing spawn's fast-path rebuild can reap this task's
            // pooled entry first.** It sees the teardown already answered
            // and removes the stale entry, so this task's own release
            // returns false; the seat was still this task's when Drop began
            // (`seat_is_current`, captured before the teardown answer), so
            // the failed attempt still clears. The fenced helper re-checks
            // under the pool lock that no live successor owns the slot.
            if !self.connected_once && (released || seat_is_current) {
                workspace.clear_vault_seat_approvals_after_failed_attempt(&self.key);
            }
        }
    }
}

/// Shared thread Connected hook: when the session that connected is a
/// project's orchestrator and no live threads exist for the project yet,
/// (re-)spawn its threads - one `SpawnThread` per persisted thread row.
/// Called from `SessionTask::translate_event` (production) and
/// `on_connected_for_test` (tests). Idempotent; safe to call multiple
/// times for the same session - the `live_threads.is_empty()` gate
/// guards against double-spawn on `/new` reconnects or transient
/// retries, and `respawn_threads_for_orchestrator` no-ops when the project has
/// no thread rows.
///
/// The slot's label carries the role: only an orchestrator (`None`) owns a team.
/// One CLI `command_lifecycle` word as the one vocabulary a view draws.
///
/// `None` for a word this build does not know. The caller draws that as
/// still waiting, with the raw word in the source note: a state the CLI adds
/// later must leave the row visible where it was, never settle it on a
/// parse miss.
fn cli_lifecycle(
    state: &str,
) -> Option<(crate::protocol::PromptState, crate::protocol::LifecycleSource)> {
    use crate::protocol::{LifecycleSource, PromptState};
    let said: &str = match state {
        "queued" => return Some((PromptState::Queued, LifecycleSource::Cli)),
        // A prompt the CLI reports as completed was taken by it; its turn
        // outcome is turn-level and unchanged.
        "started" | "completed" => return Some((PromptState::Sent, LifecycleSource::Cli)),
        "cancelled" => "the CLI cancelled it before it ran",
        "discarded" => "the CLI discarded it before it ran",
        "refused" => "the CLI refused it before it ran",
        _ => return None,
    };
    Some((PromptState::NotSent { reason: said.to_owned() }, LifecycleSource::Cli))
}

/// The state the core draws when no CLI frame is coming, with the note that
/// keeps a fallback from reading as a fact.
fn forge_sent(note: &str) -> (crate::protocol::PromptState, crate::protocol::LifecycleSource) {
    (
        crate::protocol::PromptState::Sent,
        crate::protocol::LifecycleSource::Forge { note: note.to_owned() },
    )
}

/// Record a carried prompt in the queue before it is routed, whatever the CLI
/// advertises: see [`SessionTask::record_queued_for_carry`]. A free function
/// because the abort's hand-back runs from the state it is given, not from a
/// task.
fn record_queued_for_carry(
    domain: &Arc<parking_lot::Mutex<DomainSession>>,
    update_tx: &crate::update_fanout::UpdateFanout,
    key: &SessionSlot,
    uuid: &str,
    source: PromptSource,
    text: &str,
    attachments: &[forge_primitives::ImageAttachment],
) {
    {
        let mut guard = domain.lock();
        if guard.queued_prompt(uuid).is_some() {
            return;
        }
        guard.record_queued_prompt(uuid, source, text, attachments.to_vec());
        // **Recorded before its own send.** The init drain must leave this
        // entry to the dispatch that settles it once the send returns
        // (#3225, R6).
        guard.mark_queued_prompt_pending_send(uuid);
    }
    let _ = update_tx.send(SessionUpdate::PromptQueued {
        key: key.clone(),
        uuid: uuid.to_owned(),
        source,
        text: text.to_owned(),
    });
}

/// The ids a replayed transcript already carries, for the carry's duplicate
/// check.
///
/// **Ids only, and that is the whole rule.** A replayed user row carries its
/// id in one of two places: the row's own `uuid`, or the id the CLI keeps
/// inside a queued prompt's `source_uuid`. Every prompt forge dispatches
/// carries a forge-minted id (the `forge_prompt_` / `forge_nudge_` prefixes),
/// so an id match is the only match that names a prompt: a words space is
/// never reached by a production prompt, and the read's text pairing is not
/// mirrored here.
#[derive(Debug, Default)]
struct ReplayedPrompts {
    /// A forge id on the row, or the id the CLI keeps inside a queued
    /// prompt's `source_uuid`.
    uuids: std::collections::HashSet<String>,
}

impl ReplayedPrompts {
    fn of(history: &[forge_primitives::Message]) -> Self {
        let mut replayed = Self::default();
        for message in history {
            let forge_primitives::Message::User { message: envelope, uuid, .. } = message else {
                continue;
            };
            if let Some(id) = uuid.as_deref() {
                replayed.uuids.insert(id.to_owned());
            }
            for block in &envelope.content {
                if let forge_primitives::ContentBlock::QueuedCommand {
                    source_uuid: Some(id), ..
                } = block
                    && !id.is_empty()
                {
                    replayed.uuids.insert(id.clone());
                }
            }
        }
        replayed
    }

    /// Whether a replayed row already carries `prompt`'s id.
    fn contains(&self, prompt: &crate::protocol::QueuedPrompt) -> bool {
        self.uuids.contains(&prompt.uuid)
    }
}

/// A prompt that never ran, with its reason and the core's note.
pub(crate) fn forge_not_sent(
    reason: &str,
    note: &str,
) -> (crate::protocol::PromptState, crate::protocol::LifecycleSource) {
    (
        crate::protocol::PromptState::NotSent { reason: reason.to_owned() },
        crate::protocol::LifecycleSource::Forge { note: note.to_owned() },
    )
}

fn maybe_respawn_threads_on_connected(
    workspace: &Arc<crate::Workspace>,
    slot: &crate::SessionSlot,
    force_new: bool,
) {
    if !slot.is_orchestrator() {
        return;
    }
    // **A closed orchestrator does not bring its threads back.** The boot wave
    // never spawns a closed orchestrator, so this hook should not fire for one;
    // the check keeps the guarantee local rather than resting on that.
    if matches!(workspace.stored_seat_state(slot), Some(crate::store::sessions::SeatState::Closed))
    {
        return;
    }
    if workspace.find_project_view_by_name(slot.project()).is_none() {
        return;
    }
    let Some(project_key) = workspace.project_key_for_name(slot.project()) else {
        return;
    };
    if !workspace.list_live_threads(&project_key).is_empty() {
        return;
    }
    // Re-spawn the project's persisted threads on an orchestrator reconnect, so
    // each resumes the id the store holds for its label instead of
    // starting fresh. Workspace claims a per-project in-flight guard
    // synchronously so a fast double-Connected can't slip a second
    // thread-spawn through; the guard is released after the SpawnThread
    // commands are dispatched.
    workspace.respawn_threads_for_orchestrator(slot, project_key, force_new);
}

/// Shared thread-kick hook: when the session that connected is a thread,
/// dispatch a `Command::Prompt` carrying the live thread's stored kick
/// to it. Claude sessions don't act until a
/// user-turn arrives, so without this kick a thread would sit idle
/// indefinitely after spawn (its charter would shape behaviour IF
/// prompted, but nothing prompts it).
///
/// A thread spawned without a kick gets none - it stays caller-driven
/// until its orchestrator sends it something. The re-spawn path decides what a
/// resuming thread is kicked with, so there is nothing to decide here.
///
/// Called from `SessionTask::translate_event` (production) and
/// `on_connected_for_test` (tests). The dispatch goes through the
/// Workspace command bus to the thread's own SessionTask queue,
/// which processes the prompt on its next loop iteration once
/// translate_event returns.
fn maybe_kick_thread_on_connected(workspace: &Arc<crate::Workspace>, slot: &crate::SessionSlot) {
    // The label is the thread's; an orchestrator has none and gets no kick.
    if slot.is_orchestrator() {
        return;
    }
    let label = slot.label();
    let Some(project_key) = workspace.project_key_for_name(slot.project()) else {
        return;
    };
    // `handle_spawn_thread` inserts the entry as Spawning before the agent
    // spawn so this hook always finds it, which makes a miss an invariant
    // violation rather than a kick-less thread. Kept apart from `None`
    // kick, which is the ordinary silent case.
    let Some(entry) =
        workspace.list_live_threads(&project_key).into_iter().rev().find(|w| w.label == label)
    else {
        tracing::warn!(
            target: "forge_workspace::threads",
            label = %label,
            slot = %slot.display(),
            "no live thread entry for this label; the thread connects unkicked and idles",
        );
        return;
    };
    let Some(kick) = entry.kick else {
        return;
    };
    // #259: kicks route through the workspace-level dispatcher so
    // multi-thread boots don't fire N simultaneous Prompts at
    // Anthropic's per-IP burst limit. The drainer fires one per
    // `KICK_DISPATCH_INTERVAL`; the first kick of an empty queue
    // has zero added latency.
    workspace.enqueue_kick(crate::workspace::KickRequest { slot: slot.clone(), prompt_body: kick });
}

/// An orchestrator's first turn after a boot spawn handed it a stored session id
/// to resume: the restart note the spawn stamped on the domain when the
/// boot read the seat as working. The hook takes the note, so a reconnect
/// repeats nothing, and a parked seat, a first boot or `--new` never
/// stamped one.
fn maybe_kick_orchestrator_on_connected(
    workspace: &Arc<crate::Workspace>,
    slot: &crate::SessionSlot,
    domain: &Mutex<DomainSession>,
) {
    if !slot.is_orchestrator() {
        return;
    }
    let Some(note) = domain.lock().pending_orchestrator_resume_note.take() else { return };
    workspace.enqueue_kick(crate::workspace::KickRequest { slot: slot.clone(), prompt_body: note });
}

/// Test-only entry point for the Connected hooks.
/// Drives `maybe_respawn_threads_on_connected` (orchestrator path) and
/// `maybe_kick_thread_on_connected` (thread path) directly without
/// constructing a `SessionTask` or pumping through the actor - the
/// `connected_hook_tests` module uses this to assert the trigger logic.
/// The slot's label selects: an orchestrator drives the respawn, a thread its
/// kick. The orchestrator restart-note hook is exercised by its own test, which
/// needs the session's domain.
#[cfg(test)]
fn on_connected_for_test(
    workspace: &Arc<crate::Workspace>,
    slot: &crate::SessionSlot,
    _real_session_id: &str,
) {
    // Normal (non-`--new`) Connected simulation; the force-new cascade
    // is exercised directly against respawn_threads_for_orchestrator.
    maybe_respawn_threads_on_connected(workspace, slot, false);
    maybe_kick_thread_on_connected(workspace, slot);
}

/// Forward a `Command` straight to `handle`. Pure transport - no
/// pending-interaction bookkeeping; the only commands that consult
/// `PendingInteractionSlot` (RespondPermission / RespondQuestion)
/// must be handled by the caller before delegation here.
///
/// Used by both `SessionTask::execute_command` (production: actor
/// path) and `Workspace::dispatch`'s synchronous test fallback when
/// no `SessionTask` is running for `key`.
///
/// Returns `Ok(())` on successful enqueue; `Err(...)` on AgentHandle
/// send failure (dispatcher channel closed) or on a command dropped
/// for having no `session_id` yet (pre-Connect).
pub(crate) fn execute_command_via_handle(
    handle: &Arc<AgentHandle>,
    key: &SessionSlot,
    session_id: Option<&str>,
    new_session_id: Option<String>,
    cmd: Command,
) -> Result<(), forge_agent::AgentError> {
    match cmd {
        // A handoff runs the task's own state machine, before it reaches here;
        // a vault answer is workspace state, handled before the agent path.
        Command::Handoff { .. }
        | Command::RespondVaultAsk { .. }
        | Command::TaskAck { .. }
        | Command::TaskSnooze { .. }
        | Command::BoardSeen { .. } => Ok(()),
        Command::Prompt { key: _, text, attachments } => {
            let Some(sid) = session_id else {
                return Err(warn_no_session(key, "Prompt"));
            };
            // The live path rewrites `Prompt` into `PromptUnder` before it gets
            // here, so this arm is the test fallback's alone: it mints without
            // recording, because the fallback holds no session state to record
            // into.
            let uuid = forge_sdk::request_id::next_prompt_id();
            handle.prompt_with_images(sid.to_owned(), text, attachments, uuid)
        }
        Command::PromptUnder { key: _, text, attachments, uuid, source: _, dispatch_id: _ } => {
            let Some(sid) = session_id else {
                return Err(warn_no_session(key, "PromptUnder"));
            };
            handle.prompt_with_images(sid.to_owned(), text, attachments, uuid)
        }
        Command::Cancel { key: _ } => {
            let Some(sid) = session_id else {
                return Err(warn_no_session(key, "Cancel"));
            };
            handle.cancel(sid.to_owned())
        }
        Command::CancelQueuedPrompt { key: _, uuid } => {
            let Some(sid) = session_id else {
                return Err(warn_no_session(key, "CancelQueuedPrompt"));
            };
            handle.cancel_queued(sid.to_owned(), uuid)
        }
        Command::SetMode { key: _, mode } => {
            let Some(sid) = session_id else {
                return Err(warn_no_session(key, "SetMode"));
            };
            handle.set_mode(sid.to_owned(), mode)
        }
        Command::SetModel { key: _, model } => {
            let Some(sid) = session_id else {
                return Err(warn_no_session(key, "SetModel"));
            };
            handle.set_model(sid.to_owned(), model)
        }
        Command::NewSession { key: _, cwd, launch_settings, .. } => {
            handle.new_session(new_session_id, cwd, launch_settings)
        }
        Command::ResumeSession { key: _, session_id, cwd, launch_settings } => {
            handle.resume_session(session_id, cwd, launch_settings)
        }
        Command::RespondPermission { .. } | Command::RespondQuestion { .. } => {
            tracing::error!(
                target: "forge_workspace::session_task",
                slot = %key.display(),
                command = ?cmd,
                "Respond* commands must be handled by SessionTask::execute_command before delegation"
            );
            Ok(())
        }
        // No per-session route: app-level commands are caught in
        // `Workspace::dispatch`'s own branches, and `ReadCallOutput` is
        // answered by the transport from its held conversation before any
        // dispatch. A command of either kind arriving here is a wiring bug.
        misrouted @ (Command::ReadCallOutput { .. }
        | Command::SetDictateOverride { .. }
        | Command::ResetDictateOverrides { .. }
        | Command::DictateStream { .. }
        | Command::DictateStop { .. }
        | Command::SpawnProject { .. }
        | Command::DeliverPeerPrompt { .. }
        | Command::SpawnThread { .. }
        | Command::CloseThread { .. }
        | Command::DespawnThread { .. }
        | Command::DeliverThreadPrompt { .. }
        | Command::DeliverThreadPromptToOrchestrator { .. }
        | Command::DeliverGotifyMessage { .. }
        | Command::RespondSlackPost { .. }
        | Command::RespondBrowserHandOff { .. }
        | Command::RespondTerminalHandOff { .. }
        | Command::AnswerDocumentHandOff { .. }
        | Command::SetReviewThreadStatus { .. }
        | Command::CloseSession { .. }
        | Command::FileUploadBegin { .. }
        | Command::FileUploadResume { .. }
        | Command::FileUploadEnd { .. }
        | Command::UpsertReviewThread { .. }
        | Command::DeleteReviewThread { .. }
        | Command::SubmitReview { .. }
        | Command::TaskVerdict { .. }
        | Command::TaskAnswer { .. }
        | Command::TaskRank { .. }
        | Command::TaskAssign { .. }
        | Command::TaskCreate { .. }
        | Command::TaskMove { .. }
        | Command::TaskReopen { .. }
        | Command::TaskReserve { .. }
        | Command::TaskRestore { .. }
        | Command::TaskDetail { .. }
        | Command::RespondSettingsWrite { .. }
        | Command::VoiceMode { .. }
        | Command::BiometricEnrol { .. }
        | Command::BiometricRewrite { .. }
        | Command::BiometricRelease { .. }
        | Command::BiometricRevoke { .. }
        | Command::VaultLock
        | Command::VaultEnrolmentMaterial { .. }
        | Command::VaultUnlock { .. }) => {
            tracing::warn!(
                target: "forge_workspace::session_task",
                slot = %key.display(),
                command = ?misrouted,
                "command has no per-session route"
            );
            Ok(())
        }
    }
}

/// The words a permission answer carried, where it carried any: the box's own
/// notes, the one field a dictation into the ask lands in (#1360).
/// Hold a prompt aimed at a seat that is swapping its occupant, answering
/// whether it went into the hold.
///
/// The machinery's own deliveries are gated in
/// `Workspace::dispatch_workspace_prompt_under`; a person's prompt reaches
/// the task directly, so this is the door it comes through.
fn held_while_swapping(
    cmd: &Command,
    key: &SessionSlot,
    workspace: &std::sync::Weak<crate::Workspace>,
) -> bool {
    let prompt = match cmd {
        Command::Prompt { key: _, text, attachments } => crate::handoff::HeldPrompt {
            text: text.clone(),
            attachments: attachments.clone(),
            source: PromptSource::You,
            // A plain prompt carries no id yet; this is the one it keeps
            // through the hold and the drain, so the transcript row the
            // successor writes carries it.
            uuid: forge_sdk::request_id::next_prompt_id(),
            sender: None,
            // A person's prompt carries no delivery claim.
            slack_delivery: None,
        },
        Command::PromptUnder { key: _, text, attachments, source, uuid, .. } => {
            crate::handoff::HeldPrompt {
                text: text.clone(),
                attachments: attachments.clone(),
                source: *source,
                uuid: uuid.clone(),
                sender: None,
                // **The claim is the domain's, and the re-hold carries
                // none.** The dispatcher records a routed delivery's claim
                // on the domain before the route, and every ending path
                // releases it there by uuid, so a prompt re-held here has
                // its claim settled where the routed command left it
                // (#3225, R1, R5).
                slack_delivery: None,
            }
        }
        _ => return false,
    };
    let Some(workspace) = workspace.upgrade() else { return false };
    workspace.hold_prompt(key, prompt)
}

/// The fill a reading states, against the CLI's own effective window.
///
/// **Counted from the two numbers rather than taken from the reported
/// share** when both are there: the denominator has to be the effective
/// window after any lowered auto-compact window, so a reading that names
/// only its share is the fallback rather than the truth. `None` when
/// neither says anything, so nothing fires on a guess.
fn fill_of(
    reported: Option<u8>,
    total_tokens: Option<u64>,
    effective_max_tokens: Option<u64>,
) -> Option<crate::handoff::FillReading> {
    if let (Some(total), Some(max)) = (total_tokens, effective_max_tokens)
        && max > 0
    {
        let percent = total.saturating_mul(100).saturating_add(max / 2) / max;
        return Some(crate::handoff::FillReading {
            percent: u8::try_from(percent).unwrap_or(u8::MAX),
            total_tokens: total,
            max_tokens: max,
        });
    }
    reported.map(|percent| crate::handoff::FillReading { percent, total_tokens: 0, max_tokens: 0 })
}

fn permission_words(outcome: &forge_primitives::PermissionOutcome) -> Option<String> {
    match outcome {
        forge_primitives::PermissionOutcome::Selected { notes_text, .. } => notes_text.clone(),
        forge_primitives::PermissionOutcome::Cancelled => None,
    }
}

/// The words a question answer carried, where it carried any: its own note,
/// for the same reason as [`permission_words`].
fn question_words(outcome: &forge_primitives::QuestionOutcome) -> Option<String> {
    match outcome {
        forge_primitives::QuestionOutcome::Answered { annotation, .. } => {
            annotation.as_ref().and_then(|held| held.notes.clone())
        }
        forge_primitives::QuestionOutcome::Cancelled => None,
    }
}

fn warn_no_session(key: &SessionSlot, command: &'static str) -> forge_agent::AgentError {
    tracing::warn!(
        target: "forge_workspace::session_task",
        slot = %key.display(),
        command,
        "command dropped: no session_id stamped on DomainSession yet",
    );
    forge_agent::AgentError::NoSession { command }
}

/// The wire subtype of the retry frame, where the CLI names an
/// authentication failure on the retry path. A view matches the same
/// literal.
const API_RETRY_SUBTYPE: &str = "api_retry";

/// What the failure is called in the nudge: the CLI's own errors when the
/// result frame reported any, else its subtype, else a plain fallback.
pub(crate) fn failure_reason(errors: Option<&[String]>, subtype: &str) -> String {
    if let Some(errors) = errors.filter(|errors| !errors.is_empty()) {
        return errors.join("; ");
    }
    if !subtype.is_empty() && subtype != "success" {
        return subtype.to_owned();
    }
    "an error".to_owned()
}

/// What one event MOVED in the domain's whole sets.
///
/// **A set that did not change is not news.** Each moves whole and on discrete
/// frames, and every frame of a busy seat reaches this fold - so a viewer
/// redrawing on each one would pay for nothing, and the answer is taken by
/// comparing the sets the fold was handed with the ones it left.
///
/// The walk joins them on the death only: nothing else in this fold writes it
/// (the seat's own loop does), so the flag is the one
/// transition this fold makes - a snapshot that was held and is now gone.
pub(crate) struct Moved {
    pub monitors: bool,
    pub background_tasks: bool,
    pub processes: bool,
    pub commands: bool,
    pub agents: bool,
    pub cards: bool,
    /// The prompts still queued when the occupant went. Their process died
    /// with them, so the caller hands them to a successor's connect or draws
    /// the row each one will never get.
    pub lost_prompts: Vec<crate::protocol::QueuedPrompt>,
    /// The delivery claims the occupant still held, keyed by prompt id: the
    /// caller carries a carried prompt's claim onto the successor and
    /// releases one whose prompt ends.
    pub lost_claims: Vec<(String, crate::handoff::SlackHeldDelivery)>,
    /// The handoff's own brief prompt, queued when its connect landed: the
    /// connect ends the handoff, and the caller settles this with it rather
    /// than carrying it as an ordinary prompt.
    pub judgment_prompt: Option<crate::protocol::QueuedPrompt>,
    /// A failed turn armed the continuation, which the caller fires the
    /// moment this fold returns.
    pub nudge: bool,
    /// The CLI reported a repository mutation. `Some(false)` re-reads the
    /// tree, `Some(true)` also re-runs the PR lookup because the held block
    /// was looked up before the change existed.
    pub repo_nudge: Option<bool>,
    /// The seat's turn ended in this event, as the caller announces it.
    /// `None` while no turn ended here.
    pub turn_ended: Option<MovedTurnEnd>,
}

/// What a turn's end was, for the caller to announce.
pub(crate) enum MovedTurnEnd {
    /// The turn finished (or failed) on its own; the CLI's terminal reason
    /// rides where it gave one.
    Complete { terminal_reason: Option<forge_primitives::runtime::TerminalReason> },
    /// The reader's own interrupt: the CLI reports it as a failed `Result`
    /// too, so the cancel flag is what tells the two apart.
    Cancelled,
}

/// Apply an [`AgentEvent`] to a [`DomainSession`]. Pure mutation; no
/// I/O, no async, no sends. Called from inside
/// [`SessionTask::translate_event`] under the domain's lock.
///
/// Workspace owns the routing metadata every dispatch needs
/// (`session_id`) plus the facts a view reads through the view
/// surface. Operational state a view renders from the update stream
/// itself (lifecycle, cwd, account info) stays on the view.
///
/// The answer is what the caller announces, so it is the sets as they stand
/// AFTER the fold rather than an opinion about the event.
pub(crate) fn apply_event_to_domain(domain: &mut DomainSession, event: &AgentEvent) -> Moved {
    let held_monitors = domain.monitors.clone();
    let held_tasks = domain.background_tasks.clone();
    let held_live_tasks = domain.live_tasks.clone();
    let held_walk = domain.process_snapshot.is_some();
    let held_commands = domain.available_commands.clone();
    let held_agents = domain.available_agents.clone();
    let held_cards = domain.cards_snapshot.clone();
    let mut nudge = false;
    let mut turn_ended = None;
    let mut lost_prompts = Vec::new();
    // The occupant's unsettled delivery claims, handed back with its queue:
    // the caller carries them onto the successor or releases them by id.
    let mut lost_claims = Vec::new();
    // **A Connected ends the handoff it lands on.** `hold_view_facts` clears
    // the handoff with the occupant it belonged to, and the brief prompt -
    // queued and never started - would otherwise be taken with the queue and
    // carried to the successor as an ordinary Forge prompt. Found before the
    // reset; the caller answers it with the handoff's own ending.
    let judgment_prompt = if matches!(event, AgentEvent::Connected { .. }) {
        domain.handoff.judgment_uuid.as_deref().and_then(|uuid| domain.queued_prompt(uuid).cloned())
    } else {
        None
    };
    // **A judgment prompt the queue cannot answer for.** It may still be in
    // the task's command channel when the connect ends the handoff; the id
    // is remembered here so the command, arriving after the reset, is dropped
    // rather than run as an ordinary prompt on the successor.
    let judging_at_connect = if matches!(event, AgentEvent::Connected { .. }) {
        domain.handoff.judgment_uuid.clone()
    } else {
        None
    };
    // **The CLI's own report of a repository mutation is the one signal the
    // file watch cannot produce**: a commit or a stage touches only `.git`,
    // which the watch filters out, so the tree is re-read on the frame rather
    // than at the next staleness window. A published change is the same wake
    // plus a PR lookup, because the block the seat holds was looked up before
    // the PR existed.
    let repo_nudge = match event {
        AgentEvent::SdkMessage {
            msg: forge_primitives::Message::VcsStateChanged { .. }, ..
        } => Some(false),
        AgentEvent::SdkMessage {
            msg: forge_primitives::Message::CodeChangePublished { .. },
            ..
        } => Some(true),
        _ => None,
    };
    hold_view_facts(domain, event);
    if let AgentEvent::ConnectionFailed { .. } = event {
        // The subprocess is gone - drop the runtime/turn mirrors so the
        // in-flight guards don't read a stale turn. The failure mark goes
        // with them: the row reads its failure from the lifecycle.
        domain.runtime_state = None;
        domain.reset_turns();
        domain.replacement_pending = false;
        domain.turn_open = false;
        domain.pending_cancel = false;
        domain.failed_turn_at = None;
        domain.auto_continue = None;
        domain.auto_continue_spent = false;
        // No terminal `background_tasks_changed` follows a dead session,
        // so the last snapshot would stand forever - and the registry with
        // it, spinning rows over tasks a dead process never finished.
        (lost_prompts, lost_claims) = domain.drop_background_tasks();
        // The walk describes the subprocess's tree, so it goes with the
        // process: left standing it draws rows for processes that are not
        // there, and nothing follows a dead session that would replace it.
        domain.process_snapshot = None;
    }
    if let AgentEvent::SdkMessage {
        msg: forge_primitives::Message::Result { is_error, subtype, errors, terminal_reason, .. },
        ..
    } = event
    {
        // The stamp is spent on every outcome: a cancel that raced a turn
        // the CLI had already finished must not exempt the next failure.
        let cancelled = std::mem::take(&mut domain.pending_cancel);
        // **Every Result serves its turn, cancelled included.** The
        // reader's cancel lands as a failed Result; before this fold served
        // every Result, a cancelled Result advanced nothing here, so
        // outside an awaiting handoff's own abort (which served the
        // judgment turn) the committed turn stayed outstanding and
        // `turn_in_flight`/`working` read true until a later Complete
        // Result served it.
        domain.end_turn();
        // The turn's end is announced (#1486): the frames carry the
        // Result, but a page's live row reads its liveness from the record
        // and only this frame asks it to re-read. **Every Result announces**,
        // including one covering no turn at all (a `/compact` on an idle
        // seat): the frame states the CLI's terminator, and a page whose
        // record says nothing is in flight no-ops on it. The cancel flag is
        // the one the failure mark already spends, so an interrupt racing a
        // finished turn is announced as cancelled and a cancel spent by an
        // earlier result reads as a completion - the page settles either
        // way, and only its record-consult differs.
        turn_ended = Some(if cancelled {
            MovedTurnEnd::Cancelled
        } else {
            MovedTurnEnd::Complete { terminal_reason: terminal_reason.clone() }
        });
        // A foreground call cannot outlive the turn that ran it, and its own
        // ending frame does not always come: the `TaskStop` tool path sends
        // none, and a cancelled turn can bury the one it would have sent. A
        // backgrounded call outlives its turn and stays in the registry.
        domain.settle_foreground_holds();
        // An errored `Result` marks the slot for the rail, unless the
        // reader asked for the interruption - a cancel ends with the same
        // failed result a genuine error does.
        if *is_error && !cancelled {
            let at = std::time::SystemTime::now();
            domain.failed_turn_at = Some(at);
            // Every non-cancelled failed turn is this nudge's to answer,
            // whatever its class: the caller fires the continuation the
            // moment this fold returns, so a seat nobody is watching
            // resumes without the person having to type again (#2146).
            if !domain.auto_continue_spent {
                domain.auto_continue = Some(PendingAutoContinue {
                    reason: failure_reason(errors.as_deref(), subtype),
                });
                nudge = true;
            }
        } else if !*is_error {
            // A turn that finished ends the episode: a later failure is a
            // new one and gets its own nudge.
            domain.auto_continue = None;
            domain.auto_continue_spent = false;
        }
    }
    if let AgentEvent::SdkMessage { msg: forge_primitives::Message::Error { .. }, .. } = event {
        // A transport death ends the turn too; nothing marks for it, but
        // the stamp must not outlive the turn it was armed for, and the
        // turn's own accounting settles with it.
        domain.pending_cancel = false;
        domain.end_turn();
    }
    // The snapshot carries the whole set, so mirroring it is an
    // assignment and an empty one clears.
    if let AgentEvent::SdkMessage {
        msg: forge_primitives::Message::BackgroundTasksChanged { tasks, .. },
        ..
    } = event
    {
        domain.background_work = !tasks.is_empty();
        let parsed: Vec<crate::BackgroundTask> = tasks
            .iter()
            .filter_map(|task| {
                let entry = task.as_object()?;
                Some(crate::BackgroundTask {
                    task_id: entry.get("task_id")?.as_str()?.to_owned(),
                    // The registry names the background set by definition,
                    // and its entries carry no flag of their own.
                    is_backgrounded: true,
                    task_type: entry.get("task_type")?.as_str()?.to_owned(),
                    description: entry.get("description")?.as_str()?.to_owned(),
                    command: None,
                    tool_use_id: None,
                })
            })
            .collect();
        if parsed.len() != tasks.len() {
            tracing::debug!(
                target: "forge_workspace::session_task",
                event_name = "background_tasks_parse_dropped",
                dropped = tasks.len() - parsed.len(),
                entry_count = tasks.len(),
                "background_tasks_changed dropped unparseable entries; possible wire drift",
            );
        }
        domain.replace_background_tasks(parsed);
    }
    // The command a card carried, which is what the OS scan adopts a detached
    // process by and what tells a view that a rostered task has a row to draw.
    //
    // ANY card that carries a command, not only one whose input asked to run
    // in the background: the CLI backgrounds a bash three ways, and two of
    // them (`backgroundedByUser`, `assistantAutoBackgrounded`) cannot show on
    // the card. The `task_started` link is what scopes it - a command no
    // live task names is never read.
    if let AgentEvent::SdkMessage {
        msg: forge_primitives::Message::Assistant { message, .. },
        ..
    } = event
    {
        for block in &message.content {
            let forge_primitives::ContentBlock::ToolUse { id, input, .. } = block else {
                continue;
            };
            if let Some(command) = input.get("command").and_then(serde_json::Value::as_str) {
                domain.hold_background_command(id.clone(), command.to_owned());
            }
        }
    }
    // `task_started` is what links a task to the card that began it, and so
    // to the command. **A `local_bash` task it announces is a call this seat
    // is running**, backgrounded or not: the registry names only the
    // backgrounded ones, so a long foreground call is held here until the
    // `task_notification` that ends it.
    if let AgentEvent::SdkMessage {
        msg:
            forge_primitives::Message::TaskStarted {
                task_id,
                description,
                tool_use_id,
                task_type,
                extras,
                ..
            },
        ..
    } = event
    {
        if let Some(tool_use_id) = tool_use_id {
            domain.hold_task_tool_use(task_id.clone(), tool_use_id.clone());
        }
        // Two flags ride the frame's unmodelled fields: the dispatch marker
        // (a sub-agent's call is not this seat's row) and the CLI's own
        // backgrounding, which a consumer reads off the hold. A frame that
        // states neither is a session call the CLI did not background.
        let dispatched = crate::conversation_turns::stamped_parent(extras);
        let backgrounded =
            extras.get("is_backgrounded").and_then(serde_json::Value::as_bool).unwrap_or(false);
        if task_type.as_deref() == Some("local_bash")
            && !forge_primitives::names_a_dispatch(dispatched)
        {
            domain.note_live_task(crate::BackgroundTask {
                task_id: task_id.clone(),
                is_backgrounded: backgrounded,
                task_type: "local_bash".to_owned(),
                description: description.clone(),
                command: None,
                tool_use_id: tool_use_id.clone(),
            });
        }
    }
    // A task's own ending withdraws it from the live set. The notification is
    // the ending frame - it rides beside a terminal `task_updated` and names
    // the output file - and a terminal patch is the same answer a frame
    // earlier.
    if let AgentEvent::SdkMessage {
        msg: forge_primitives::Message::TaskNotification { task_id, tool_use_id, .. },
        ..
    } = event
    {
        domain.settle_live_task(task_id, tool_use_id.as_deref());
    }
    if let AgentEvent::SdkMessage {
        msg: forge_primitives::Message::TaskUpdated { task_id, patch, .. },
        ..
    } = event
        && patch.status.as_deref().is_some_and(task_status_is_terminal)
    {
        // The patch names only the task, so the id is the only match here.
        domain.settle_live_task(task_id, None);
    }
    if let AgentEvent::Connected { session_id, .. } = event {
        domain.session_id = Some(SessionId::new(session_id.clone()));
        domain.runtime_state = None;
        domain.reset_turns();
        domain.replacement_pending = false;
        domain.turn_open = false;
        // The failure mark named the last occupant's turn, and so did any
        // interrupt it was holding.
        domain.pending_cancel = false;
        domain.failed_turn_at = None;
        domain.auto_continue = None;
        domain.auto_continue_spent = false;
        // A second Connected is a new occupant in the same slot, and the
        // CLI re-sends the whole background set only when it changes: a
        // registry left standing would spin a row over a task that went
        // with the identity it belonged to.
        (lost_prompts, lost_claims) = domain.drop_background_tasks();
        // **The handoff's own brief prompt is not a carry.** This connect
        // ended the handoff it landed on; the caller settles the prompt with
        // the handoff's ending instead of handing it to the successor as an
        // ordinary Forge prompt.
        if let Some(uuid) = judging_at_connect
            && judgment_prompt.is_none()
        {
            domain.abandoned_judgment = Some(uuid);
        }
        if let Some(prompt) = judgment_prompt.as_ref() {
            lost_prompts.retain(|lost| lost.uuid != prompt.uuid);
        }
        // A new occupant has advertised nothing yet: the CLI sends
        // `system/init` at the head of a turn only, so the last one's
        // catalogues would stand until this one's first message - and
        // after a login swap they came from another account's config dir.
        domain.available_commands.clear();
        domain.available_agents.clear();
        // The agent catalogue is read from the first init of a turn, and
        // a swap that ends no turn - a mid-turn `/new`, a reconnect after
        // a login - never sees the Result that re-arms it. Left armed it
        // would drop the new occupant's own init and keep the list empty
        // for a whole turn, which is the state clearing the two above is
        // meant to end.
        domain.agents_emitted_this_turn = false;
        // It connected, so it is not waiting to be let in.
        domain.awaiting_login = false;
    }
    // The login wait, from the two signals the CLI actually sends: it
    // attributes the failure to the assistant message, or names it on the
    // retry frame. `AssistantMessageError` is typed, so nothing here keys
    // on prose.
    if let AgentEvent::SdkMessage { msg, .. } = event {
        match msg {
            forge_primitives::Message::Assistant {
                error: Some(forge_primitives::AssistantMessageError::AuthenticationFailed),
                ..
            } => domain.awaiting_login = true,
            forge_primitives::Message::System { subtype, data, .. }
                if subtype == API_RETRY_SUBTYPE =>
            {
                if let Some(update) = data
                    .as_object()
                    .and_then(forge_agent::translate::state_parsing::build_api_retry_update)
                    && update.error == forge_primitives::ApiRetryError::AuthenticationFailed
                {
                    domain.awaiting_login = true;
                }
            }
            _ => {}
        }
    }
    // A `TurnError` the classifier reads as auth-required holds the session
    // on `/login`. The class is derived where the event is built, so it is
    // read here rather than searched out of the message again, and a class
    // the producer could not name stays unclassified rather than being
    // guessed at.
    if let AgentEvent::TurnError { class, .. } = event
        && *class == forge_primitives::TurnErrorClass::AuthRequired
    {
        domain.awaiting_login = true;
    }
    // A turn that finished proves the credential works, so the wait is
    // over before any reconnect. Success only: a turn that died on the
    // missing credential ends with its own failed `Result`, and clearing
    // on that would undo the mark the frames above just set. The same
    // two-line test exists on the view surface, and folding the two into
    // one is its own piece.
    if let AgentEvent::SdkMessage {
        msg: forge_primitives::Message::Result { is_error, subtype, .. },
        ..
    } = event
        && !*is_error
        && subtype == "success"
    {
        domain.awaiting_login = false;
    }
    // Mirror runtime liveness from `session_state_changed` so the
    // workspace's in-flight guards see a turn authoritatively,
    // independent of a view's gate. Reuse the canonical decoder parser
    // rather than re-inlining it.
    if let AgentEvent::SdkMessage {
        msg: forge_primitives::Message::System { subtype, data, .. },
        ..
    } = event
        && subtype == "session_state_changed"
        && let Some(state) =
            forge_agent::translate::state_parsing::parse_runtime_session_state(data.get("state"))
    {
        domain.runtime_state = Some(state);
    }
    // Mirror the frames' own claim about the turn, which is the one signal
    // that covers a turn's OPENING: `turn_pending` is spent by the previous
    // Result and `session_state_changed` no longer arrives, so thinking and
    // prose alone left the header reading idle while the model worked
    // (`DomainSession::turn_open` carries the measured window).
    if let AgentEvent::SdkMessage { msg, .. } = event
        && let Some(said) = crate::domain_session::liveness_of(msg)
    {
        domain.note_liveness(said);
    }
    // The two catalogues the composer's autocomplete reads, as the CLI
    // last advertised them. Held on the session so a view arriving after
    // the turn started reads one answer rather than waiting for the next
    // init frame, which is a whole turn away.
    if let AgentEvent::SdkMessage {
        msg: forge_primitives::Message::System { subtype, data, .. },
        ..
    } = event
        && subtype == "init"
        && let Some(record) = data.as_object()
    {
        if let Some(entries) = record.get("slash_commands").and_then(serde_json::Value::as_array) {
            let commands =
                forge_agent::translate::commands::map_available_commands_from_json(entries);
            // An init frame that advertises none carries nothing about
            // them, and the CLI re-fires one every turn.
            if !commands.is_empty() {
                domain.available_commands = commands;
            }
        }
        if !domain.agents_emitted_this_turn
            && let Some(agents) = record.get("agents")
        {
            domain.available_agents =
                forge_agent::translate::agents::map_available_agents_from_names(Some(agents));
            domain.agents_emitted_this_turn = true;
        }
    }
    if let AgentEvent::SdkMessage {
        msg: forge_primitives::Message::CommandsChanged { commands, .. },
        ..
    } = event
    {
        let parsed = forge_agent::translate::commands::map_available_commands_from_json(commands);
        // A payload carrying entries that parse to none means the CLI's
        // entry shape changed under us, and storing it would wipe the
        // list; a legitimately empty one clears it.
        let drift = parsed.is_empty() && !commands.is_empty();
        if drift {
            // A view reading the surface alone would otherwise lose the
            // signal this guard logs.
            tracing::warn!(
                target: "forge_workspace::session_task",
                slot = %domain.key.display(),
                event_name = "commands_changed_parse_empty",
                message = "commands_changed carried entries but none parsed; likely wire drift, keeping prior list",
                outcome = "skipped",
                entry_count = commands.len(),
            );
        } else {
            domain.available_commands = parsed;
        }
    }
    // The turn boundary re-arms the agent read.
    if let AgentEvent::SdkMessage {
        msg: forge_primitives::Message::Result { .. } | forge_primitives::Message::Error { .. },
        ..
    } = event
    {
        domain.agents_emitted_this_turn = false;
    }
    // The instance list folds frame by frame, in this same walk: the frames
    // that open and settle a card are matched here either way, so the join
    // costs a lookup rather than a second pass over the conversation. The
    // push is change-gated on the list itself - a frame that moved nothing
    // announces nothing.
    if let AgentEvent::SdkMessage { msg, .. } = event {
        domain.card_tracker.apply(msg);
        let cards = domain.card_tracker.cards();
        if cards != domain.cards_snapshot {
            domain.cards_snapshot = cards;
        }
    }
    Moved {
        monitors: domain.monitors != held_monitors,
        background_tasks: domain.background_tasks != held_tasks
            || domain.live_tasks != held_live_tasks,
        processes: held_walk && domain.process_snapshot.is_none(),
        commands: domain.available_commands != held_commands,
        agents: domain.available_agents != held_agents,
        // Live news only: a connect seeds the list from the history it
        // carries and the read on that event answers it.
        cards: domain.cards_snapshot != held_cards
            && matches!(event, AgentEvent::SdkMessage { .. }),
        nudge,
        repo_nudge,
        turn_ended,
        lost_prompts,
        lost_claims,
        judgment_prompt,
    }
}

/// Drop every fact that describes one run of a session: the hook's mode
/// and effort, the model it resolved, the two bridge snapshots that
/// describe a subprocess tree, and the monitor set that run started.
///
/// This mirrors the view's own reset on the same events, so what it holds
/// is what a view draws. Two facts are deliberately not here, because the
/// view's reset does not touch them either: the sub-agent attribution
/// outlives the run it came from, and the process walk is cleared on the
/// death alone - where the tree it describes goes with the subprocess -
/// rather than on every identity this clears.
fn clear_runtime_identity(domain: &mut DomainSession) {
    domain.observed_permission_mode = None;
    domain.observed_effort = None;
    domain.current_model = None;
    domain.mcp_servers = None;
    domain.context_usage = None;
    // A handoff belongs to the occupant that was running it: its reply, its
    // parked request and its judgment describe a conversation the new one
    // does not carry.
    domain.handoff = crate::domain_session::HandoffState::default();
    domain.monitors.clear();
}

/// The facts this event carries that a view reads through the view
/// surface: the hook observation's mode and effort, the two bridge
/// snapshots, the resolved model, and the monitor set.
///
/// One source, two readers: each fact is folded from the same event the
/// `SessionUpdate` for it is built from, so the held copy cannot drift
/// from the streamed one.
fn hold_view_facts(domain: &mut DomainSession, event: &AgentEvent) {
    if let AgentEvent::Connected { current_model, available_models, history_updates, .. } = event {
        // A replacement occupant inherits nothing the last one held:
        // its hook mirrors describe a session that is gone, and its
        // bridge snapshots describe subprocesses that went with it.
        clear_runtime_identity(domain);
        domain.current_model = Some(current_model.clone());
        domain.available_models.clone_from(available_models);
        // The instance fold is seeded from the history the connect carries,
        // so a resumed seat answers the card list its history holds.
        domain.card_tracker = crate::subagent_cards::CardTracker::default();
        if let Some(history) = history_updates.as_ref() {
            for message in history {
                domain.card_tracker.apply(message);
            }
        }
        domain.cards_snapshot = domain.card_tracker.cards();
        // A monitor started before this process did is in the transcript
        // the connect carries, so the same fold runs over it: a view
        // opening the session sees the monitor rather than nothing. A
        // sub-agent's Monitor call is the instance's, not the session's.
        if let Some(history) = history_updates {
            for msg in history {
                if forge_primitives::messages::ran_under_a_dispatch(msg) {
                    continue;
                }
                fold_monitor(domain, msg, MonitorOrigin::Transcript);
            }
            // A transcript's monitors are all settled, so the seed drains in
            // the one call: a resumed session shows no section rather than a
            // row per monitor it ever ran.
            drain_settled_monitors(domain);
        }
    }
    // A connection that died leaves the session with no runtime identity.
    // The core blanks what a view reads through it - a mode or a model left
    // standing describes a run that is gone.
    if matches!(event, AgentEvent::ConnectionFailed { .. }) {
        clear_runtime_identity(domain);
    }
    if let AgentEvent::HookObservation { permission_mode, effort, .. } = event {
        if let Some(mode) =
            permission_mode.as_deref().and_then(forge_primitives::PermissionMode::from_wire)
        {
            domain.observed_permission_mode = Some(mode);
        }
        // An unreadable level is a level forge cannot name, not a reason
        // to forget the one already held.
        if let Some(level) = effort.as_deref().and_then(forge_primitives::EffortLevel::from_stored)
        {
            domain.observed_effort = Some(level);
        }
    }
    if let AgentEvent::McpSnapshot { servers, error, .. } = event {
        domain.mcp_servers = Some(crate::domain_session::McpServers {
            servers: servers.clone(),
            error: error.clone(),
        });
    }
    if let AgentEvent::ContextUsage { percentage, max_tokens, .. } = event {
        domain.context_usage = Some(crate::domain_session::ContextUsage {
            percent: *percentage,
            max_tokens: *max_tokens,
        });
    }
    if let AgentEvent::SdkMessage { msg, .. } = event {
        fold_monitor(domain, msg, MonitorOrigin::Wire);
        if let forge_primitives::Message::System { subtype, data, .. } = msg
            && subtype == "init"
        {
            reconcile_model_from_init(domain, data);
        }
    }
}

/// Take the model a turn's `system/init` names, which is how a switch
/// reaches a reader: `/model` re-fires the frame with the model the turn
/// runs under, and the frame arrives at the head of every turn besides.
///
/// A frame naming the model the session is already on changes nothing, so
/// a session that did not switch keeps the name its connect resolved
/// rather than being renamed to the CLI's own spelling of the same model.
fn reconcile_model_from_init(domain: &mut DomainSession, data: &serde_json::Value) {
    let Some(model_id) = data.get("model").and_then(serde_json::Value::as_str).map(str::trim)
    else {
        return;
    };
    if model_id.is_empty()
        || domain.current_model.as_ref().is_some_and(|held| held.resolved_id == model_id)
    {
        return;
    }
    // No requested id: the pin forge stamped described the model the
    // session connected on, and the CLI has just named a different one, so
    // the CLI's own answer is what names this model.
    domain.current_model = Some(forge_agent::session_lifecycle::resolve_current_model_from_inputs(
        model_id,
        None,
        None,
        &domain.available_models,
    ));
}

/// Whether a `task_updated` patch names a status that ends the task.
fn task_status_is_terminal(status: &str) -> bool {
    monitor_status_from_wire(status).is_some()
}

/// The status a terminal `task_updated` names, in the vocabulary the
/// renderers use. `None` for a status that is not terminal, and for one
/// forge does not know: a patch that only stamps an end time carries no
/// status at all.
fn monitor_status_from_wire(status: &str) -> Option<forge_primitives::MonitorStatus> {
    match status {
        "completed" => Some(forge_primitives::MonitorStatus::Completed),
        "failed" | "killed" | "stopped" => Some(forge_primitives::MonitorStatus::Stopped),
        _ => None,
    }
}

/// Which side of the session a monitor was folded from, which decides the
/// state it starts in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MonitorOrigin {
    /// The live wire, where a `Monitor` tool call means the monitor runs
    /// until a command frame settles it.
    Wire,
    /// The transcript a connect carries. It holds no lifecycle frame - the
    /// replay synthesizer emits user and assistant messages only - so a
    /// monitor found here is one whose task is over as far as this process
    /// can tell, and nothing that follows can settle it, because every
    /// settlement is keyed on the task id a transcript cannot carry.
    Transcript,
}

/// Fold one wire message into the session's monitor set: the `Monitor`
/// tool call that starts one, the task id the CLI assigns it, and the
/// lifecycle message that settles it.
///
/// The CLI's task ids are what the terminal transitions are keyed by,
/// so a record's `task_id` is what lets a later `task_updated` find it
/// at all.
fn fold_monitor(
    domain: &mut DomainSession,
    msg: &forge_primitives::Message,
    origin: MonitorOrigin,
) {
    match msg {
        forge_primitives::Message::Assistant { message, .. } => {
            for block in &message.content {
                let forge_primitives::ContentBlock::ToolUse { id, name, input, .. } = block else {
                    continue;
                };
                if name != "Monitor" {
                    continue;
                }
                let Some(parsed) = forge_agent::user_interaction::parse_monitor_input(input) else {
                    continue;
                };
                if domain.monitors.iter().any(|held| &held.tool_use_id == id) {
                    continue;
                }
                let status = match origin {
                    MonitorOrigin::Wire => forge_primitives::MonitorStatus::Running,
                    MonitorOrigin::Transcript => forge_primitives::MonitorStatus::Completed,
                };
                domain.monitors.push(forge_primitives::MonitorRecord {
                    tool_use_id: id.clone(),
                    task_id: None,
                    description: parsed.description,
                    command: parsed.command,
                    persistent: parsed.persistent,
                    timeout_ms: parsed.timeout_ms,
                    status,
                    output_file: None,
                    ended_at: None,
                });
            }
        }
        forge_primitives::Message::TaskStarted { task_id, tool_use_id: Some(id), .. } => {
            let Some(record) = domain.monitors.iter_mut().find(|held| &held.tool_use_id == id)
            else {
                return;
            };
            record.task_id.get_or_insert_with(|| task_id.clone());
        }
        forge_primitives::Message::TaskUpdated { task_id, patch, .. } => {
            // A status forge does not classify is one it cannot act on,
            // so only the instant is stamped then: it is a fact the frame
            // states whether or not this build can name how it ended.
            settle_monitor(
                domain,
                task_id,
                patch.status.as_deref().and_then(monitor_status_from_wire),
                None,
                patch.end_time,
            );
        }
        forge_primitives::Message::TaskNotification { task_id, status, output_file, .. } => {
            let settled = match status {
                forge_primitives::TaskNotificationStatus::Completed => {
                    Some(forge_primitives::MonitorStatus::Completed)
                }
                forge_primitives::TaskNotificationStatus::Failed
                | forge_primitives::TaskNotificationStatus::Stopped => {
                    Some(forge_primitives::MonitorStatus::Stopped)
                }
                // A status forge cannot name settles nothing, but it is
                // still a notification and the drain below is unconditional.
                forge_primitives::TaskNotificationStatus::Unknown => None,
            };
            if let Some(status) = settled {
                settle_monitor(domain, task_id, Some(status), Some(output_file.clone()), None);
            }
            // The notification is the last frame a monitor sends, so it is
            // where the set drains once nothing in it is running: a session
            // that ran a monitor an hour ago draws no section in any view.
            drain_settled_monitors(domain);
        }
        _ => {}
    }
}

/// Drop the monitor set once every entry in it is terminal.
fn drain_settled_monitors(domain: &mut DomainSession) {
    if !domain.monitors.is_empty()
        && domain.monitors.iter().all(|monitor| monitor.status.is_terminal())
    {
        domain.monitors.clear();
    }
}

fn settle_monitor(
    domain: &mut DomainSession,
    task_id: &str,
    status: Option<forge_primitives::MonitorStatus>,
    output_file: Option<String>,
    end_time_ms: Option<u64>,
) {
    let Some(record) =
        domain.monitors.iter_mut().find(|held| held.task_id.as_deref() == Some(task_id))
    else {
        return;
    };
    if let Some(status) = status {
        record.status = status;
    }
    if let Some(path) = output_file {
        record.output_file = Some(path);
    }
    if let Some(end_ms) = end_time_ms {
        record.ended_at =
            Some(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(end_ms));
    }
}

/// Forward an awaited permission outcome to the agent so the bridge
/// can complete the round-trip with the CLI subprocess.
fn spawn_permission_response_forwarder(
    agent: Arc<AgentHandle>,
    response_rx: tokio::sync::oneshot::Receiver<forge_primitives::PermissionOutcome>,
    session_id: String,
    tool_call_id: String,
) {
    let span = tracing::info_span!(
        "permission_response_forwarder",
        session_id = %session_id,
        tool_call_id = %tool_call_id,
    );
    tokio::task::spawn(
        async move {
            let Ok(outcome) = response_rx.await else {
                tracing::warn!(
                    target: "forge_workspace::session_task",
                    session_id = %session_id,
                    tool_call_id = %tool_call_id,
                    "permission response channel closed before forwarding"
                );
                return;
            };
            let selected_option = match &outcome {
                forge_primitives::PermissionOutcome::Selected { option_id, .. } => {
                    option_id.clone()
                }
                forge_primitives::PermissionOutcome::Cancelled => "cancelled".to_owned(),
            };
            let session_id_for_log = session_id.clone();
            let tool_call_id_for_log = tool_call_id.clone();
            match agent.permission_response(session_id, tool_call_id, outcome) {
                Ok(()) => {
                    tracing::info!(
                        target: "forge_workspace::session_task",
                        session_id = %session_id_for_log,
                        tool_call_id = %tool_call_id_for_log,
                        selected_option = %selected_option,
                        "permission response forwarded to bridge"
                    );
                }
                Err(err) => {
                    tracing::error!(
                        target: "forge_workspace::session_task",
                        session_id = %session_id_for_log,
                        tool_call_id = %tool_call_id_for_log,
                        selected_option = %selected_option,
                        error = %err,
                        "failed to forward permission response to bridge"
                    );
                }
            }
        }
        .instrument(span),
    );
}

/// Forward an awaited question outcome to the agent so the bridge
/// can complete the round-trip with the CLI subprocess.
fn spawn_question_response_forwarder(
    agent: Arc<AgentHandle>,
    response_rx: tokio::sync::oneshot::Receiver<forge_primitives::QuestionOutcome>,
    session_id: String,
    tool_call_id: String,
) {
    let span = tracing::info_span!(
        "question_response_forwarder",
        session_id = %session_id,
        tool_call_id = %tool_call_id,
    );
    tokio::task::spawn(
        async move {
            let Ok(outcome) = response_rx.await else {
                tracing::warn!(
                    target: "forge_workspace::session_task",
                    session_id = %session_id,
                    tool_call_id = %tool_call_id,
                    "question response channel closed before forwarding"
                );
                return;
            };
            let selected_option_count = match &outcome {
                forge_primitives::QuestionOutcome::Answered { selected_option_ids, .. } => {
                    selected_option_ids.len()
                }
                forge_primitives::QuestionOutcome::Cancelled => 0,
            };
            let session_id_for_log = session_id.clone();
            let tool_call_id_for_log = tool_call_id.clone();
            match agent.question_response(session_id, tool_call_id, outcome) {
                Ok(()) => {
                    tracing::info!(
                        target: "forge_workspace::session_task",
                        session_id = %session_id_for_log,
                        tool_call_id = %tool_call_id_for_log,
                        selected_option_count,
                        "question response forwarded to bridge"
                    );
                }
                Err(err) => {
                    tracing::error!(
                        target: "forge_workspace::session_task",
                        session_id = %session_id_for_log,
                        tool_call_id = %tool_call_id_for_log,
                        selected_option_count,
                        error = %err,
                        "failed to forward question response to bridge"
                    );
                }
            }
        }
        .instrument(span),
    );
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod connected_hook_tests;
