//! Auto-heal for dead seats: the supervisor that brings a durable orchestrator or
//! thread back when its subprocess closes while it should be up.

pub(crate) mod policy;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Instant, SystemTime};

use forge_primitives::SessionSlot;

use crate::Workspace;
use crate::crons::IST_OFFSET_MINUTES;
use crate::peers::{MessageId, WrappedKind, WrappedPrompt, seat_name};
use crate::protocol::Command;
use crate::workspace::{orchestrator_resume_kick, thread_resume_kick};
use policy::{HealPolicy, SeatFacts};

/// How the supervisor brings a seat back. Production dispatches through
/// the workspace; a test records the call instead of spawning a child.
#[async_trait::async_trait]
pub(crate) trait SeatRestart: Send + Sync {
    /// Bring `slot` back. `Ok` carries the session it came back on when
    /// one is known; `Err` is the refusal's reason, which the orchestrator's
    /// notice says instead of a restart.
    async fn restart(&self, slot: &SessionSlot) -> Result<Option<String>, String>;
}

/// How the supervisor tells a project's orchestrator about a thread. Production
/// dispatches a peer message; a test records the prose.
pub(crate) type Notify = Arc<dyn Fn(&SessionSlot, &str) + Send + Sync>;

/// The supervisor's per-slot memory: deaths since the last stable run, when
/// the current occupant connected, and a token that makes a superseded
/// timer a no-op.
#[derive(Default)]
struct Seat {
    deaths: u32,
    connected_at: Option<Instant>,
    generation: u64,
    /// Set by a close or a despawn before the seat's death can reach the
    /// supervisor. The next death consumes it and is not healed: the stop
    /// owns the seat, whatever its subprocess did on the way out.
    stopped: bool,
    /// The spawn identity of the thread entry the heal marked `Restarting`
    /// for this seat, captured when the mark landed. A transition out of
    /// the heal names this spawn and never a later occupant that replaced
    /// the Restarting entry.
    restarting_nonce: Option<u64>,
}

/// The auto-heal supervisor. One per workspace, built lazily the first time
/// a death reaches it.
pub(crate) struct Healing {
    workspace: Weak<Workspace>,
    restart: Arc<dyn SeatRestart>,
    notify: Notify,
    seats: Mutex<HashMap<SessionSlot, Seat>>,
}

/// What one pass through the supervisor's schedule decided.
enum ScheduleOutcome {
    /// An attempt is armed for the seat.
    Scheduled,
    /// A shutdown owns the return; nothing is armed.
    StoodDown,
    /// The attempt budget is spent; the seat stays failed.
    Exhausted,
}

impl Healing {
    pub(crate) fn new(
        workspace: Weak<Workspace>,
        restart: Arc<dyn SeatRestart>,
        notify: Notify,
    ) -> Arc<Self> {
        Arc::new(Self { workspace, restart, notify, seats: Mutex::new(HashMap::new()) })
    }

    /// Production wiring: the restart dispatches through the workspace,
    /// and a thread's notice is a peer message to its project's orchestrator.
    pub(crate) fn for_workspace(workspace: &Arc<Workspace>) -> Arc<Self> {
        let weak = Arc::downgrade(workspace);
        let restart = Arc::new(WorkspaceRestart { workspace: Arc::downgrade(workspace) });
        let notify_weak = Arc::downgrade(workspace);
        let notify: Notify = Arc::new(move |slot: &SessionSlot, body: &str| {
            let Some(workspace) = notify_weak.upgrade() else { return };
            if let Err(error) = workspace.dispatch(orchestrator_notice(slot, body.to_owned())) {
                tracing::warn!(
                    target: "forge_workspace::healing",
                    event_name = "seat_heal_notice_failed",
                    slot = %slot.display(),
                    %error,
                    "the heal's notice to the orchestrator could not be dispatched",
                );
            }
        });
        Self::new(weak, restart, notify)
    }

    /// A seat that had been up died and its connection failed. Walks the
    /// policy and either schedules the next attempt or leaves the seat
    /// failed with its diagnostic.
    pub(crate) fn note_death(
        self: &Arc<Self>,
        slot: &SessionSlot,
        diagnostic: &str,
        owner: Option<&tokio::sync::watch::Sender<bool>>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else { return };
        // **The stop the seat's own door announced goes first.** A close or
        // a despawn snaps the subprocess, whose death then arrives here; it
        // is the stop's death, not a crash to heal, and it never clears the
        // seat's cache even when the project has also left the config.
        let stopped = {
            let mut seats = self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut seats.entry(slot.clone()).or_default().stopped)
        };
        if stopped {
            self.forget(slot);
            workspace.clear_heal_progress(slot);
            return;
        }
        let Some(project_key) = workspace.project_key_for_name(slot.project()) else {
            // **A seat whose project has left the config will not heal**:
            // nothing can resolve where to bring it back, so a death that
            // still owns the slot ends its claim on the cached read
            // approvals.
            workspace.clear_vault_seat_approvals_on_death(slot, owner);
            return;
        };
        if workspace.despawn_cleanup_pending(&project_key, slot.label()) {
            self.forget(slot);
            workspace.clear_heal_progress(slot);
            return;
        }
        let policy = HealPolicy::from_config(&workspace.config_arc().sessions);
        let facts = seat_facts(&workspace, slot, &project_key);
        if !policy.is_eligible(facts) {
            // Read the spawn identity the heal captured when it marked the
            // entry Restarting before `forget` drops the seat.
            let restarting_nonce = self.restarting_nonce(slot);
            // A shutdown, an ad-hoc seat or a heal turned off mid-flight
            // owns this seat now; a stale attempt from an earlier death
            // must not survive it, and the row must stop saying restarting
            // when no attempt is coming.
            self.forget(slot);
            workspace.clear_heal_progress(slot);
            // **A death that will never heal ends the seat's claim on its
            // cached vault read approvals**, but only while the dying task
            // is still the slot's owner: a stale death from a superseded
            // task must not wipe a live successor's cache.
            workspace.clear_vault_seat_approvals_on_death(slot, owner);
            if !slot.is_orchestrator() {
                let nonce =
                    restarting_nonce.or_else(|| workspace.restarting_thread_spawn_nonce(slot));
                if let Some(spawn_nonce) = nonce {
                    // The entry a heal had marked Restarting would otherwise
                    // keep that word with nothing behind it. The progress is
                    // cleared above, so the transition is not skipped as an
                    // in-flight heal. The captured spawn identity keeps this
                    // transition on the occupant the heal marked Restarting,
                    // never a later spawn that superseded it; with no
                    // captured mark the fallback only takes an entry still
                    // left Restarting.
                    crate::workspace::transition_thread_to_failed(
                        &workspace,
                        &project_key,
                        slot,
                        spawn_nonce,
                        Some(diagnostic.to_owned()),
                    );
                }
            }
            return;
        }
        if matches!(
            self.schedule(&workspace, slot, &project_key, diagnostic, SystemTime::now()),
            ScheduleOutcome::Exhausted
        ) {
            // The death spent the last of the budget; the seat stays failed
            // for the run. The clear reaches only a seat the dying task
            // still owns, never a live successor's.
            workspace.clear_vault_seat_approvals_on_death(slot, owner);
        }
    }

    /// Count one death and either schedule the next attempt or leave the
    /// seat failed and escalate. A subprocess death and an attempt whose
    /// resume was refused both walk this path, so both spend the same
    /// budget and carry their own diagnostic.
    fn schedule(
        self: &Arc<Self>,
        workspace: &Arc<Workspace>,
        slot: &SessionSlot,
        project_key: &crate::ProjectKey,
        diagnostic: &str,
        died_at: SystemTime,
    ) -> ScheduleOutcome {
        // **A shutdown owns the return**, including one that began after
        // this death was accepted or while its attempt was running: nothing
        // new is armed, and the boot re-spawn brings a durable seat back.
        if workspace.is_shutting_down() {
            self.forget(slot);
            workspace.clear_heal_progress(slot);
            return ScheduleOutcome::StoodDown;
        }
        let policy = HealPolicy::from_config(&workspace.config_arc().sessions);
        let (deaths, generation, restarting_nonce) = {
            let mut seats = self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let seat = seats.entry(slot.clone()).or_default();
            if seat.connected_at.is_some_and(|at| policy.resets_after(at.elapsed())) {
                seat.deaths = 0;
            }
            seat.deaths += 1;
            seat.connected_at = None;
            seat.stopped = false;
            seat.generation += 1;
            (seat.deaths, seat.generation, seat.restarting_nonce)
        };
        let Some(wait) = policy.next_after(deaths) else {
            // The budget is spent: the seat stays failed with the last
            // diagnostic, and this line is the record of the giving-up.
            workspace.clear_heal_progress(slot);
            if !slot.is_orchestrator() {
                let nonce =
                    restarting_nonce.or_else(|| workspace.restarting_thread_spawn_nonce(slot));
                if let Some(spawn_nonce) = nonce {
                    // The row must stop saying Restarting even when no
                    // further death arrives to repaint it - a refused final
                    // attempt has none. The progress is already cleared, so
                    // the transition is not skipped as an in-flight heal.
                    // The captured spawn identity keeps this transition on
                    // the occupant the heal marked Restarting, never a later
                    // spawn that superseded it; with no captured mark the
                    // fallback only takes an entry still left Restarting.
                    crate::workspace::transition_thread_to_failed(
                        workspace,
                        project_key,
                        slot,
                        spawn_nonce,
                        Some(diagnostic.to_owned()),
                    );
                }
            }
            tracing::warn!(
                target: "forge_workspace::healing",
                event_name = "seat_heal_exhausted",
                slot = %slot.display(),
                attempts = policy.attempts,
                reason = %diagnostic,
                "the seat died again after its restart budget; it is left failed",
            );
            if !slot.is_orchestrator() {
                (self.notify)(slot, &escalation_notice(slot, died_at, diagnostic, policy.attempts));
            }
            return ScheduleOutcome::Exhausted;
        };
        let next_at = SystemTime::now() + wait;
        workspace.set_heal_progress(slot, deaths, next_at);
        if !slot.is_orchestrator() {
            let marked = workspace.mark_thread_restarting(project_key, slot);
            let mut seats = self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(seat) = seats.get_mut(slot)
                && seat.generation == generation
            {
                seat.restarting_nonce = marked;
            }
        }
        tracing::info!(
            target: "forge_workspace::healing",
            event_name = "seat_heal_scheduled",
            slot = %slot.display(),
            attempt = deaths,
            wait_ms = wait.as_millis(),
            reason = %diagnostic,
            "the seat died and forge is bringing it back",
        );
        let healing = Arc::clone(self);
        let slot = slot.clone();
        let diagnostic = diagnostic.to_owned();
        let attempts = policy.attempts;
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            healing.fire(&slot, generation, died_at, &diagnostic, deaths, attempts).await;
        });
        ScheduleOutcome::Scheduled
    }

    /// An occupant connected on `slot`: any scheduled attempt is cancelled,
    /// and the run's clock starts.
    pub(crate) fn note_connected(&self, slot: &SessionSlot) {
        let mut seats = self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let seat = seats.entry(slot.clone()).or_default();
        seat.generation += 1;
        seat.connected_at = Some(Instant::now());
        seat.stopped = false;
        seat.restarting_nonce = None;
        drop(seats);
        if let Some(workspace) = self.workspace.upgrade() {
            workspace.clear_heal_progress(slot);
        }
    }

    /// The seat was deliberately stopped (a close or a despawn). Its count
    /// and its pending attempt go, and the stop is remembered so the
    /// subprocess death the stop causes is not mistaken for a crash.
    pub(crate) fn note_stopped(&self, slot: &SessionSlot) {
        let mut seats = self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let seat = seats.entry(slot.clone()).or_default();
        seat.generation += 1;
        seat.deaths = 0;
        seat.connected_at = None;
        seat.stopped = true;
        seat.restarting_nonce = None;
        drop(seats);
        if let Some(workspace) = self.workspace.upgrade() {
            workspace.clear_heal_progress(slot);
        }
    }

    /// The spawn identity the heal captured when it last marked `slot`'s
    /// thread entry `Restarting`, if any.
    fn restarting_nonce(&self, slot: &SessionSlot) -> Option<u64> {
        let seats = self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        seats.get(slot).and_then(|seat| seat.restarting_nonce)
    }

    /// Forget one seat's attempts without touching the row: used when a
    /// death turns out not to be heal-eligible.
    fn forget(&self, slot: &SessionSlot) {
        let mut seats = self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        seats.remove(slot);
    }

    /// A scheduled attempt fired. Re-check that the seat is still the one
    /// that was scheduled, and still dead, then restart it and tell the
    /// orchestrator what happened.
    async fn fire(
        self: Arc<Self>,
        slot: &SessionSlot,
        generation: u64,
        died_at: SystemTime,
        diagnostic: &str,
        attempt: u32,
        attempts: usize,
    ) {
        {
            let seats = self.seats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if seats.get(slot).is_none_or(|seat| seat.generation != generation) {
                return;
            }
        }
        let Some(workspace) = self.workspace.upgrade() else { return };
        // **A shutdown owns the return.** A timer armed before the wind-down
        // must not write a fresh attempt over the teardown; the boot
        // re-spawn is what brings a durable seat back after a restart.
        if workspace.is_shutting_down() {
            self.forget(slot);
            workspace.clear_heal_progress(slot);
            return;
        }
        // A reader opened the seat, a peer woke it, or a new thread took
        // the label: the race the re-check exists for.
        if workspace.session_is_live(slot) {
            self.forget(slot);
            workspace.clear_heal_progress(slot);
            return;
        }
        // **A closed seat is the reader's stop, not a crash.** The close's
        // `note_stopped` bumps the generation, so an attempt firing after it
        // returns above; this is the window where the attempt was already
        // past that check when the close landed.
        if slot.is_orchestrator()
            && matches!(
                workspace.stored_seat_state(slot),
                Some(crate::store::sessions::SeatState::Closed)
            )
        {
            self.forget(slot);
            workspace.clear_heal_progress(slot);
            return;
        }
        if !slot.is_orchestrator() {
            let Some(project_key) = workspace.project_key_for_name(slot.project()) else {
                self.forget(slot);
                workspace.clear_heal_progress(slot);
                return;
            };
            let threads = workspace.list_live_threads(&project_key);
            if crate::threads::live_thread_with_label(&threads, slot.label()).is_some() {
                self.forget(slot);
                workspace.clear_heal_progress(slot);
                return;
            }
            // The row is the seat's durable handle: a close or despawn
            // deleted it, so there is nothing to bring back.
            if !matches!(workspace.stored_thread_row(&project_key, slot.label()), Ok(Some(_))) {
                self.forget(slot);
                workspace.clear_heal_progress(slot);
                return;
            }
        }
        let outcome = self.restart.restart(slot).await;
        if !slot.is_orchestrator() {
            (self.notify)(
                slot,
                &attempt_notice(slot, died_at, diagnostic, attempt, attempts, &outcome),
            );
        }
        if let Err(reason) = &outcome {
            // **A refused resume is a failed attempt, not a quiet stop.**
            // The budget keeps burning, and the reason rides the next
            // attempt and the escalation exactly as a death's does.
            //
            // **A failed attempt ends the seat's claim on its cached vault
            // read approvals.** Every refusal that never connected - the
            // handler's own error, a facade refusal before dispatch, the
            // heal's early lookups, or a fresh task that dies before
            // connecting - leaves the seat failed with the cache intact
            // otherwise, and a later same-label spawn would inherit them.
            // A successful attempt (a resumed occupant, or a closed seat's
            // quiet stop) keeps them.
            workspace.clear_vault_seat_approvals_after_failed_attempt(slot);
            if let Some(project_key) = workspace.project_key_for_name(slot.project()) {
                let _ = self.schedule(&workspace, slot, &project_key, reason, SystemTime::now());
            }
        }
    }
}

/// The facts eligibility is decided on, read from the workspace's current
/// state at each death, so a live config reload applies.
fn seat_facts(
    workspace: &Workspace,
    slot: &SessionSlot,
    project_key: &crate::ProjectKey,
) -> SeatFacts {
    let durable = if slot.is_orchestrator() {
        true
    } else {
        matches!(workspace.stored_thread_row(project_key, slot.label()), Ok(Some(_)))
    };
    SeatFacts {
        durable,
        // A death reaches here from a seat that had connected, or from a
        // failed resume of a seat already healing; both mean the seat was
        // up and is now down, which is what this fact answers.
        connected_once: true,
        // The stop flag and the despawn cleanup are checked by `note_death`
        // before this is built; what is left here is a non-issue.
        stopping: false,
        shutting_down: workspace.is_shutting_down(),
    }
}

/// The production restart: the workspace's own spawn paths, which are the
/// ones the boot re-spawn and the cron wake already use.
pub(crate) struct WorkspaceRestart {
    pub(crate) workspace: Weak<Workspace>,
}

#[async_trait::async_trait]
impl SeatRestart for WorkspaceRestart {
    /// Bring a seat back through the workspace's own spawn paths: an
    /// orchestrator answers `Ok(None)` whether it spawned or the row was
    /// closed, a thread answers `Ok(Some(session id))`, a row that was
    /// working carries the restart note or its stored `resume_kick`, and a
    /// parked row resumes with neither.
    async fn restart(&self, slot: &SessionSlot) -> Result<Option<String>, String> {
        let Some(workspace) = self.workspace.upgrade() else {
            return Err("the workspace is gone".to_owned());
        };
        if slot.is_orchestrator() {
            let state = workspace.stored_seat_state(slot);
            // **The close owns the seat**: this is the stop, not a failed
            // attempt, so nothing is scheduled behind it.
            if matches!(state, Some(crate::store::sessions::SeatState::Closed)) {
                return Ok(None);
            }
            // **A death leaves the row's state as it was.** A row that read
            // `working` earns the restart note, the same rule the boot wave
            // reads, and the spawn is told it may not open a closed seat.
            let resume_kick = orchestrator_resume_kick(state);
            // The same handler `Command::SpawnProject` runs (the cron wake's
            // own), called directly because the command bus drops the
            // refusal and a failed attempt must count. It resumes the orchestrator
            // under its stored session and re-spawns its threads on
            // connect.
            crate::spawn::handle_heal_project_spawn(
                &workspace,
                slot.project(),
                forge_agent::client::SessionLaunchSettings { resume_kick, ..Default::default() },
            )
            .map(|()| None)
        } else {
            restart_thread(&workspace, slot).await
        }
    }
}

/// Resume one thread through the spawn its boot re-spawn uses: that path
/// ensures the worktree it needs, so a missing one is re-created rather
/// than refused.
async fn restart_thread(
    workspace: &Arc<Workspace>,
    slot: &SessionSlot,
) -> Result<Option<String>, String> {
    let project_key = workspace
        .project_key_for_name(slot.project())
        .ok_or_else(|| format!("no configured project named '{}'", slot.project()))?;
    let row = match workspace.stored_thread_row(&project_key, slot.label()) {
        Ok(Some(row)) => row,
        Ok(None) => return Err("its stored row is gone".to_owned()),
        Err(error) => return Err(format!("its stored row could not be read: {error}")),
    };
    let orchestrator = SessionSlot::orchestrator(slot.org(), slot.project());
    let facade = crate::mcp::threads::facade::ProdThreadFacade::from_arc(workspace);
    let kick = thread_resume_kick(&row);
    facade
        .spawn_thread_for_heal(
            &orchestrator,
            slot.label().to_owned(),
            row.charter.unwrap_or_default(),
            kick,
            // The row's own resume kick stays the row's: this spawn only
            // delivers the live kick.
            None,
            row.interactive.unwrap_or(false),
            true,
            row.mcp_families,
            row.cwd,
            // The engine the thread's record holds, so a heal brings it
            // back on the binary it was spawned with.
            row.engine,
        )
        .await
        .map(|reply| Some(reply.session_id))
        .map_err(|error| error.message())
}

/// The notice one thread death earns: the instant, the diagnostic, the
/// attempt and what it did. The seat is named the way an envelope names
/// it, so the orchestrator can address it back.
fn attempt_notice(
    thread: &SessionSlot,
    died_at: SystemTime,
    diagnostic: &str,
    attempt: u32,
    attempts: usize,
    outcome: &Result<Option<String>, String>,
) -> String {
    let seat = seat_name(thread);
    let time = clock_text(died_at).unwrap_or_else(|| "an unrecorded time".to_owned());
    let outcome = match outcome {
        Ok(Some(session)) => {
            format!("Restarted, attempt {attempt} of {attempts}, session {session}.")
        }
        Ok(None) => format!("Restarted, attempt {attempt} of {attempts}."),
        Err(reason) => format!("Restart failed, attempt {attempt} of {attempts}: {reason}."),
    };
    format!("{seat} died at {time}: {diagnostic}. {outcome}")
}

/// The notice a spent budget earns: the restarts are over and the seat
/// stays down with the diagnostic that ended it.
fn escalation_notice(
    thread: &SessionSlot,
    died_at: SystemTime,
    diagnostic: &str,
    attempts: usize,
) -> String {
    let seat = seat_name(thread);
    let time = clock_text(died_at).unwrap_or_else(|| "an unrecorded time".to_owned());
    format!(
        "{seat} died again at {time}: {diagnostic}. Left Failed after {attempts} restarts; it \
         stays down until it is started again."
    )
}

/// The instant as the notice spells it: IST first and UTC in parentheses,
/// so the reader needs no arithmetic on either clock.
fn clock_text(at: SystemTime) -> Option<String> {
    let since_epoch = at.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    let utc = chrono::DateTime::from_timestamp(
        i64::try_from(since_epoch.as_secs()).ok()?,
        since_epoch.subsec_nanos(),
    )?;
    let ist = utc.checked_add_signed(chrono::TimeDelta::minutes(IST_OFFSET_MINUTES))?;
    Some(format!("{} IST ({}Z)", ist.format("%H:%M:%S"), utc.format("%H:%M:%S")))
}

/// The command that carries a thread's notice to its project's orchestrator: the
/// same envelope path `agents__send_message` uses, so a delivery to a
/// sleeping orchestrator parks and lands on wake.
fn orchestrator_notice(thread: &SessionSlot, body: String) -> Command {
    Command::DeliverPeerPrompt {
        caller: thread.clone(),
        target_project: thread.project().to_owned(),
        wrapped: WrappedPrompt {
            id: MessageId::mint(),
            kind: WrappedKind::Message,
            sender_name: seat_name(thread),
            sender_org: thread.org().to_owned(),
            body,
        },
        respond: None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use forge_primitives::SessionSlot;

    use crate::workspace::DYNAMIC_THREAD_RESTART_NOTE;

    use super::*;

    type Calls = Arc<Mutex<Vec<SessionSlot>>>;
    type Notices = Arc<Mutex<Vec<(SessionSlot, String)>>>;

    /// **A heal kicks only the thread whose row was working.** A
    /// thread that was parked when it died comes back parked; its own
    /// `resume_kick` rides the kick only when the row says it was working.
    #[test]
    fn a_heal_kicks_only_a_seat_that_was_working() {
        use crate::store::sessions::{SeatState, SessionRecord};

        let row = |state: Option<SeatState>| SessionRecord {
            org: "Default".to_owned(),
            project: "forge".to_owned(),
            label: "steward".to_owned(),
            session_id: Some("id-1".to_owned()),
            charter: None,
            kick: None,
            resume_kick: Some("re-read the notes".to_owned()),
            interactive: None,
            seat_state: state,
            is_git_repo: None,
            mcp_families: None,
            cwd: None,
            engine: None,
        };

        assert_eq!(
            thread_resume_kick(&row(Some(SeatState::Working))).as_deref(),
            Some("re-read the notes"),
            "a thread that was working resumes with its own kick",
        );
        let mut bare = row(Some(SeatState::Working));
        bare.resume_kick = None;
        assert_eq!(
            thread_resume_kick(&bare).as_deref(),
            Some(DYNAMIC_THREAD_RESTART_NOTE),
            "and falls back to the generic note",
        );
        assert_eq!(
            thread_resume_kick(&row(Some(SeatState::Idle))),
            None,
            "a thread that was parked is resumed with nothing",
        );
        assert_eq!(
            thread_resume_kick(&row(None)),
            None,
            "a row written before the field reads as parked, never as working",
        );
    }

    /// The orchestrator heal reads the same stored state the boot wave
    /// does: only a row that was working earns the restart note.
    #[test]
    fn an_orchestrator_heal_kicks_only_a_seat_that_was_working() {
        use crate::store::sessions::SeatState;

        for (state, expected) in [
            (
                Some(SeatState::Working),
                Some(crate::workspace::ORCHESTRATOR_RESTART_NOTE.to_owned()),
            ),
            (Some(SeatState::Idle), None),
            (None, None),
        ] {
            assert_eq!(
                orchestrator_resume_kick(state),
                expected,
                "orchestrator resume kick for {state:?}",
            );
        }
    }

    /// Records each restart, so a test watches the decision without
    /// spawning a child, and answers every attempt with `outcome`.
    struct RecordingRestart {
        calls: Calls,
        outcome: Result<Option<String>, String>,
    }

    #[async_trait::async_trait]
    impl SeatRestart for RecordingRestart {
        async fn restart(&self, slot: &SessionSlot) -> Result<Option<String>, String> {
            self.calls.lock().expect("recorder").push(slot.clone());
            self.outcome.clone()
        }
    }

    fn recorder(outcome: Result<Option<String>, String>) -> (Arc<dyn SeatRestart>, Calls) {
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let restart = Arc::new(RecordingRestart { calls: Arc::clone(&calls), outcome });
        (restart, calls)
    }

    /// Records the notice the supervisor would send a project's orchestrator.
    fn notifier() -> (Notify, Notices) {
        let notices: Notices = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&notices);
        let notify: Notify = Arc::new(move |slot: &SessionSlot, body: &str| {
            seen.lock().expect("notices").push((slot.clone(), body.to_owned()));
        });
        (notify, notices)
    }

    /// A workspace with one configured project and a stored row for its
    /// thread `probe-heal`: the durable thread the supervisor may bring
    /// back.
    fn seeded_thread() -> (Arc<Workspace>, SessionSlot) {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _rx) = Workspace::testing_stub();
        let db = crate::store::Db::open(&dir.path().join("db.redb")).expect("the store");
        workspace.attach_store_for_test(db);
        workspace.seed_test_project("forge", "/tmp/forge-heal-test");
        let key = workspace
            .list_projects()
            .into_iter()
            .find(|view| view.name == "forge")
            .expect("the seeded project")
            .key;
        workspace.seed_test_thread_row(&key, "probe-heal");
        // The tempdir must outlive the store read below; the store holds
        // its own file handle, so dropping the guard here is safe.
        let slot = SessionSlot::thread("TestOrg", "forge", "probe-heal");
        (workspace, slot)
    }

    /// A death schedules one resume at the settled wait, and the row draws
    /// the attempt while it waits. Catches a supervisor that restarts
    /// immediately, or one that never records the state the row reads.
    #[tokio::test(start_paused = true)]
    async fn a_thread_death_schedules_one_resume() {
        let (workspace, slot) = seeded_thread();
        let (restart, calls) = recorder(Ok(None));
        let (notify, _notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        healing.note_death(&slot, "the claude subprocess closed its output stream", None);

        let progress = workspace.heal_progress(&slot).expect("the row draws restarting");
        assert_eq!(progress.attempt, 1, "the first restart after the death");
        assert!(calls.lock().expect("recorder").is_empty(), "nothing fires before the wait");

        // The spawned timer arms its sleep on its first poll; advance
        // only after that, or it arms at the advanced instant instead.
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(5)).await;
        tokio::task::yield_now().await;
        assert_eq!(
            calls.lock().expect("recorder").as_slice(),
            std::slice::from_ref(&slot),
            "one resume, on the dead seat",
        );
    }

    /// A seat that connects before the timer fires cancels the attempt:
    /// a reader opening the seat, or a peer message waking it, got there
    /// first.
    #[tokio::test(start_paused = true)]
    async fn a_connected_seat_cancels_the_scheduled_attempt() {
        let (workspace, slot) = seeded_thread();
        let (restart, calls) = recorder(Ok(None));
        let (notify, _notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        healing.note_death(&slot, "the subprocess closed", None);
        // Arm the timer before the connect cancels it, or the test would
        // prove nothing about the cancel.
        tokio::task::yield_now().await;
        healing.note_connected(&slot);
        assert!(workspace.heal_progress(&slot).is_none(), "the row stops saying restarting");

        tokio::time::advance(Duration::from_secs(60)).await;
        tokio::task::yield_now().await;
        assert!(calls.lock().expect("recorder").is_empty(), "the cancelled attempt never fires");
    }

    /// Each death moves the attempt and its wait: +5 s, then +30 s. Catches
    /// a supervisor that counts deaths into the wrong slot or reuses the
    /// first interval forever.
    #[tokio::test(start_paused = true)]
    async fn the_attempt_and_its_wait_move_with_each_death() {
        let (workspace, slot) = seeded_thread();
        let (restart, calls) = recorder(Ok(None));
        let (notify, _notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        healing.note_death(&slot, "closed", None);
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(5)).await;
        tokio::task::yield_now().await;
        assert_eq!(calls.lock().expect("recorder").len(), 1);

        healing.note_death(&slot, "closed again", None);
        let progress = workspace.heal_progress(&slot).expect("the second attempt is recorded");
        assert_eq!(progress.attempt, 2, "the second restart");
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(29)).await;
        tokio::task::yield_now().await;
        assert_eq!(calls.lock().expect("recorder").len(), 1, "30 s has not passed yet");
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(calls.lock().expect("recorder").len(), 2, "the second attempt fires at 30 s");
    }

    /// Every thread death reaches the project's orchestrator once, with the time
    /// in IST and UTC, the diagnostic, the attempt and what the attempt
    /// did - and it goes out even when attempt 1 heals the seat. Catches a
    /// supervisor silent on success, or one that tells the orchestrator before the
    /// attempt has an outcome.
    #[tokio::test(start_paused = true)]
    async fn a_thread_death_tells_the_orchestrator_what_happened() {
        let (workspace, slot) = seeded_thread();
        let (restart, _calls) = recorder(Ok(Some("session-healed".to_owned())));
        let (notify, notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        healing.note_death(&slot, "the claude subprocess closed its output stream", None);
        assert!(notices.lock().expect("notices").is_empty(), "the outcome is not in yet");

        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(5)).await;
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;

        let notices = notices.lock().expect("notices");
        let (from, body) = notices.first().expect("the orchestrator hears about the death");
        assert_eq!(from, &slot, "the dying thread is the sender the envelope names");
        assert!(body.contains("died at"), "the time the seat died: {body}");
        assert!(body.contains(" IST ("), "IST first, UTC in parentheses: {body}");
        assert!(body.contains('Z'), "the UTC half is spelled: {body}");
        assert!(
            body.contains("the claude subprocess closed its output stream"),
            "the diagnostic: {body}",
        );
        assert!(body.contains("attempt 1 of 3"), "the attempt: {body}");
        assert!(body.contains("session-healed"), "the outcome: {body}");
        assert_eq!(notices.len(), 1, "one message per death");
    }

    /// A spent budget escalates once, naming the restarts and the
    /// diagnostic that ended the run. Catches an escalation that reads as
    /// one more attempt, or a notice per refused attempt instead.
    #[tokio::test(start_paused = true)]
    async fn a_spent_budget_escalates_once() {
        let (workspace, slot) = seeded_thread();
        // Each restart works and the child dies again straight after it:
        // the crash loop, where the deaths - not the attempts - spend the
        // budget.
        let (restart, calls) = recorder(Ok(Some("session-healed".to_owned())));
        let (notify, notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        for attempt in 1..=3 {
            healing.note_death(&slot, "the subprocess closed", None);
            tokio::task::yield_now().await;
            let wait = match attempt {
                1 => 5,
                2 => 30,
                _ => 120,
            };
            tokio::time::advance(Duration::from_secs(wait)).await;
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
        }
        assert_eq!(calls.lock().expect("recorder").len(), 3, "three restarts were attempted");

        healing.note_death(&slot, "the subprocess closed again", None);
        let notices = notices.lock().expect("notices");
        let (_, body) = notices.last().expect("the escalation reaches the orchestrator");
        assert!(
            body.contains("Left Failed after 3 restarts"),
            "the seat is done for this run: {body}",
        );
        assert!(body.contains("the subprocess closed again"), "the last diagnostic: {body}");
        assert!(!body.contains("attempt 4"), "the escalation is not a fourth attempt: {body}");
    }

    /// **A death that follows a stop is the stop's.** A close or a despawn
    /// kills the child itself, and the death that arrives afterwards must
    /// not schedule anything - the stop already owns the seat.
    #[tokio::test(start_paused = true)]
    async fn a_stopped_seat_is_not_healed() {
        let (workspace, slot) = seeded_thread();
        let (restart, calls) = recorder(Ok(None));
        let (notify, notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        healing.note_stopped(&slot);
        healing.note_death(&slot, "the subprocess closed", None);

        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(60)).await;
        tokio::task::yield_now().await;
        assert!(calls.lock().expect("recorder").is_empty(), "the stop owns the seat");
        assert!(notices.lock().expect("notices").is_empty(), "a stop's death is not news");
        assert!(workspace.heal_progress(&slot).is_none(), "the row does not say restarting");
    }

    /// **A shutdown owns the return.** A timer armed before the wind-down
    /// must not write a fresh attempt over the teardown; the boot re-spawn
    /// is what brings a durable seat back after a restart.
    #[tokio::test(start_paused = true)]
    async fn a_scheduled_heal_does_not_fire_after_a_shutdown_begins() {
        let (workspace, slot) = seeded_thread();
        let (restart, calls) = recorder(Ok(None));
        let (notify, notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        healing.note_death(&slot, "the subprocess closed", None);
        tokio::task::yield_now().await;
        assert!(workspace.heal_progress(&slot).is_some(), "the attempt is scheduled");
        let _ = workspace.shutdown_within(Duration::from_millis(10)).await;

        tokio::time::advance(Duration::from_secs(60)).await;
        tokio::task::yield_now().await;
        assert!(calls.lock().expect("recorder").is_empty(), "the shutdown stops the attempt");
        assert!(notices.lock().expect("notices").is_empty(), "and nothing is announced");
        assert!(
            workspace.heal_progress(&slot).is_none(),
            "the row does not keep saying restarting"
        );
    }

    /// **A death that is no longer eligible takes the row's mark with it.**
    /// A heal in flight whose seat stops being durable - its row gone, or
    /// `heal` turned off in a reload - must not leave the row saying
    /// restarting with no attempt coming.
    #[tokio::test(start_paused = true)]
    async fn an_ineligible_death_clears_the_heal_progress() {
        let (workspace, slot) = seeded_thread();
        let key = workspace.project_key_for_name("forge").expect("the fixture project");
        // The registry entry a death leaves, marked the way the heal marks
        // it between attempts.
        let mut entry = thread_entry(&slot);
        entry.status = forge_primitives::ThreadLiveness::Restarting;
        workspace.insert_live_thread(&key, entry);
        let (restart, _calls) = recorder(Ok(None));
        let (notify, _notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        healing.note_death(&slot, "the subprocess closed", None);
        assert!(workspace.heal_progress(&slot).is_some(), "the first attempt is scheduled");

        // The row goes while the seat is healing, and the occupant the
        // attempt brings up dies before connecting: the seat is no longer
        // durable, so the death is refused.
        assert!(workspace.delete_thread_row(&key, "probe-heal").expect("the row is deleted"));
        healing.note_death(&slot, "the subprocess closed again", None);

        assert!(workspace.heal_progress(&slot).is_none(), "the row stops saying restarting");
        let entry = workspace
            .list_live_threads(&key)
            .into_iter()
            .find(|entry| entry.slot == slot)
            .expect("the row entry is kept");
        assert_eq!(
            entry.status,
            forge_primitives::ThreadLiveness::Failed,
            "and the entry is repainted failed rather than left restarting",
        );
        assert_eq!(
            entry.diagnostic.as_deref(),
            Some("the subprocess closed again"),
            "with the death's own reason",
        );
    }

    /// **A heal's final failed attempt cannot repaint a fresh spawn that
    /// replaced the Restarting entry.** The transition names the spawn
    /// identity captured when the heal marked the entry Restarting; a spawn
    /// admitted over it has its own, so its status, diagnostic and
    /// superseded-tombstone record all stay untouched.
    #[tokio::test(start_paused = true)]
    async fn a_failed_heal_leaves_a_fresh_spawn_that_replaced_the_restarting_entry() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct ReplacingRestart {
            workspace: Weak<Workspace>,
            project_key: crate::ProjectKey,
            slot: SessionSlot,
            calls: AtomicUsize,
            replacement: Mutex<Option<(u64, u64)>>,
        }

        #[async_trait::async_trait]
        impl SeatRestart for ReplacingRestart {
            async fn restart(&self, _slot: &SessionSlot) -> Result<Option<String>, String> {
                let call = self.calls.fetch_add(1, Ordering::Relaxed) + 1;
                if call == 3
                    && let Some(workspace) = self.workspace.upgrade()
                {
                    // A failed tombstone for the fresh spawn to supersede, so
                    // the spawn carries a record of its own.
                    let tombstone_nonce = crate::threads::test_spawn_nonce();
                    let mut tombstone = thread_entry(&self.slot);
                    tombstone.spawn_nonce = tombstone_nonce;
                    tombstone.status = forge_primitives::ThreadLiveness::Failed;
                    tombstone.diagnostic = Some("the refused rollback's tombstone".to_owned());
                    workspace.insert_live_thread(&self.project_key, tombstone);
                    let fresh_nonce = crate::threads::test_spawn_nonce();
                    let mut fresh = thread_entry(&self.slot);
                    fresh.spawn_nonce = fresh_nonce;
                    fresh.status = forge_primitives::ThreadLiveness::Spawning;
                    fresh.diagnostic = None;
                    workspace
                        .insert_live_thread_if_label_absent(&self.project_key, fresh, None)
                        .expect("the fresh spawn supersedes the Restarting entry");
                    *self.replacement.lock().expect("replacement") =
                        Some((fresh_nonce, tombstone_nonce));
                }
                Err("the worktree could not be re-created".to_owned())
            }
        }

        let (workspace, slot) = seeded_thread();
        let key = workspace.project_key_for_name("forge").expect("the fixture project");
        let mut prior = thread_entry(&slot);
        prior.status = forge_primitives::ThreadLiveness::Failed;
        prior.diagnostic = Some("the earlier death".to_owned());
        workspace.insert_live_thread(&key, prior);

        let restart = Arc::new(ReplacingRestart {
            workspace: Arc::downgrade(&workspace),
            project_key: key.clone(),
            slot: slot.clone(),
            calls: AtomicUsize::new(0),
            replacement: Mutex::new(None),
        });
        let (notify, _notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart.clone(), notify);

        healing.note_death(&slot, "the subprocess closed", None);
        for wait in [5u64, 30, 120] {
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_secs(wait)).await;
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
        }

        assert_eq!(restart.calls.load(Ordering::Relaxed), 3, "all three attempts fired");
        let (fresh_nonce, tombstone_nonce) =
            restart.replacement.lock().expect("replacement").expect("the fresh spawn was admitted");
        let entries = workspace.list_live_threads(&key);
        assert_eq!(entries.len(), 1, "the fresh spawn stands alone");
        let entry = &entries[0];
        assert_eq!(entry.spawn_nonce, fresh_nonce);
        assert_eq!(
            entry.status,
            forge_primitives::ThreadLiveness::Spawning,
            "the failed heal leaves the fresh spawn's status alone",
        );
        assert_eq!(entry.diagnostic, None, "and carries no diagnostic onto it");
        let record = workspace.take_superseded_tombstones(&slot, fresh_nonce);
        assert_eq!(record.len(), 1, "the fresh spawn's own tombstone record survives");
        assert_eq!(record[0].spawn_nonce, tombstone_nonce);
        assert!(workspace.heal_progress(&slot).is_none(), "and the exhausted heal is over");
    }

    /// The row entry a death leaves: not live, so a heal may take the label.
    fn thread_entry(slot: &SessionSlot) -> crate::ThreadEntry {
        crate::ThreadEntry {
            label: slot.label().to_owned(),
            charter: "charter".to_owned(),
            slot: slot.clone(),
            session_id: None,
            spawn_nonce: crate::threads::test_spawn_nonce(),
            status: forge_primitives::ThreadLiveness::Failed,
            spawned_at: std::time::SystemTime::UNIX_EPOCH,
            spawned_by: SessionSlot::orchestrator(slot.org(), slot.project()),
            needs_tag: false,
            is_git_repo_at_spawn: false,
            cwd: None,
            diagnostic: None,
            kick: None,
        }
    }

    /// A seat with no durable row is not forge's to bring back: the death
    /// schedules nothing at all, before any timer could re-check.
    #[tokio::test(start_paused = true)]
    async fn an_ad_hoc_death_schedules_nothing() {
        let (workspace, _slot) = seeded_thread();
        let (restart, calls) = recorder(Ok(None));
        let (notify, notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);
        let ad_hoc = SessionSlot::thread("TestOrg", "forge", "no-row");

        healing.note_death(&ad_hoc, "the subprocess closed", None);

        assert!(workspace.heal_progress(&ad_hoc).is_none(), "nothing is scheduled");
        assert!(notices.lock().expect("notices").is_empty(), "and nobody is told");
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(60)).await;
        tokio::task::yield_now().await;
        assert!(calls.lock().expect("recorder").is_empty(), "no restart was ever attempted");
    }

    /// **A refused resume burns an attempt.** The seat does not stop at the
    /// first refusal: the next attempt is scheduled carrying the refusal's
    /// reason, and the budget still ends in the escalation. This is the
    /// repository-that-is-gone case.
    #[tokio::test(start_paused = true)]
    async fn a_refused_resume_burns_an_attempt_and_keeps_going() {
        let (workspace, slot) = seeded_thread();
        let (restart, calls) = recorder(Err("the worktree could not be re-created".to_owned()));
        let (notify, notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        healing.note_death(&slot, "the subprocess closed", None);
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(5)).await;
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        assert_eq!(calls.lock().expect("recorder").len(), 1, "the first attempt was made");
        let progress = workspace.heal_progress(&slot).expect("the second attempt is scheduled");
        assert_eq!(progress.attempt, 2, "the refusal counted as a death");

        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(120)).await;
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;

        assert_eq!(calls.lock().expect("recorder").len(), 3, "all three attempts were made");
        let notices = notices.lock().expect("notices");
        assert!(
            notices.iter().any(|(_, body)| body.contains("Left Failed after 3 restarts")),
            "the budget still escalates: {notices:?}",
        );
        assert!(
            notices.iter().any(|(_, body)| body.contains("the worktree could not be re-created")),
            "the refusal's own reason rides a notice: {notices:?}",
        );
    }

    /// **A heal attempt that fails before the seat comes back clears the
    /// seat's cached vault read approvals** and leaves every other seat's
    /// alone. The death itself keeps them while the attempt is pending; the
    /// failed attempt ends that claim, so a later same-label spawn cannot
    /// inherit them.
    #[tokio::test(start_paused = true)]
    async fn a_failed_heal_attempt_clears_cached_vault_approvals() {
        let (workspace, slot) = seeded_thread();
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let other = SessionSlot::orchestrator("TestOrg", "forge");
        session.test_seed_item_approval(&slot, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        assert!(session.test_has_seat_approvals(&slot), "precondition: the seat is cached");
        let (restart, _calls) = recorder(Err("the worktree could not be re-created".to_owned()));
        let (notify, _notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        healing.note_death(&slot, "the subprocess closed", None);
        assert!(
            session.test_has_seat_approvals(&slot),
            "premise: the death keeps the seat's cached approvals while the heal is pending",
        );
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(5)).await;
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;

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

    /// **A heal attempt that comes back leaves the seat's cached approvals
    /// alone.** A successful resume continues the same seat, which keeps
    /// its approvals until a lock or despawn.
    #[tokio::test(start_paused = true)]
    async fn a_successful_heal_attempt_keeps_cached_vault_approvals() {
        let (workspace, slot) = seeded_thread();
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        session.test_seed_item_approval(&slot, "item-1", Some("password"), "rev-1");
        let (restart, calls) = recorder(Ok(Some("session-healed".to_owned())));
        let (notify, _notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        healing.note_death(&slot, "the subprocess closed", None);
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(5)).await;
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;

        assert_eq!(
            calls.lock().expect("recorder").as_slice(),
            std::slice::from_ref(&slot),
            "the scheduled heal attempt ran on the dead seat",
        );
        assert!(session.test_has_seat_approvals(&slot), "a healed seat keeps its cached approvals");
        assert!(
            session.test_has_item_approval(&slot, "item-1", Some("password")),
            "including the item entry it holds",
        );
    }

    /// **A death the supervisor will not heal clears the seat's cached vault
    /// read approvals** and leaves every other seat's alone. With no heal
    /// coming, nothing would ever resume the seat to inherit them.
    #[tokio::test(start_paused = true)]
    async fn an_ineligible_death_clears_cached_vault_approvals() {
        let (workspace, _slot) = seeded_thread();
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let ad_hoc = SessionSlot::thread("TestOrg", "forge", "no-row");
        let other = SessionSlot::orchestrator("TestOrg", "forge");
        session.test_seed_item_approval(&ad_hoc, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        assert!(session.test_has_seat_approvals(&ad_hoc), "precondition: the seat is cached");
        let (restart, calls) = recorder(Ok(None));
        let (notify, notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);
        let owner = workspace.mint_session_teardown(&ad_hoc).expect("a task's teardown");

        healing.note_death(&ad_hoc, "the subprocess closed", Some(&owner));

        assert!(
            !session.test_has_seat_approvals(&ad_hoc),
            "the ineligible death clears the seat's cached approvals",
        );
        assert!(
            !session.test_has_item_approval(&ad_hoc, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its cached approvals");
        assert!(workspace.heal_progress(&ad_hoc).is_none(), "nothing is scheduled");
        assert!(notices.lock().expect("notices").is_empty(), "and nobody is told");
        assert!(calls.lock().expect("recorder").is_empty(), "no restart was ever attempted");
    }

    /// **A death on a seat whose project has left forge.toml clears the
    /// seat's cached vault approvals.** No heal can resolve where to bring
    /// it back, so nothing will ever resume the seat to inherit them.
    #[tokio::test(start_paused = true)]
    async fn a_death_for_a_departed_project_clears_cached_vault_approvals() {
        let (workspace, _slot) = seeded_thread();
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let departed_thread = SessionSlot::thread("TestOrg", "departed", "probe-heal");
        let departed_orchestrator = SessionSlot::orchestrator("TestOrg", "departed");
        let kept = SessionSlot::orchestrator("TestOrg", "forge");
        session.test_seed_item_approval(&departed_thread, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&departed_orchestrator, "item-2", None, "rev-2");
        session.test_seed_item_approval(&kept, "item-3", Some("password"), "rev-3");
        assert!(session.test_has_seat_approvals(&departed_thread), "precondition: cached");
        let (restart, calls) = recorder(Ok(None));
        let (notify, notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        let departed_thread_owner =
            workspace.mint_session_teardown(&departed_thread).expect("a task's teardown");
        let departed_orchestrator_owner =
            workspace.mint_session_teardown(&departed_orchestrator).expect("a task's teardown");
        healing.note_death(&departed_thread, "the subprocess closed", Some(&departed_thread_owner));
        healing.note_death(
            &departed_orchestrator,
            "the subprocess closed",
            Some(&departed_orchestrator_owner),
        );

        assert!(
            !session.test_has_seat_approvals(&departed_thread),
            "a death whose project left the config clears the thread seat's cached approvals",
        );
        assert!(
            !session.test_has_item_approval(&departed_thread, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(
            !session.test_has_seat_approvals(&departed_orchestrator),
            "and the departed orchestrator seat's cached approvals",
        );
        assert!(
            session.test_has_seat_approvals(&kept),
            "a configured project's seat keeps its cache",
        );
        assert!(workspace.heal_progress(&departed_thread).is_none(), "nothing is scheduled");
        assert!(notices.lock().expect("notices").is_empty(), "and nobody is told");
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(60)).await;
        tokio::task::yield_now().await;
        assert!(calls.lock().expect("recorder").is_empty(), "no restart was ever attempted");
    }

    /// **A stale death from a superseded task cannot clear a live
    /// successor's cached vault approvals.** The death carries the dying
    /// task's teardown identity; once a successor owns the slot the old
    /// identity is no longer current, so the ineligible arm leaves the
    /// successor's cache alone.
    #[tokio::test(start_paused = true)]
    async fn a_stale_death_keeps_a_live_successors_cached_vault_approvals() {
        let (workspace, _slot) = seeded_thread();
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let ad_hoc = SessionSlot::thread("TestOrg", "forge", "no-row");
        session.test_seed_item_approval(&ad_hoc, "item-1", Some("password"), "rev-1");
        assert!(session.test_has_seat_approvals(&ad_hoc), "precondition: the seat is cached");
        let old_owner = workspace.mint_session_teardown(&ad_hoc).expect("the old task's teardown");
        // The old task released the slot and a live successor registered:
        // a new teardown identity in the map and a routable command sender.
        let _successor_owner =
            workspace.mint_session_teardown(&ad_hoc).expect("the successor's teardown");
        let (commands, _commands_rx) = tokio::sync::mpsc::unbounded_channel();
        workspace.command_senders.lock().insert(ad_hoc.clone(), commands);
        let (restart, calls) = recorder(Ok(None));
        let (notify, notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        healing.note_death(&ad_hoc, "the stale subprocess closed", Some(&old_owner));

        assert!(
            session.test_has_seat_approvals(&ad_hoc),
            "the live successor keeps its cached approvals against the stale death",
        );
        assert!(
            session.test_has_item_approval(&ad_hoc, "item-1", Some("password")),
            "including the item entry it holds",
        );
        assert!(calls.lock().expect("recorder").is_empty(), "the stale death restarts nothing");
        assert!(notices.lock().expect("notices").is_empty(), "and tells nobody");
    }

    /// **A stale death for a departed project cannot clear a live
    /// successor's cached vault approvals either.** The departed-project
    /// arm clears only when the dying task still owns the slot.
    #[tokio::test(start_paused = true)]
    async fn a_stale_departed_death_keeps_a_live_successors_cached_vault_approvals() {
        let (workspace, _slot) = seeded_thread();
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let departed = SessionSlot::thread("TestOrg", "departed", "probe-heal");
        session.test_seed_item_approval(&departed, "item-1", Some("password"), "rev-1");
        assert!(session.test_has_seat_approvals(&departed), "precondition: the seat is cached");
        let old_owner =
            workspace.mint_session_teardown(&departed).expect("the old task's teardown");
        let _successor_owner =
            workspace.mint_session_teardown(&departed).expect("the successor's teardown");
        let (commands, _commands_rx) = tokio::sync::mpsc::unbounded_channel();
        workspace.command_senders.lock().insert(departed.clone(), commands);
        let (restart, calls) = recorder(Ok(None));
        let (notify, notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        healing.note_death(&departed, "the stale subprocess closed", Some(&old_owner));

        assert!(
            session.test_has_seat_approvals(&departed),
            "the live successor keeps its cached approvals against the stale departed death",
        );
        assert!(
            session.test_has_item_approval(&departed, "item-1", Some("password")),
            "including the item entry it holds",
        );
        assert!(calls.lock().expect("recorder").is_empty(), "the stale death restarts nothing");
        assert!(notices.lock().expect("notices").is_empty(), "and tells nobody");
    }

    /// **A stopped seat's death clears nothing, even when its project has
    /// left the config.** The stop flag is checked before the departed
    /// project path.
    #[tokio::test(start_paused = true)]
    async fn a_stopped_departed_seats_death_keeps_cached_vault_approvals() {
        let (workspace, _slot) = seeded_thread();
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let departed = SessionSlot::thread("TestOrg", "departed", "probe-heal");
        session.test_seed_item_approval(&departed, "item-1", Some("password"), "rev-1");
        assert!(session.test_has_seat_approvals(&departed), "precondition: the seat is cached");
        let owner = workspace.mint_session_teardown(&departed).expect("a task's teardown");
        let (restart, calls) = recorder(Ok(None));
        let (notify, notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        healing.note_stopped(&departed);
        healing.note_death(&departed, "the subprocess closed", Some(&owner));

        assert!(
            session.test_has_seat_approvals(&departed),
            "a stopped seat's death never clears its cached approvals",
        );
        assert!(
            session.test_has_item_approval(&departed, "item-1", Some("password")),
            "including the item entry it holds",
        );
        assert!(calls.lock().expect("recorder").is_empty(), "nothing is restarted");
        assert!(notices.lock().expect("notices").is_empty(), "and nobody is told");
    }

    /// **A death that spends the last of the heal budget clears the seat's
    /// cached vault read approvals.** Every earlier attempt was scheduled
    /// and kept them; once the seat is left failed with no heal coming, the
    /// cache goes with the seat.
    #[tokio::test(start_paused = true)]
    async fn an_exhausted_heal_budget_clears_cached_vault_approvals() {
        let (workspace, slot) = seeded_thread();
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        let other = SessionSlot::orchestrator("TestOrg", "forge");
        session.test_seed_item_approval(&slot, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        assert!(session.test_has_seat_approvals(&slot), "precondition: the seat is cached");
        let (restart, _calls) = recorder(Ok(Some("session-healed".to_owned())));
        let (notify, _notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);
        let owner = workspace.mint_session_teardown(&slot).expect("a task's teardown");

        for attempt in 1..=3 {
            healing.note_death(&slot, "the subprocess closed", Some(&owner));
            tokio::task::yield_now().await;
            let wait = match attempt {
                1 => 5,
                2 => 30,
                _ => 120,
            };
            tokio::time::advance(Duration::from_secs(wait)).await;
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
            assert!(
                session.test_has_seat_approvals(&slot),
                "the heal still coming keeps the seat's cached approvals (attempt {attempt})",
            );
        }

        healing.note_death(&slot, "the subprocess closed again", Some(&owner));

        assert!(
            !session.test_has_seat_approvals(&slot),
            "the spent budget leaves no heal coming, so the cached approvals clear",
        );
        assert!(
            !session.test_has_item_approval(&slot, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its cached approvals");
    }

    /// **A refused heal resume keeps the slot's entry.** The heal runs
    /// through its own `fire` path with the workspace's production restart:
    /// the resume is refused at the project cap before any entry is
    /// admitted, and the thread's entry is not cleared - it stays for the
    /// slot carrying the `Restarting` state the heal marked, its diagnostic
    /// and its session id. That is the no-pre-clear invariant: the heal must not
    /// pre-clear the entry before its spawn, so a refusal leaves the slot's
    /// entry in place.
    #[tokio::test(start_paused = true)]
    async fn a_refused_heal_resume_keeps_the_entry_for_the_slot() {
        let (workspace, slot) = seeded_thread();
        let project_key = {
            workspace
                .list_projects()
                .into_iter()
                .find(|view| view.name == "forge")
                .expect("the seeded project")
                .key
        };
        for n in 0..crate::config::DEFAULT_MAX_THREADS_PER_PROJECT {
            let other = SessionSlot::thread("TestOrg", "forge", format!("other-{n}"));
            let mut entry = thread_entry(&other);
            entry.status = forge_primitives::ThreadLiveness::Running;
            workspace.insert_live_thread(&project_key, entry);
        }
        let mut failed = thread_entry(&slot);
        failed.status = forge_primitives::ThreadLiveness::Failed;
        failed.diagnostic = Some("earlier heal attempt failed".to_owned());
        failed.session_id = Some(forge_primitives::SessionId::new("probe-heal-test-id"));
        workspace.insert_live_thread(&project_key, failed);

        let (notify, notices) = notifier();
        let restart = Arc::new(WorkspaceRestart { workspace: Arc::downgrade(&workspace) });
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);

        healing.note_death(&slot, "the subprocess closed", None);
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(5)).await;
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;

        let notices = notices.lock().expect("notices");
        let (from, body) = notices.first().expect("the refused attempt reaches the orchestrator");
        assert_eq!(from, &slot, "the dying thread is the sender the envelope names");
        assert!(body.contains("Restart failed, attempt 1 of 3"), "the refused attempt: {body}");
        assert!(body.contains("thread limit reached"), "refused at the project cap: {body}");

        let entries = workspace.list_live_threads(&project_key);
        let entry = entries
            .iter()
            .find(|entry| entry.slot == slot)
            .expect("the entry remains after the refused heal");
        assert_eq!(
            entry.status,
            forge_primitives::ThreadLiveness::Restarting,
            "the heal marked the entry restarting between attempts",
        );
        assert_eq!(entry.diagnostic.as_deref(), Some("earlier heal attempt failed"));
        assert_eq!(
            entry.session_id.as_ref().map(forge_primitives::SessionId::as_str),
            Some("probe-heal-test-id"),
            "with its session id unchanged",
        );
    }

    /// **A stale death cannot clear a live successor's cached approvals even
    /// when it spends the last of the heal budget.** The exhausted-budget
    /// clear is fenced on the dying task still owning the slot, so the old
    /// owner's death leaves the successor's cache alone.
    #[tokio::test(start_paused = true)]
    async fn a_stale_exhausted_budget_death_keeps_cached_vault_approvals() {
        let (workspace, slot) = seeded_thread();
        let session = crate::vault_host::test_unlocked_vault_session().expect("a session");
        workspace.test_install_vault_session(Arc::clone(&session));
        session.test_seed_item_approval(&slot, "item-1", Some("password"), "rev-1");
        assert!(session.test_has_seat_approvals(&slot), "precondition: the seat is cached");
        let (restart, _calls) = recorder(Ok(Some("session-healed".to_owned())));
        let (notify, _notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);
        let old_owner = workspace.mint_session_teardown(&slot).expect("the old task's teardown");

        for attempt in 1..=3 {
            healing.note_death(&slot, "the subprocess closed", Some(&old_owner));
            tokio::task::yield_now().await;
            let wait = match attempt {
                1 => 5,
                2 => 30,
                _ => 120,
            };
            tokio::time::advance(Duration::from_secs(wait)).await;
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
        }
        // A live successor owns the slot now, with a fresh teardown identity
        // and a routable command sender.
        let _successor_owner =
            workspace.mint_session_teardown(&slot).expect("the successor's teardown");
        let (commands, _commands_rx) = tokio::sync::mpsc::unbounded_channel();
        workspace.command_senders.lock().insert(slot.clone(), commands);

        healing.note_death(&slot, "the stale subprocess closed", Some(&old_owner));

        assert!(
            session.test_has_seat_approvals(&slot),
            "the stale exhausted-budget death leaves the successor's cached approvals",
        );
        assert!(
            session.test_has_item_approval(&slot, "item-1", Some("password")),
            "including the item entry it holds",
        );
    }

    /// An orchestrator has no orchestrator above it: its death is drawn on the project row
    /// and is nobody's peer message.
    #[tokio::test(start_paused = true)]
    async fn a_orchestrator_death_tells_no_one() {
        let (workspace, _thread) = seeded_thread();
        let (restart, calls) = recorder(Ok(None));
        let (notify, notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");

        healing.note_death(&orchestrator, "the subprocess closed", None);
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(5)).await;
        tokio::task::yield_now().await;

        assert_eq!(calls.lock().expect("recorder").len(), 1, "the orchestrator still restarts");
        assert!(notices.lock().expect("notices").is_empty(), "no peer message for an orchestrator");
    }

    /// **A close that lands after the attempt was scheduled still stops
    /// it.** The close bumps the generation, but an attempt already past
    /// that check reads the row: a closed orchestrator is the reader's stop, not a
    /// crash, and the heal must not bring the project back.
    #[tokio::test(start_paused = true)]
    async fn a_closed_orchestrator_is_not_healed() {
        let (workspace, _thread) = seeded_thread();
        let (restart, calls) = recorder(Ok(None));
        let (notify, notices) = notifier();
        let healing = Healing::new(Arc::downgrade(&workspace), restart, notify);
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.record_session_id(
            orchestrator.org(),
            orchestrator.project(),
            orchestrator.label(),
            "orchestrator-id",
        );
        workspace.record_seat_state(&orchestrator, crate::store::sessions::SeatState::Idle);

        healing.note_death(&orchestrator, "the subprocess closed", None);
        tokio::task::yield_now().await;
        // The close lands after the attempt was armed and past its own
        // checks, which is the window the generation check cannot cover.
        workspace.record_seat_state(&orchestrator, crate::store::sessions::SeatState::Closed);
        tokio::time::advance(Duration::from_secs(60)).await;
        tokio::task::yield_now().await;

        assert!(calls.lock().expect("recorder").is_empty(), "the close owns the seat");
        assert!(workspace.heal_progress(&orchestrator).is_none(), "and the mark goes with it");
        assert!(notices.lock().expect("notices").is_empty(), "a close is not news");
    }

    /// **A close is the stop, not a failed attempt.** The restart reads the
    /// row again because the close can land after the attempt was armed, so
    /// a closed orchestrator ends the attempt instead of burning the budget on a
    /// seat the reader took down.
    #[tokio::test]
    async fn the_heal_restart_of_a_closed_seat_reports_the_stop() {
        let (workspace, _thread) = seeded_thread();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.record_session_id(
            orchestrator.org(),
            orchestrator.project(),
            orchestrator.label(),
            "orchestrator-id",
        );
        workspace.record_seat_state(&orchestrator, crate::store::sessions::SeatState::Closed);
        let restart = WorkspaceRestart { workspace: Arc::downgrade(&workspace) };
        let mut updates = workspace.subscribe_mirror();

        let outcome = restart.restart(&orchestrator).await;

        assert!(
            matches!(outcome, Ok(None)),
            "the close ends the attempt without a failure: {outcome:?}",
        );
        let mut spawning = Vec::new();
        while let Ok(frame) = updates.try_recv() {
            if let crate::protocol::SessionUpdate::Spawning { key } =
                std::sync::Arc::unwrap_or_clone(frame.update)
            {
                spawning.push(key);
            }
        }
        assert!(spawning.is_empty(), "a closed seat's heal spawns nothing: {spawning:?}");
        assert!(
            workspace.domain_session_for(&orchestrator).is_none(),
            "and registers no domain for the closed seat",
        );
    }

    /// The notice is a peer message to the project, sent as the thread, so
    /// the orchestrator reads it in its own chat and can answer it back.
    #[test]
    fn the_notice_is_a_peer_message_to_the_projects_orchestrator() {
        let thread = SessionSlot::thread("TestOrg", "forge", "probe-heal");
        let command = orchestrator_notice(&thread, "the body".to_owned());
        let Command::DeliverPeerPrompt { caller, target_project, wrapped, .. } = command else {
            panic!("a thread notice must travel the peer path");
        };
        assert_eq!(caller, thread, "the dying thread is the sender");
        assert_eq!(target_project, "forge", "the project's own agent is the target");
        assert_eq!(wrapped.kind, WrappedKind::Message);
        assert_eq!(wrapped.sender_name, "forge/probe-heal");
        assert_eq!(wrapped.sender_org, "TestOrg");
        assert_eq!(wrapped.body, "the body");
    }
}
