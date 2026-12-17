//! The per-seat terminals: the registry, the hand-off that parks on the
//! person, and the idle clock.
//!
//! **The terminal belongs to the seat, not the occupant.** It is keyed by the
//! slot and created lazily on first use; `/new`, `/resume` and a handoff
//! leave the PTY, its shell and its scrollback exactly where they were. It
//! lives as long as the seat: a release ends the seat and its terminal, and
//! an explicit close, the shell exiting or forge exiting also ends it.
//!
//! **No approval gate.** Bash through the CLI already reaches the shell here,
//! so the terminal adds no capability a session does not have. The one thing
//! that is gated is the person's own input, through the hand-off or through
//! their own take-control of the raised surface.
//!
//! **Lock order: `terminal_handoffs` before `terminals`.** Every path that
//! needs both takes them in that order, so a claim, an answer, a typed byte
//! and the idle sweep can never deadlock against each other. `terminals`
//! precedes `terminal_close_epochs` and the `terminal_gates` map lock. The
//! `terminal_gates` map lock is dropped before awaiting the seat gate's async
//! mutex, so no map lock is held across that await; a held action gate may
//! take the short `terminal_handoffs`, `terminals` and
//! `terminal_close_epochs` map locks while it is held. A path that needed
//! the other order has to drop one guard before taking the other.

use std::collections::HashMap;
use std::io::Read;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use forge_primitives::SessionSlot;
use forge_primitives::browser::HandOffEnding;
use forge_primitives::terminal::{
    TerminalExit, TerminalHandOff, TerminalHandOffAnswer, TerminalSource, TerminalState,
    TerminalSummary,
};
use parking_lot::Mutex;
use rustix::process::{Pid, Signal, kill_process, kill_process_group};
use tokio::sync::oneshot;

use crate::protocol::SessionUpdate;
use crate::workspace::Workspace;

/// One chunk of a terminal's output, re-exported so a server half can name
/// the type its stream carries without depending on the crate directly.
pub use forge_terminal::OutputChunk;

/// Terminal hand-offs parked for the person, plus how many resolutions per
/// seat are between removing a park and finishing its clear and wake.
///
/// **Both live under the one `terminal_handoffs` mutex** so `terminal_held`
/// sees no gap between a park leaving and its clear finishing, and
/// `register_terminal_hand_off` and `close_terminal` decide on the same
/// locked state.
#[derive(Default)]
pub(crate) struct TerminalHandOffs {
    parked: HashMap<uuid::Uuid, crate::workspace::ParkedTerminalHandOff>,
    clearing: HashMap<SessionSlot, usize>,
}

impl TerminalHandOffs {
    pub(crate) fn iter(
        &self,
    ) -> impl Iterator<Item = (&uuid::Uuid, &crate::workspace::ParkedTerminalHandOff)> {
        self.parked.iter()
    }

    pub(crate) fn get(&self, id: &uuid::Uuid) -> Option<&crate::workspace::ParkedTerminalHandOff> {
        self.parked.get(id)
    }

    pub(crate) fn insert(&mut self, id: uuid::Uuid, park: crate::workspace::ParkedTerminalHandOff) {
        self.parked.insert(id, park);
    }

    pub(crate) fn remove(
        &mut self,
        id: &uuid::Uuid,
    ) -> Option<crate::workspace::ParkedTerminalHandOff> {
        self.parked.remove(id)
    }

    /// Whether the seat has a park or a resolution still clearing.
    pub(crate) fn is_held(&self, slot: &SessionSlot) -> bool {
        self.clearing.get(slot).is_some_and(|count| *count > 0)
            || self.parked.values().any(|park| &park.owner == slot)
    }

    fn begin_clearing(&mut self, slot: &SessionSlot) {
        *self.clearing.entry(slot.clone()).or_insert(0) += 1;
    }

    fn end_clearing(&mut self, slot: &SessionSlot) {
        if let Some(count) = self.clearing.get_mut(slot) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.clearing.remove(slot);
            }
        }
    }
}

/// What `insert_spawned_terminal` resolved to for a freshly spawned terminal.
enum SpawnInsert {
    /// The spawned terminal joined the registry.
    Inserted(Arc<TerminalEntry>),
    /// A live entry appeared while the spawn ran: it won, and the spawned
    /// terminal was closed and dropped.
    Existing(Arc<TerminalEntry>),
    /// A close landed while the spawn ran: the spawned terminal was closed
    /// and dropped instead of joining the released seat.
    Closed,
}

/// The per-seat close epoch and in-flight spawn count. The slot's entry
/// exists only while a spawn is in flight: a close that lands during a spawn
/// bumps `epoch`, and the last spawn to leave removes the entry.
#[derive(Default)]
pub(crate) struct TerminalCloseEpoch {
    epoch: u64,
    spawns: usize,
}

/// A spawn in flight for one seat. It carries the close epoch captured when
/// it started and decrements the seat's spawn count when dropped, removing
/// the slot's close-epoch entry once no spawn remains.
struct TerminalSpawnTicket<'a> {
    epochs: &'a Mutex<HashMap<SessionSlot, TerminalCloseEpoch>>,
    slot: SessionSlot,
    epoch: u64,
}

impl TerminalSpawnTicket<'_> {
    fn epoch(&self) -> u64 {
        self.epoch
    }
}

impl Drop for TerminalSpawnTicket<'_> {
    fn drop(&mut self) {
        let mut epochs = self.epochs.lock();
        if let Some(state) = epochs.get_mut(&self.slot) {
            state.spawns = state.spawns.saturating_sub(1);
            if state.spawns == 0 {
                epochs.remove(&self.slot);
            }
        }
    }
}

/// What a spawn found before creating its terminal: the live terminal
/// already registered for the seat, or the in-flight spawn ticket carrying
/// the close epoch the spawn must match.
enum SpawnStart<'a> {
    Existing(Arc<TerminalEntry>),
    Starting(TerminalSpawnTicket<'a>),
}

/// A held seat terminal action gate. Dropping it releases the seat's async
/// mutex and then prunes the gate map's entry when no waiter or other holder
/// keeps the gate's Arc.
pub(crate) struct TerminalActionGate {
    slot: SessionSlot,
    gates: Arc<Mutex<HashMap<SessionSlot, Arc<tokio::sync::Mutex<()>>>>>,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Drop for TerminalActionGate {
    fn drop(&mut self) {
        // **Release the mutex before pruning**: with the guard's own Arc
        // gone, a strong count above one means another holder or waiter still
        // holds the Arc.
        drop(self.guard.take());
        let mut gates = self.gates.lock();
        if gates.get(&self.slot).is_some_and(|gate| Arc::strong_count(gate) == 1) {
            gates.remove(&self.slot);
        }
    }
}

/// The size a terminal opens at before a client's attach resizes it.
pub(crate) const DEFAULT_COLS: u16 = 120;
pub(crate) const DEFAULT_ROWS: u16 = 30;

/// How often the idle clock looks at the registry.
const CLOCK_TICK: Duration = Duration::from_secs(30);

/// How long one `sudo -K` candidate may run before it is killed and reported.
/// A killed child gets [`SUDO_CLEAR_KILL_GRACE`] more to be reaped, so one
/// candidate's clear is bounded at about 2.25 s.
const SUDO_CLEAR_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a killed `sudo -K` child is given to be reaped before the clear
/// returns and a detached thread finishes the wait.
const SUDO_CLEAR_KILL_GRACE: Duration = Duration::from_millis(250);

/// The most stderr captured from one `sudo -K` clear; the rest is drained and
/// dropped, with a truncation marker appended.
const SUDO_CLEAR_STDERR_MAX: usize = 8 * 1024;

/// One seat's terminal, as the registry holds it.
pub struct TerminalEntry {
    /// The id the binary frames carry.
    pub id: u16,
    pub terminal: Arc<forge_terminal::Terminal>,
    /// The seat's spawn `PATH`: the `sudo` the clear runs comes from its
    /// absolute executable entries only. The full spawn environment is not
    /// kept here because it carries account and provider tokens.
    seat_path: Option<String>,
    /// When an agent call or a viewer last touched it, for the idle clock.
    pub last_used: Mutex<Instant>,
    /// How many clients are attached.
    pub attached: AtomicUsize,
    /// The connection holding the person's control, or 0 for the agent.
    /// **One at a time**, like the browser's controller: another client can
    /// take it over, and the holder always hears it lost the role.
    controller: AtomicU64,
    /// The holder every attached viewer follows, so a bar can say who has it.
    control: tokio::sync::watch::Sender<Option<u64>>,
    /// Serializes a terminal's hand-off clear with its close teardown, so a
    /// close waits for an in-flight clear.
    clear_gate: Mutex<()>,
}

impl TerminalEntry {
    fn touch(&self) {
        *self.last_used.lock() = Instant::now();
    }

    /// The person's connection holding the terminal, when one does.
    pub fn controller(&self) -> Option<u64> {
        match self.controller.load(Ordering::Relaxed) {
            0 => None,
            id => Some(id),
        }
    }

    /// Give one connection the person's control, telling every attached
    /// viewer who holds it. A take always lands: like the browser's role, a
    /// second client taking over is how the first one loses it.
    pub fn take_control(&self, viewer: u64) {
        if viewer == 0 {
            return;
        }
        self.controller.store(viewer, Ordering::Relaxed);
        self.touch();
        let _ = self.control.send(Some(viewer));
    }

    /// Give the person's control back to the agent whatever connection holds
    /// it, which is what the end of a hand-off owes: the ask parked the
    /// keyboard, and the ending takes it back.
    pub fn clear_control(&self) {
        if self.controller.swap(0, Ordering::Relaxed) != 0 {
            self.touch();
            let _ = self.control.send(None);
        }
    }

    /// Give control back when its holder releases it; another connection's
    /// release is not this one's to take.
    pub fn release_control(&self, viewer: u64) -> bool {
        if self.controller() != Some(viewer) {
            return false;
        }
        self.controller.store(0, Ordering::Relaxed);
        self.touch();
        let _ = self.control.send(None);
        true
    }

    /// Follow the controller: the latest holder, and every change.
    pub fn control_stream(&self) -> tokio::sync::watch::Receiver<Option<u64>> {
        self.control.subscribe()
    }

    fn idle_for(&self) -> Duration {
        self.last_used.lock().elapsed()
    }

    /// The summary the strip and the session record draw.
    pub fn summary(&self, slot: &SessionSlot, held: bool) -> TerminalSummary {
        TerminalSummary {
            id: self.id,
            seat: slot.clone(),
            shell: self.terminal.shell().to_owned(),
            cwd: self.terminal.cwd().display().to_string(),
            cols: self.terminal.cols(),
            rows: self.terminal.rows(),
            alive: self.terminal.is_alive(),
            state: wire_state(&self.terminal.state()),
            title: self.terminal.title(),
            held,
        }
    }
}

/// The wire state, from the crate's own.
pub(crate) fn wire_state(state: &forge_terminal::State) -> TerminalState {
    TerminalState {
        running: state.running,
        exit: state.exit.map(|exit| TerminalExit { code: exit.code, signal: exit.signal }),
        source: match state.source {
            forge_terminal::Source::Exact => TerminalSource::Exact,
            forge_terminal::Source::Heuristic => TerminalSource::Heuristic,
        },
    }
}

impl Workspace {
    /// The seat's terminal, spawned on first use.
    ///
    /// **One per seat, and the slot is the key.** A `/new` or `/resume`
    /// swapping the occupant never reaches here, which is what makes the PTY
    /// outlive it. A close that lands while a spawn runs refuses that spawn
    /// with "the terminal was closed while it was starting"; a later open
    /// starts a fresh terminal.
    pub(crate) fn terminal_for(
        self: &Arc<Self>,
        slot: &SessionSlot,
    ) -> Result<Arc<TerminalEntry>, String> {
        self.spawn_terminal_at(slot, None)
    }

    /// The seat's terminal, spawned in `cwd` the first time; an existing
    /// terminal is returned as it is.
    ///
    /// **A shell that exited without a close is replaced**, so the seat's
    /// next open starts a fresh shell rather than handing back a dead PTY.
    /// A close that lands while a spawn runs refuses that spawn with "the
    /// terminal was closed while it was starting"; a later open starts a
    /// fresh terminal.
    pub(crate) fn spawn_terminal_at(
        self: &Arc<Self>,
        slot: &SessionSlot,
        cwd: Option<PathBuf>,
    ) -> Result<Arc<TerminalEntry>, String> {
        let ticket = match self.terminal_spawn_start(slot) {
            SpawnStart::Existing(entry) => return Ok(entry),
            SpawnStart::Starting(ticket) => ticket,
        };
        let epoch = ticket.epoch();
        // **The spawn runs outside the `terminals` lock**: creating the
        // terminal and its shell shim waits on the filesystem, and holding
        // the map across it would stall every seat's terminal lookups.
        let spawned = self.spawn_terminal(slot, cwd)?;
        self.finish_terminal_spawn(slot, spawned, epoch)
    }

    /// The live terminal already registered for `slot`, or an in-flight
    /// spawn ticket carrying the close epoch a new spawn must still match
    /// when its insert runs. The look and the capture happen under the
    /// `terminals` lock, so a close cannot bump the epoch between them.
    fn terminal_spawn_start(&self, slot: &SessionSlot) -> SpawnStart<'_> {
        let terminals = self.terminals.lock();
        if let Some(entry) = terminals.get(slot).cloned()
            && entry.terminal.is_alive()
        {
            entry.touch();
            return SpawnStart::Existing(entry);
        }
        let epoch = {
            let mut epochs = self.terminal_close_epochs.lock();
            let state = epochs.entry(slot.clone()).or_default();
            state.spawns += 1;
            state.epoch
        };
        SpawnStart::Starting(TerminalSpawnTicket {
            epochs: &self.terminal_close_epochs,
            slot: slot.clone(),
            epoch,
        })
    }

    /// The post-spawn continuation: insert the terminal, refuse it when a
    /// close landed since the epoch capture, start its watchers and announce
    /// the open while it is still the registered entry.
    fn finish_terminal_spawn(
        self: &Arc<Self>,
        slot: &SessionSlot,
        spawned: Arc<TerminalEntry>,
        epoch: u64,
    ) -> Result<Arc<TerminalEntry>, String> {
        let entry = match self.insert_spawned_terminal(slot, spawned, epoch) {
            SpawnInsert::Inserted(entry) => entry,
            SpawnInsert::Existing(existing) => {
                existing.touch();
                return Ok(existing);
            }
            SpawnInsert::Closed => {
                return Err("the terminal was closed while it was starting".to_owned());
            }
        };
        self.ensure_terminal_clock();
        self.watch_terminal_exit(slot, &entry);
        self.watch_terminal_state(slot, &entry);
        self.announce_inserted_terminal(slot, &entry);
        Ok(entry)
    }

    /// Insert a just-spawned terminal under the `terminals` lock, re-checking
    /// what appeared while the spawn ran and that no close landed since the
    /// epoch was captured. **A close or a live entry wins**: the spawned
    /// terminal is closed and dropped outside the lock, and the live entry
    /// is returned or the close refuses the spawn. A replaced dead entry is
    /// removed and closed after the lock drops. The watchers and announce
    /// belong to the inserted entry only.
    fn insert_spawned_terminal(
        &self,
        slot: &SessionSlot,
        spawned: Arc<TerminalEntry>,
        epoch: u64,
    ) -> SpawnInsert {
        let (existing, dead) = {
            let mut terminals = self.terminals.lock();
            let current_epoch =
                self.terminal_close_epochs.lock().get(slot).map_or(0, |state| state.epoch);
            if current_epoch != epoch {
                drop(terminals);
                spawned.terminal.close();
                drop(spawned);
                return SpawnInsert::Closed;
            }
            match terminals.get(slot).cloned() {
                Some(existing) if existing.terminal.is_alive() => (Some(existing), None),
                _ => {
                    let dead = terminals.insert(slot.clone(), Arc::clone(&spawned));
                    (None, dead)
                }
            }
        };
        if let Some(dead) = dead {
            dead.terminal.close();
        }
        match existing {
            Some(existing) => {
                // **The spawned terminal lost the race**: close it and let it
                // drop so its read loop joins, then hand back the live entry.
                spawned.terminal.close();
                drop(spawned);
                SpawnInsert::Existing(existing)
            }
            None => SpawnInsert::Inserted(spawned),
        }
    }

    /// Announce an inserted terminal as open under the `terminals` lock and
    /// only while `entry` is still the registered one for `slot`, so a close
    /// or replacement that won the race cannot be overwritten by a stale open.
    fn announce_inserted_terminal(&self, slot: &SessionSlot, entry: &Arc<TerminalEntry>) {
        let terminals = self.terminals.lock();
        if terminals.get(slot).is_some_and(|current| Arc::ptr_eq(current, entry)) {
            self.announce_terminal(slot, Some(entry.summary(slot, false)));
        }
    }

    /// The seat's terminal, spawned on first use. **The person's door**: a
    /// view can open one on a seat no agent has touched.
    ///
    /// **The door follows the seat read.** A declared seat answers a read
    /// before anything starts in it (its directory resolves from the
    /// declaration), so its door opens and the terminal it starts appears in
    /// the record. A seat with no working tree - a thread never spawned, or a
    /// slot naming no project - has its read refused, and the door refuses
    /// with the same sentence rather than starting a shell nobody can draw.
    /// A close that lands while its spawn runs refuses that open with "the
    /// terminal was closed while it was starting"; a later open starts a
    /// fresh terminal.
    pub fn open_terminal(
        self: &Arc<Self>,
        slot: &SessionSlot,
    ) -> Result<Arc<TerminalEntry>, String> {
        if self.cwd_for_session(slot).is_none() {
            // **The seat read's own sentence**: a door that refused with
            // different words would be a second answer to one fact.
            return Err(format!("forge holds no session for {}", slot.display()));
        }
        self.terminal_for(slot)
    }

    /// A fresh terminal for `terminal__run`, not registered: the command's
    /// own terminal, closed when the call returns.
    pub(crate) fn spawn_terminal_for_run(
        &self,
        slot: &SessionSlot,
        cwd: Option<PathBuf>,
    ) -> Result<Arc<TerminalEntry>, String> {
        self.spawn_terminal(slot, cwd)
    }

    /// The seat's terminal, when it has one.
    pub fn terminal_if_any(&self, slot: &SessionSlot) -> Option<Arc<TerminalEntry>> {
        self.terminals.lock().get(slot).cloned()
    }

    /// Take the seat's terminal action gate. Every facade action that checks
    /// `terminal_held` and then reads the screen or touches the PTY holds
    /// this across that check and act; `wait` holds it for its final
    /// check-and-read (its Exit and Quiet poll loops run ungated and its
    /// Pattern poll loop takes it around the refusal check paired with each
    /// screen read, never across the poll await), `wait_pattern` likewise,
    /// and `hand_off` across registration only, so a park lands only between
    /// actions and never between an action's check and its act. The
    /// deadline-expiry refusal checks run without the gate and return no
    /// screen read; a deadline reached before or while the gate is held
    /// returns `false` (or the held error when a park now holds the seat)
    /// rather than accepting a match observed after the deadline, and
    /// `wait`'s final gate wait, bounded by the same deadline, answers the
    /// timeout with no screen text and cursor 0 when it expires. The map
    /// entry is kept while any holder or waiter owns the gate's Arc and is
    /// pruned by the guard's `Drop` when it was the last owner, or by
    /// `close_terminal` when no terminal remains and only the map holds it.
    pub(crate) async fn lock_terminal_action(&self, slot: &SessionSlot) -> TerminalActionGate {
        let gate = {
            let mut gates = self.terminal_gates.lock();
            Arc::clone(
                gates.entry(slot.clone()).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        let guard = gate.lock_owned().await;
        TerminalActionGate {
            slot: slot.clone(),
            gates: Arc::clone(&self.terminal_gates),
            guard: Some(guard),
        }
    }

    /// The seat's terminal, refused unless `id` names it.
    pub fn terminal_by_id(
        &self,
        slot: &SessionSlot,
        id: u16,
    ) -> Result<Arc<TerminalEntry>, String> {
        let entry = {
            let terminals = self.terminals.lock();
            terminal_entry_locked(&terminals, slot, id)?
        };
        entry.touch();
        Ok(entry)
    }

    /// Whether a terminal hand-off is parked on the seat, or a resolution's
    /// clear and wake is still in flight.
    pub fn terminal_held(&self, slot: &SessionSlot) -> bool {
        self.terminal_handoffs.lock().is_held(slot)
    }

    /// Whether the person holds the seat's terminal through a client's
    /// take-control, rather than through an agent's hand-off.
    pub fn terminal_controlled(&self, slot: &SessionSlot) -> bool {
        self.terminal_if_any(slot).is_some_and(|entry| entry.controller().is_some())
    }

    /// The person's own take: always explicit, and always landing.
    ///
    /// **A take is allowed while a hand-off parks**, because a park opens the
    /// surface rather than handing out the keyboard: the person reads it,
    /// takes control, and types. **The id is the terminal the caller is
    /// viewing**: a replaced shell has a new id, and a take that landed on it
    /// would hand a role no push could reach.
    pub fn take_terminal_control(
        &self,
        slot: &SessionSlot,
        id: u16,
        viewer: u64,
    ) -> Result<(), String> {
        let entry = self.terminal_by_id(slot, id)?;
        entry.take_control(viewer);
        Ok(())
    }

    /// Close the seat's terminal, if it has one.
    ///
    /// **A close that lands while a spawn is in flight bumps the slot's close
    /// epoch under the registry lock**, so the spawn refuses its insert
    /// instead of reviving the released seat. No close-epoch entry is created
    /// when no spawn is in flight: the last spawn's ticket removed it. The
    /// slot's idle terminal action gate is pruned when no terminal remains
    /// and no holder or waiter keeps its Arc.
    pub fn close_terminal(self: &Arc<Self>, slot: &SessionSlot) {
        // **The parks and the entry leave together under both locks**
        // (`terminal_handoffs` before `terminals`), so no park can register
        // after the entry is gone and no parked ask is orphaned. The entry is
        // gone before this returns, so a new open starts fresh at once; the
        // clear and teardown run through `run_terminal_work` (a blocking task
        // when a healthy tokio runtime is current, inline on a plain caller,
        // or through its drop-guard fallback when the task is dropped unrun).
        let (entry, drained) = {
            let mut handoffs = self.terminal_handoffs.lock();
            let owned: Vec<uuid::Uuid> = handoffs
                .iter()
                .filter(|(_, park)| &park.owner == slot)
                .map(|(id, _)| *id)
                .collect();
            let mut drained = Vec::with_capacity(owned.len());
            for id in owned {
                if let Some(park) = handoffs.remove(&id) {
                    handoffs.begin_clearing(slot);
                    drained.push((id, park));
                }
            }
            let entry = {
                let mut terminals = self.terminals.lock();
                let entry = terminals.remove(slot);
                {
                    let mut epochs = self.terminal_close_epochs.lock();
                    if let Some(state) = epochs.get_mut(slot) {
                        state.epoch += 1;
                        if state.spawns == 0 {
                            epochs.remove(slot);
                        }
                    }
                }
                // **Prune an idle gate once the entry is gone**: the gate map
                // holds one Arc, so a count above one means a holder or a
                // waiter still owns it and must keep the same mutex.
                let mut gates = self.terminal_gates.lock();
                if gates.get(slot).is_some_and(|gate| Arc::strong_count(gate) == 1) {
                    gates.remove(slot);
                }
                entry
            };
            (entry, drained)
        };
        if entry.is_none() && drained.is_empty() {
            return;
        }
        let workspace = Arc::clone(self);
        let slot = slot.clone();
        run_terminal_work(move || {
            workspace.finish_close_terminal(&slot, entry.as_deref(), drained);
        });
    }

    fn finish_close_terminal(
        &self,
        slot: &SessionSlot,
        entry: Option<&TerminalEntry>,
        drained: Vec<(uuid::Uuid, crate::workspace::ParkedTerminalHandOff)>,
    ) {
        // **The gate serializes an in-flight clear with the close teardown**,
        // so the clear finishes before the terminal closes and the ending
        // announcement is not overwritten.
        let mut finish = CloseFinish {
            workspace: self,
            slot,
            clears: drained.len(),
            parks: drained
                .into_iter()
                .map(|(id, park)| CloseFinishPark {
                    owner: park.owner,
                    id,
                    terminal: park.handoff.terminal,
                    seat_path: park.seat_path,
                    sender: Some(park.sender),
                    done: false,
                })
                .collect(),
            armed: true,
        };
        let _gate = entry.map(|entry| entry.clear_gate.lock());
        // **At most one park exists per seat**, so clearing from the first
        // drained park clears for the seat: `register_terminal_hand_off`
        // refuses a second park while one is held, and refuses while the
        // seat's clearing mark is still up.
        if let Some(park) = finish.parks.first() {
            if let Some(entry) = entry
                && entry.id == park.terminal
            {
                entry.clear_control();
            }
            if let Err(error) = clear_sudo_timestamp(park.seat_path.as_deref()) {
                tracing::warn!(
                    event_name = "terminal_sudo_timestamp_clear_failed",
                    seat = %slot.display(),
                    terminal = park.terminal,
                    %error,
                    "a terminal hand-off ended but the cached sudo credentials could not be cleared"
                );
            }
        }
        let mut resolved = Vec::with_capacity(finish.parks.len());
        for park in &mut finish.parks {
            let answer = TerminalHandOffAnswer {
                ending: HandOffEnding::Abandoned,
                source: forge_primitives::browser::HandOffSource::Abandoned,
                client: None,
            };
            tracing::debug!(
                event_name = "terminal_hand_off_resolved",
                id = %park.id,
                ending = ?answer.ending,
                source = ?answer.source,
                client = answer.client,
                seat = %park.owner.display(),
                terminal = park.terminal,
                "a parked terminal hand-off left the registry"
            );
            if let Some(sender) = park.sender.take() {
                let _ = sender.send(HandOffEnding::Abandoned);
            }
            resolved.push((park.owner.clone(), park.id, answer));
        }
        for (index, (key, id, answer)) in resolved.into_iter().enumerate() {
            let _ = self.update_sender().send(SessionUpdate::TerminalHandOffResolved {
                key,
                id,
                answer,
            });
            if let Some(park) = finish.parks.get_mut(index) {
                park.done = true;
            }
        }
        {
            let mut handoffs = self.terminal_handoffs.lock();
            for _ in 0..finish.clears {
                handoffs.end_clearing(slot);
            }
            finish.clears = 0;
        }
        if let Some(entry) = entry {
            entry.terminal.close();
            // **A fresh terminal may already have replaced this one**: only
            // announce the close while no newer entry is in the registry.
            let terminals = self.terminals.lock();
            if !terminals.contains_key(slot) {
                self.announce_terminal(slot, None);
            }
        }
        finish.armed = false;
    }

    /// Close every terminal an idle clock may close: untouched by any agent
    /// call, unattached, and unheld by a hand-off.
    pub(crate) fn sweep_idle_terminals(self: &Arc<Self>) {
        let idle_minutes = self.config_arc().terminal.idle_minutes;
        if idle_minutes == 0 {
            return;
        }
        let idle = Duration::from_secs(idle_minutes.saturating_mul(60));
        // **The idle set is taken under `terminals` alone.** `terminal_held`
        // takes `terminal_handoffs`, and the module's order is hand-offs
        // before terminals; holding `terminals` across the held check would
        // be the one path taking them the other way, which deadlocks against
        // a take, an answer or a typed byte.
        let idle_slots: Vec<SessionSlot> = self
            .terminals
            .lock()
            .iter()
            .filter(|(_, entry)| {
                entry.attached.load(Ordering::Relaxed) == 0 && entry.idle_for() >= idle
            })
            .map(|(slot, _)| slot.clone())
            .collect();
        // **A held or controlled terminal is in use**, whatever the clock
        // says: sweeping one would take the ask or the keyboard from the
        // person it belongs to.
        let victims: Vec<SessionSlot> = idle_slots
            .into_iter()
            .filter(|slot| !self.terminal_held(slot) && !self.terminal_controlled(slot))
            .collect();
        for slot in victims {
            tracing::debug!(
                event_name = "terminal_idle_closed",
                slot = %slot.display(),
                idle_minutes,
                "an idle terminal was closed"
            );
            self.close_terminal(&slot);
        }
    }

    /// Tell the views a terminal opened, changed or closed.
    pub(crate) fn announce_terminal(&self, slot: &SessionSlot, terminal: Option<TerminalSummary>) {
        let _ = self
            .update_sender()
            .send(SessionUpdate::TerminalChanged { key: slot.clone(), terminal });
    }

    /// Hold a terminal hand-off for the person at a client, and hand back its
    /// id plus the receiver the caller awaits.
    ///
    /// **No timeout rides the wait.** The ask sits until an answer or the
    /// caller's own drop. The one case answered up front is a stream nobody
    /// can answer on, which fails closed rather than parking the session on a
    /// prompt no view can draw.
    pub(crate) fn register_terminal_hand_off(
        &self,
        caller: &SessionSlot,
        terminal: u16,
        reason: &str,
    ) -> Result<(uuid::Uuid, oneshot::Receiver<HandOffEnding>), String> {
        // **The hand-off lock is taken before the terminal lookup and held
        // across the announce and the pending send**, so a park cannot land
        // after `close_terminal` removed the entry and a concurrent close
        // cannot resolve or announce the removal before the park is
        // visible: the whole path keeps the handoffs -> terminals -> fanout
        // order the finish path uses.
        let mut parked = self.terminal_handoffs.lock();
        if parked.is_held(caller) {
            return Err("a terminal hand-off is already in progress on this terminal".to_owned());
        }
        let entry = {
            let terminals = self.terminals.lock();
            terminal_entry_locked(&terminals, caller, terminal)?
        };
        entry.touch();
        let (sender, receiver) = oneshot::channel();
        let id = uuid::Uuid::new_v4();
        let handoff = TerminalHandOff { id, reason: reason.to_owned(), terminal };
        // **The park owns the keyboard, and takes it under its own lock**:
        // a person's take that landed first loses it to the park, and the
        // holder hears it through the control stream. The park then raises
        // the surface as a viewer, and the person takes control to type.
        entry.clear_control();
        parked.insert(
            id,
            crate::workspace::ParkedTerminalHandOff {
                owner: caller.clone(),
                handoff: handoff.clone(),
                sender,
                seat_path: entry.seat_path.clone(),
            },
        );
        // **The strip says the input is the person's** while the ask waits,
        // so a row drawn beside the dock does not read as idle.
        {
            let terminals = self.terminals.lock();
            if let Some(current) = terminals.get(caller) {
                self.announce_terminal(caller, Some(current.summary(caller, true)));
            }
        }
        let answerable = self
            .update_sender()
            .send_answering(SessionUpdate::TerminalHandOffPending { key: caller.clone(), handoff });
        if !answerable {
            // **The park is withdrawn under the same lock**, and the strip
            // stops saying the input is the person's unless another park
            // still holds it; a removed entry gets no announce.
            parked.remove(&id);
            let held = parked.is_held(caller);
            let terminals = self.terminals.lock();
            if let Some(current) = terminals.get(caller) {
                self.announce_terminal(caller, Some(current.summary(caller, held)));
            }
            let (_ignored_sender, dead_receiver) = oneshot::channel();
            return Ok((id, dead_receiver));
        }
        drop(parked);
        self.note_ask(caller);
        Ok((id, receiver))
    }

    /// Whether a hand-off with this id is still registered to `caller`, without
    /// removing it.
    pub(crate) fn terminal_handoff_waiting(&self, id: uuid::Uuid, caller: &SessionSlot) -> bool {
        self.terminal_handoffs.lock().get(&id).is_some_and(|park| &park.owner == caller)
    }

    /// Remove a parked hand-off, answer its waiter, and tell every view it is
    /// gone. `false` when the id is not this caller's to resolve.
    pub(crate) fn resolve_terminal_hand_off(
        self: &Arc<Self>,
        id: uuid::Uuid,
        caller: &SessionSlot,
        answer: TerminalHandOffAnswer,
    ) -> bool {
        let mut parked = self.terminal_handoffs.lock();
        if !parked.get(&id).is_some_and(|park| &park.owner == caller) {
            return false;
        }
        let Some(park) = parked.remove(&id) else { return false };
        let crate::workspace::ParkedTerminalHandOff { owner, handoff, sender, seat_path } = park;
        let entry = {
            let terminals = self.terminals.lock();
            // **The park names the terminal it was parked on.** A park left
            // over from a shell that exited and reopened must not steal
            // control on the seat's new terminal; the clear runs through the
            // park's captured seat PATH instead.
            terminals.get(&owner).filter(|entry| entry.id == handoff.terminal).cloned()
        };
        // **The ending takes the keyboard back while the park is still under
        // the lock**, so a claim that saw the park as live cannot land after
        // it and leave the agent blind behind a hand-off that is gone.
        if let Some(entry) = &entry {
            entry.clear_control();
        }
        // **The clearing mark covers the clear** so a query between the park
        // leaving and the clear finishing still reads the seat as held, and
        // a second resolve for the same id sees the park gone.
        parked.begin_clearing(&owner);
        // Drop the `terminal_handoffs` guard before offloading the clear.
        drop(parked);
        tracing::debug!(
            event_name = "terminal_hand_off_resolved",
            id = %id,
            ending = ?answer.ending,
            source = ?answer.source,
            client = answer.client,
            seat = %owner.display(),
            terminal = handoff.terminal,
            "a parked terminal hand-off left the registry"
        );
        let workspace = Arc::clone(self);
        let work = HandOffFinish {
            owner,
            terminal: handoff.terminal,
            id,
            answer,
            sender,
            entry,
            seat_path,
        };
        run_terminal_work(move || workspace.finish_terminal_hand_off(work));
        true
    }

    /// The offloaded half of a hand-off resolution: clear the cached sudo
    /// credentials, then wake the waiter and announce the ending.
    fn finish_terminal_hand_off(&self, work: HandOffFinish) {
        let HandOffFinish { owner, terminal, id, answer, sender, entry, seat_path } = work;
        let mut finish = ClearingFinish {
            workspace: self,
            owner: owner.clone(),
            id,
            answer,
            sender: Some(sender),
            armed: true,
        };
        // **The cached sudo credentials are revoked before the agent is
        // woken** so a second sudo command cannot ride the first hand-off's
        // unlock. The clear does not depend on the terminal: it runs whenever
        // a hand-off ends, closed, dead and replaced terminals included. The
        // clear gate serializes it with a close teardown while an entry still
        // exists. A missing or failing sudo is logged, never fatal.
        let gate = entry.as_deref().map(|entry| entry.clear_gate.lock());
        if let Err(error) = clear_sudo_timestamp(seat_path.as_deref()) {
            tracing::warn!(
                event_name = "terminal_sudo_timestamp_clear_failed",
                seat = %owner.display(),
                terminal,
                %error,
                "a terminal hand-off ended but the cached sudo credentials could not be cleared"
            );
        }
        drop(gate);
        if let Some(sender) = finish.sender.take() {
            let _ = sender.send(answer.ending);
        }
        let _ = self.update_sender().send(SessionUpdate::TerminalHandOffResolved {
            key: owner.clone(),
            id,
            answer,
        });
        // **The clearing mark ends after the wake**, like the close path, so
        // the seat never reads unheld before the waiter and the views were
        // told. The strip stops saying the input waits, unless another park
        // still holds the seat. **Both locks are held across the announce**
        // (`terminal_handoffs` before `terminals`), so a new park landing or
        // a close removing the entry cannot be overwritten by a stale
        // summary.
        let mut handoffs = self.terminal_handoffs.lock();
        handoffs.end_clearing(&owner);
        let held = handoffs.is_held(&owner);
        let terminals = self.terminals.lock();
        if let Some(entry) = terminals.get(&owner) {
            self.announce_terminal(&owner, Some(entry.summary(&owner, held)));
        }
        finish.armed = false;
    }

    /// A seat ended - or `/new`/`/resume` replaced the occupant that was
    /// waiting - with a hand-off still parked: resolve it as abandoned so no
    /// dock outlives its asker.
    pub(crate) fn abandon_terminal_hand_offs(self: &Arc<Self>, slot: &SessionSlot) {
        let ids: Vec<uuid::Uuid> = self
            .terminal_handoffs
            .lock()
            .iter()
            .filter(|(_, park)| &park.owner == slot)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            let _ = self.resolve_terminal_hand_off(
                id,
                slot,
                TerminalHandOffAnswer {
                    ending: HandOffEnding::Abandoned,
                    source: forge_primitives::browser::HandOffSource::Abandoned,
                    client: None,
                },
            );
        }
    }

    /// Spawn a terminal for `slot`, with its cwd and the environment its
    /// `claude` child gets.
    fn spawn_terminal(
        &self,
        slot: &SessionSlot,
        cwd: Option<PathBuf>,
    ) -> Result<Arc<TerminalEntry>, String> {
        let Some(project) = self.project_for_slot(slot) else {
            return Err(format!(
                "{slot} names no configured project, so it has no cwd or environment to give a \
                 terminal",
                slot = slot.display()
            ));
        };
        let account_env =
            self.pool
                .lock()
                .get(slot)
                .and_then(|pooled| self.accounts.env(&pooled.account))
                .or_else(|| {
                    project.accounts.first().and_then(|name| {
                        self.accounts.env(&forge_gateway::AccountKey(name.clone()))
                    })
                })
                .unwrap_or_default();
        let mut env = crate::config::seat_env(&project, &account_env);
        let cwd = cwd
            .or_else(|| self.cwd_for_session(slot).map(PathBuf::from))
            .unwrap_or_else(|| project.path.clone());
        env.insert("PWD".to_owned(), cwd.display().to_string());
        let config = self.config_arc();
        let seat_path = env.get("PATH").cloned();
        let terminal = forge_terminal::Terminal::spawn(&forge_terminal::TerminalConfig {
            shell: config.terminal.shell.clone(),
            cwd,
            env,
            cols: DEFAULT_COLS,
            rows: DEFAULT_ROWS,
            scrollback_lines: config.terminal.scrollback_lines,
        })
        .map_err(|error| format!("the terminal could not start: {error}"))?;
        let id = self.next_terminal_id.fetch_add(1, Ordering::Relaxed);
        let (control, _) = tokio::sync::watch::channel(None);
        Ok(Arc::new(TerminalEntry {
            id,
            terminal: Arc::new(terminal),
            seat_path,
            last_used: Mutex::new(Instant::now()),
            attached: AtomicUsize::new(0),
            controller: AtomicU64::new(0),
            control,
            clear_gate: Mutex::new(()),
        }))
    }

    /// Tell the strip when the shell exits, so "the shell exited" is drawn
    /// without waiting for a record read.
    fn watch_terminal_exit(self: &Arc<Self>, slot: &SessionSlot, entry: &Arc<TerminalEntry>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let weak = Arc::downgrade(self);
        let weak_entry = Arc::downgrade(entry);
        let slot = slot.clone();
        let mut exit = entry.terminal.exit_stream();
        runtime.spawn(async move {
            if exit.changed().await.is_err() {
                return;
            }
            let Some(entry) = weak_entry.upgrade() else { return };
            let Some(workspace) = weak.upgrade() else { return };
            if workspace.terminal_if_any(&slot).map(|held| held.id) != Some(entry.id) {
                return;
            }
            let held = workspace.terminal_held(&slot);
            workspace.announce_terminal(&slot, Some(entry.summary(&slot, held)));
        });
    }

    /// **A state change is a push, not a poll.** The record carries running,
    /// exit and source for views to read, and the strip draws its own words
    /// (a command running, waiting for you, you have control, exited, idle,
    /// off); a record that only changed on open, close and exit would say
    /// "idle" through a whole command.
    fn watch_terminal_state(self: &Arc<Self>, slot: &SessionSlot, entry: &Arc<TerminalEntry>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let weak = Arc::downgrade(self);
        let weak_entry = Arc::downgrade(entry);
        let slot = slot.clone();
        let mut states = entry.terminal.state_stream();
        runtime.spawn(async move {
            loop {
                if states.changed().await.is_err() {
                    return;
                }
                let Some(entry) = weak_entry.upgrade() else { return };
                let Some(workspace) = weak.upgrade() else { return };
                // Only while this is still the seat's terminal: a replaced
                // shell's watcher must not announce the old entry.
                if workspace.terminal_if_any(&slot).map(|held| held.id) != Some(entry.id) {
                    return;
                }
                let held = workspace.terminal_held(&slot);
                workspace.announce_terminal(&slot, Some(entry.summary(&slot, held)));
                if !entry.terminal.is_alive() {
                    return;
                }
            }
        });
    }

    /// Start the idle clock, once. The registry makes a second call a no-op.
    fn ensure_terminal_clock(self: &Arc<Self>) {
        // **No runtime means no clock this run**, the same early return the
        // task had before the registry: a terminal created outside a runtime
        // has no tick to sweep with.
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let weak = Arc::downgrade(self);
        self.supervisor.spawn(
            "terminal_idle_clock",
            forge_supervise::Policy::backoff(),
            move || {
                let weak = weak.clone();
                async move {
                    loop {
                        tokio::time::sleep(CLOCK_TICK).await;
                        let Some(workspace) = weak.upgrade() else { return };
                        workspace.sweep_idle_terminals();
                    }
                }
            },
        );
    }
}

/// The resolution work handed to `run_terminal_work`.
struct HandOffFinish {
    owner: SessionSlot,
    terminal: u16,
    id: uuid::Uuid,
    answer: TerminalHandOffAnswer,
    sender: oneshot::Sender<HandOffEnding>,
    entry: Option<Arc<TerminalEntry>>,
    seat_path: Option<String>,
}

/// The clearing mark and endings a hand-off finish still owes if it unwinds:
/// the seat must never stay held and every waiter must resolve.
struct ClearingFinish<'a> {
    workspace: &'a Workspace,
    owner: SessionSlot,
    id: uuid::Uuid,
    answer: TerminalHandOffAnswer,
    sender: Option<oneshot::Sender<HandOffEnding>>,
    armed: bool,
}

impl Drop for ClearingFinish<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // **Best-effort unwind cleanup matching the normal finish order**: the
        // waiter and the views are told before the clearing mark ends and the
        // seat's summary is announced, so the seat never reads unheld before
        // they were told.
        if let Some(sender) = self.sender.take() {
            let _ = sender.send(self.answer.ending);
        }
        let _ = self.workspace.update_sender().send(SessionUpdate::TerminalHandOffResolved {
            key: self.owner.clone(),
            id: self.id,
            answer: self.answer,
        });
        {
            let mut handoffs = self.workspace.terminal_handoffs.lock();
            handoffs.end_clearing(&self.owner);
            let held = handoffs.is_held(&self.owner);
            let terminals = self.workspace.terminals.lock();
            if let Some(entry) = terminals.get(&self.owner) {
                self.workspace
                    .announce_terminal(&self.owner, Some(entry.summary(&self.owner, held)));
            }
        }
    }
}

/// One drained park a close finish still owes an ending for.
struct CloseFinishPark {
    owner: SessionSlot,
    id: uuid::Uuid,
    terminal: u16,
    seat_path: Option<String>,
    sender: Option<oneshot::Sender<HandOffEnding>>,
    done: bool,
}

/// The clearing marks and endings a close finish still owes if it unwinds:
/// the seat must never stay held and every drained waiter must resolve.
struct CloseFinish<'a> {
    workspace: &'a Workspace,
    slot: &'a SessionSlot,
    clears: usize,
    parks: Vec<CloseFinishPark>,
    armed: bool,
}

impl Drop for CloseFinish<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // **Best-effort unwind cleanup matching the normal finish order**: the
        // parked waiters and views are told before the clearing marks end, so
        // the seat never reads unheld before they were told.
        for park in &mut self.parks {
            if park.done {
                continue;
            }
            if let Some(sender) = park.sender.take() {
                let _ = sender.send(HandOffEnding::Abandoned);
            }
            let _ = self.workspace.update_sender().send(SessionUpdate::TerminalHandOffResolved {
                key: park.owner.clone(),
                id: park.id,
                answer: TerminalHandOffAnswer {
                    ending: HandOffEnding::Abandoned,
                    source: forge_primitives::browser::HandOffSource::Abandoned,
                    client: None,
                },
            });
            park.done = true;
        }
        if self.clears > 0 {
            let mut handoffs = self.workspace.terminal_handoffs.lock();
            for _ in 0..self.clears {
                handoffs.end_clearing(self.slot);
            }
            self.clears = 0;
        }
    }
}

/// Run terminals' slow finish work (the bounded `sudo -K` clear, teardown)
/// on a blocking task when a healthy tokio runtime is current, so no runtime
/// worker waits on it. A plain caller runs it inline; a spawn panic takes the
/// work in the caller from the shared slot, and a closure that a
/// shutting-down runtime drops unrun runs it through its `WorkFallback`
/// guard instead.
fn run_terminal_work<F>(work: F)
where
    F: FnOnce() + Send + 'static,
{
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        work();
        return;
    };
    // **Keep the work in a shared slot behind a drop guard**:
    // `spawn_blocking` panics when the blocking pool cannot start a thread,
    // and a shutting-down runtime drops a non-mandatory task without an
    // error - either synchronously at the spawn call or when a queued task
    // is cancelled during the exit drain, after this call returned. The
    // closure's `WorkFallback` takes any work still in the slot when the
    // closure is dropped unrun, and a spawn panic takes it here; the slot's
    // mutex lets exactly one of them run the work. On a healthy runtime the
    // work stays in the blocking pool, so the server's exit drain runs or
    // waits for it.
    let slot = Arc::new(Mutex::new(Some(work)));
    let fallback = WorkFallback { slot: Arc::clone(&slot) };
    let spawned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(handle.spawn_blocking(move || {
            let work = fallback.slot.lock().take();
            if let Some(work) = work {
                work();
            }
        }));
    }));
    let work = if spawned.is_err() { slot.lock().take() } else { None };
    if let Some(work) = work {
        work();
    }
}

/// Takes the work from the shared slot when the blocking closure is dropped
/// unrun, so a task rejected or cancelled by a shutting-down runtime still
/// runs the finish work exactly once.
struct WorkFallback<F: FnOnce()> {
    slot: Arc<Mutex<Option<F>>>,
}

impl<F: FnOnce()> Drop for WorkFallback<F> {
    fn drop(&mut self) {
        let work = self.slot.lock().take();
        if let Some(work) = work {
            work();
        }
    }
}

/// The seat's terminal at `id`, from an already-held `terminals` map.
fn terminal_entry_locked(
    terminals: &HashMap<SessionSlot, Arc<TerminalEntry>>,
    slot: &SessionSlot,
    id: u16,
) -> Result<Arc<TerminalEntry>, String> {
    let Some(entry) = terminals.get(slot) else {
        return Err(
            "this seat has no terminal open; run terminal__open first (the id it returns is \
             what this call takes)"
                .to_owned(),
        );
    };
    if entry.id != id {
        return Err(format!("terminal {id} is not this seat's; its terminal is {}", entry.id));
    }
    Ok(Arc::clone(entry))
}

/// Revoke the cached sudo approval for the user.
///
/// **`sudo -K` clears every cached credential for the user**, regardless of
/// terminal or parent process ID, so the server runs it directly whenever a
/// hand-off ends - closed, dead and replaced terminals included, because the
/// clear no longer depends on the terminal. The seat PATH resolves `sudo`
/// and the child runs with an empty environment so no seat token reaches it.
/// Ending a hand-off therefore also clears approvals cached in the person's
/// other terminals; that is the deliberate cost of running the clear directly
/// from the server. A host whose sudoers sets `timestamp_type=ppid` or
/// `global` is covered by the same clear: `ppid` keys the ticket on the parent
/// process, `global` applies across ttys, and `-K` removes every cached
/// credential regardless of record type.
fn clear_sudo_timestamp(seat_path: Option<&str>) -> Result<(), String> {
    let candidates = sudo_candidates(seat_path);
    if candidates.is_empty() {
        return Err(missing_sudo_error(seat_path));
    }
    let mut last_error = None;
    for program in &candidates {
        match run_sudo_clear_all(program) {
            Ok(()) => return Ok(()),
            Err(SudoClearRunError::NotExecutable(error)) => last_error = Some(error),
            Err(SudoClearRunError::Failed(error)) => return Err(error),
        }
    }
    Err(match last_error {
        Some(error) => format!("{error}; {}", missing_sudo_error(seat_path)),
        None => missing_sudo_error(seat_path),
    })
}

/// Why one `sudo -K` candidate did not clear.
enum SudoClearRunError {
    /// The candidate could not execute (spawn failed or status 126/127):
    /// the next candidate on the seat PATH is tried, like execvp.
    NotExecutable(String),
    /// The clear could not be completed (failed, timed out, or its stderr
    /// reader could not start); no next candidate is tried.
    Failed(String),
}

/// Kill the process group led by `pid`, ignoring errors. The child leads its
/// own group (`process_group(0)`), so a timeout or a descendant left holding
/// stderr is cleaned up with it.
fn kill_sudo_process_group(pid: u32) {
    let Ok(raw) = i32::try_from(pid) else { return };
    let Some(pgrp) = Pid::from_raw(raw) else { return };
    let _ = kill_process_group(pgrp, Signal::KILL);
}

/// Kill the `sudo -K` child led by `pid`. The child leads its own process
/// group (`process_group(0)`), so a successful group kill already signals
/// it; the fallback to signaling the process itself runs only when the
/// process-group kill returns an error. Errors from either signal are
/// ignored.
fn kill_sudo_child(pid: u32) {
    let Ok(raw) = i32::try_from(pid) else { return };
    let Some(pgrp) = Pid::from_raw(raw) else { return };
    if kill_process_group(pgrp, Signal::KILL).is_err() {
        let _ = kill_process(pgrp, Signal::KILL);
    }
}

/// Poll `child`'s `try_wait` until it is reaped or `grace` runs out. `true`
/// means the child was reaped; a wait error or the grace expiring is `false`.
fn reap_after_kill(child: &mut std::process::Child, grace: Duration) -> bool {
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Err(_) => return false,
            Ok(None) => {}
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10).min(deadline.saturating_duration_since(now)));
    }
}

/// Hand a child that did not reap within the grace (or could not be waited
/// for) to a detached thread so the clear returns without waiting on the
/// child. If the reaper thread cannot start, a final `try_wait` reaps the
/// child when it can; `Err` names the pid and spawn error when the child is
/// left unreaped, so the caller's warning carries it with its seat and
/// terminal context.
fn detach_reap(child: std::process::Child) -> Result<(), String> {
    let pid = child.id();
    let slot = Arc::new(Mutex::new(Some(child)));
    let worker_slot = Arc::clone(&slot);
    let spawned = std::thread::Builder::new().name("forge-sudo-reap".to_owned()).spawn(move || {
        let child = worker_slot.lock().take();
        if let Some(mut child) = child {
            let _ = child.wait();
        }
    });
    if let Err(error) = spawned {
        let unreaped = match slot.lock().take() {
            Some(mut child) => !matches!(child.try_wait(), Ok(Some(_))),
            None => false,
        };
        if unreaped {
            return Err(format!("pid {pid} could not be reaped by a detached thread: {error}"));
        }
    }
    Ok(())
}

/// Kill the `sudo -K` child's process group, give it the bounded reap grace,
/// and hand a survivor to a detached reaper. Returns a suffix to append to a
/// failure message when the detached reaper could not start for an unreaped
/// child.
fn kill_and_reap_sudo_child(pid: u32, mut child: std::process::Child) -> String {
    kill_sudo_child(pid);
    if reap_after_kill(&mut child, SUDO_CLEAR_KILL_GRACE) {
        return String::new();
    }
    match detach_reap(child) {
        Ok(()) => String::new(),
        Err(reap) => format!("; {reap}"),
    }
}

/// Make a `sudo -K` stderr pipe non-blocking, retrying `EINTR`, so the
/// reader stops at the deadline even when an escaped descendant holds the
/// write end open.
fn configure_stderr_pipe<Fd: std::os::fd::AsFd + ?Sized>(
    pipe: &Fd,
) -> Result<(), rustix::io::Errno> {
    loop {
        match rustix::fs::fcntl_setfl(pipe, rustix::fs::OFlags::NONBLOCK) {
            Ok(()) => return Ok(()),
            Err(error) if error == rustix::io::Errno::INTR => {}
            Err(error) => return Err(error),
        }
    }
}

/// Drain a `sudo -K` stderr pipe into a capped lossy-decoded buffer until
/// EOF, a read error or `deadline`. The pipe is expected to be non-blocking
/// so an escaped descendant holding the write end open cannot block the
/// reader past the deadline; a `WouldBlock` read retries every 10 ms,
/// clamped to the remaining time.
fn drain_sudo_stderr<R: Read>(mut pipe: R, deadline: Instant) -> (String, bool) {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; 4096];
    loop {
        if Instant::now() >= deadline {
            break;
        }
        match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                let take = count.min(SUDO_CLEAR_STDERR_MAX.saturating_sub(kept.len()));
                kept.extend_from_slice(&chunk[..take]);
                if take < count {
                    truncated = true;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                std::thread::sleep(
                    Duration::from_millis(10).min(deadline.saturating_duration_since(now)),
                );
            }
            Err(_) => break,
        }
    }
    (String::from_utf8_lossy(&kept).trim().to_owned(), truncated)
}

/// Run one candidate's `sudo -K` from the server, bounded by
/// [`SUDO_CLEAR_TIMEOUT`] plus the [`SUDO_CLEAR_KILL_GRACE`] reap wait (about
/// 2.25 s); stderr is drained in a reader thread and capped at
/// [`SUDO_CLEAR_STDERR_MAX`] for the warning. The child leads its own
/// process group, so a timeout, a wait error or a lingering descendant is
/// killed with it.
fn run_sudo_clear_all(program: &Path) -> Result<(), SudoClearRunError> {
    let deadline = Instant::now() + SUDO_CLEAR_TIMEOUT;
    let mut child = Command::new(program)
        .arg("-K")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .env_clear()
        .process_group(0)
        .spawn()
        .map_err(|error| {
            SudoClearRunError::NotExecutable(format!(
                "{} -K could not start: {error}",
                program.display()
            ))
        })?;
    let pid = child.id();
    // **Drain stderr concurrently**: a child that fills the pipe must not
    // block on it while the wait loop polls, and a descendant left holding
    // the pipe must not block the clear past its deadline.
    let stderr_rx = if let Some(pipe) = child.stderr.take() {
        // **A non-blocking pipe lets the reader stop at the deadline** even
        // when an escaped descendant still holds the write end open, instead
        // of blocking on a read that will never see EOF. A failed fcntl is
        // retried on EINTR and otherwise fails the clear with `Failed` (no
        // next candidate is tried), like a reader that could not start,
        // rather than leaving a blocking reader behind.
        if let Err(error) = configure_stderr_pipe(&pipe) {
            let reap_note = kill_and_reap_sudo_child(pid, child);
            return Err(SudoClearRunError::Failed(format!(
                "{} -K stderr reader could not start: {error}{reap_note}",
                program.display()
            )));
        }
        let (tx, rx) = std::sync::mpsc::channel();
        if let Err(error) =
            std::thread::Builder::new().name("forge-sudo-stderr".to_owned()).spawn(move || {
                let result = drain_sudo_stderr(pipe, deadline);
                let _ = tx.send(result);
            })
        {
            let reap_note = kill_and_reap_sudo_child(pid, child);
            return Err(SudoClearRunError::Failed(format!(
                "{} -K stderr reader could not start: {error}{reap_note}",
                program.display()
            )));
        }
        rx
    } else {
        let (_tx, rx) = std::sync::mpsc::channel();
        rx
    };
    let Some(child_pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        // Unreachable on unix: the kernel hands out positive i32 process ids,
        // so `child.id()` always fits i32. Kept consistent with the other
        // failure paths: kill, reap within the grace, and detach a child
        // that did not reap.
        let reap_note = kill_and_reap_sudo_child(pid, child);
        return Err(SudoClearRunError::Failed(format!(
            "{} -K could not be waited for: process id {pid} is out of range{reap_note}",
            program.display()
        )));
    };
    let status = loop {
        match rustix::process::waitid(
            rustix::process::WaitId::Pid(child_pid),
            rustix::process::WaitIdOptions::EXITED
                | rustix::process::WaitIdOptions::NOHANG
                | rustix::process::WaitIdOptions::NOWAIT,
        ) {
            Ok(Some(_)) => {
                // **`NOWAIT` reports the exit without reaping**, so the child
                // stays an unreaped zombie, keeping its pid and process group
                // id reserved for the group kill before `Child::wait` reaps
                // it. **Cleanup any descendant the child left behind**, even
                // on success: a background process holding stderr would
                // otherwise keep the pipe open; the reserved group id means
                // the group kill cannot hit an unrelated process that reused
                // the id.
                kill_sudo_process_group(pid);
                match child.wait() {
                    Ok(status) => break status,
                    Err(error) => {
                        return Err(SudoClearRunError::Failed(format!(
                            "{} -K could not be waited for: {error}",
                            program.display()
                        )));
                    }
                }
            }
            Ok(None) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => {
                let reap_note = kill_and_reap_sudo_child(pid, child);
                return Err(SudoClearRunError::Failed(format!(
                    "{} -K could not be waited for: {error}{reap_note}",
                    program.display()
                )));
            }
        }
        let now = Instant::now();
        if now >= deadline {
            let reap_note = kill_and_reap_sudo_child(pid, child);
            return Err(SudoClearRunError::Failed(format!(
                "{} -K did not answer within {SUDO_CLEAR_TIMEOUT:?}{reap_note}",
                program.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(10).min(deadline.saturating_duration_since(now)));
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    let (mut stderr, truncated) = stderr_rx.recv_timeout(remaining).unwrap_or_default();
    if truncated {
        if !stderr.is_empty() {
            stderr.push('\n');
        }
        stderr.push_str("(stderr truncated)");
    }
    if status.success() {
        return Ok(());
    }
    let code = status.code();
    let status_text = code.map_or_else(|| status.to_string(), |code| code.to_string());
    let message = format!(
        "{} -K exited with status {}{}",
        program.display(),
        status_text,
        stderr_text_suffix(&stderr)
    );
    if matches!(code, Some(126 | 127)) {
        Err(SudoClearRunError::NotExecutable(message))
    } else {
        Err(SudoClearRunError::Failed(message))
    }
}

/// The `: stderr` suffix of a failed clear, or nothing when sudo said nothing.
fn stderr_text_suffix(stderr: &str) -> String {
    if stderr.is_empty() { String::new() } else { format!(": {stderr}") }
}

/// The missing-sudo error: the phrase tests and callers look for, plus the
/// seat PATH that was searched so the warning names what to fix.
fn missing_sudo_error(seat_path: Option<&str>) -> String {
    match seat_path {
        Some(path) => format!("sudo was not found on the seat's PATH {path:?}"),
        None => "sudo was not found on the seat's PATH (the seat env carries no PATH)".to_owned(),
    }
}

/// The `sudo` programs the seat shell would find on its own PATH, in order:
/// absolute entries only (so a relative or empty segment never resolves
/// against the server's launch directory), each a regular file with an
/// execute bit, and only clean paths as defensive candidate hygiene: valid
/// UTF-8 with no control characters. Non-UTF-8 is unreachable today through
/// the `Option<String>` seat path, and stays filtered so a future `OsStr`
/// seat path stays clean too. An absent seat PATH or no matching executable
/// gives an empty list: the server's PATH is never a fallback.
fn sudo_candidates(seat_path: Option<&str>) -> Vec<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let Some(path) = seat_path else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for dir in std::env::split_paths(path) {
        if !dir.is_absolute() {
            continue;
        }
        let candidate = dir.join("sudo");
        // Defensive candidate hygiene: absolute, UTF-8 and
        // control-character-free paths are kept. Non-UTF-8 is unreachable
        // today through the `Option<String>` seat path, but stays filtered
        // so a future `OsStr` seat path stays clean too.
        if candidate.to_str().is_none_or(|text| text.chars().any(char::is_control)) {
            continue;
        }
        let Ok(metadata) = std::fs::metadata(&candidate) else {
            continue;
        };
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            continue;
        }
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    candidates
}
#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use super::TerminalEntry;

    /// Test-support only: finds a host `python3` for the fake sudo shim by
    /// walking the test process's `PATH` entries in order, then falling back
    /// to `/usr/bin/python3`. This never shapes production behaviour; when no
    /// executable is found the test fails naming what is missing.
    pub(crate) fn host_python3() -> Option<PathBuf> {
        let mut candidates: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).map(|dir| dir.join("python3")).collect())
            .unwrap_or_default();
        candidates.push(PathBuf::from("/usr/bin/python3"));
        candidates.into_iter().find(|candidate| {
            std::fs::metadata(candidate).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
    }

    /// How the fake sudo behaves on a clear (`-k` or `-K`).
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Clear {
        /// Delete the cached ticket(s) at once.
        Normal,
        /// Sleep 200 ms before deleting, to expose wake ordering.
        Slow,
        /// Exit 1 on a clear, leaving the tickets in place.
        Fails,
        /// Wait for the gate file before deleting, so a test can hold the clear open.
        Gated,
        /// Sleep past the clear timeout before deleting, to prove it is bounded.
        Hung,
    }

    /// A Python double-quoted string literal for `text`: backslashes, double
    /// quotes, newlines and carriage returns are escaped so a baked path
    /// stays one token in the fake sudo script.
    pub(crate) fn python_literal(text: &str) -> String {
        let mut literal = String::with_capacity(text.len() + 2);
        literal.push('"');
        for character in text.chars() {
            match character {
                '\\' => literal.push_str("\\\\"),
                '"' => literal.push_str("\\\""),
                '\n' => literal.push_str("\\n"),
                '\r' => literal.push_str("\\r"),
                other => literal.push(other),
            }
        }
        literal.push('"');
        literal
    }

    /// A fake `sudo` on the seat PATH, keyed by its stdin's tty and the
    /// caller's session id the way macOS sudo keys its default tty ticket: a
    /// command writes a ticket for its `(tty, sid)` and logs
    /// `command <tty> <sid>` and prints `FAKE_SUDO_PROMPT`, or when one
    /// exists logs `cached <tty> <sid>` and prints `FAKE_SUDO_CACHED`; `-k`
    /// logs `clear -k <tty> <sid> env=<n>` and clears only its own ticket,
    /// while `-K` logs `clear -K <tty> <sid> env=<n>` and clears every ticket
    /// in the state dir, with `<n>` the count of environment variables that
    /// reached the child outside the Python/macOS runtime's own injected
    /// locale and SDK variables, so a test can prove `env_clear` with `0`.
    /// Returns the project env (fake PATH and a temp HOME with no rc); the
    /// script's interpreter, mode, log, state dir and gate path are baked
    /// into it, so it needs no environment.
    pub(crate) fn fake_sudo_env(root: &Path, clear: Clear) -> HashMap<String, String> {
        let dir = root.join("bin");
        let tools = root.join("tools");
        let home = root.join("home");
        let state = root.join("state");
        std::fs::create_dir_all(&dir).expect("bin dir");
        std::fs::create_dir_all(&tools).expect("tools dir");
        std::fs::create_dir_all(&home).expect("home dir");
        std::fs::create_dir_all(&state).expect("state dir");
        // **Only the fake shim and python3 are on the seat PATH**, so no
        // test can fall through to the machine's real sudo and nothing
        // depends on the developer's PATH.
        let python = tools.join("python3");
        if !python.exists() {
            let source = host_python3().unwrap_or_else(|| {
                panic!(
                    "no executable python3 found on the host PATH or at /usr/bin/python3; \
                     the fake sudo shim needs one"
                )
            });
            std::os::unix::fs::symlink(&source, &python)
                .expect("link python3 for the fake sudo shim");
        }
        let mode = match clear {
            Clear::Normal => "normal",
            Clear::Slow => "slow",
            Clear::Fails => "fails",
            Clear::Gated => "gated",
            Clear::Hung => "hung",
        };
        let script = FAKE_SUDO_SCRIPT
            .replace("__PYTHON__", &python.display().to_string())
            .replace("__MODE__", mode)
            .replace("__LOG__", &python_literal(&root.join("sudo.log").display().to_string()))
            .replace("__STATE__", &python_literal(&state.display().to_string()))
            .replace("__GATE__", &python_literal(&root.join("gate").display().to_string()));
        let path = dir.join("sudo");
        std::fs::write(&path, script).expect("write fake sudo");
        let mut perms = std::fs::metadata(&path).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("chmod");
        HashMap::from([
            ("HOME".to_owned(), home.display().to_string()),
            ("PATH".to_owned(), format!("{}:{}", dir.display(), tools.display())),
        ])
    }

    /// The fake-sudo script, keyed on stdin's tty and session id the way
    /// macOS sudo's default tty ticket keys a command's approval. `-k` clears
    /// only the caller's record; `-K` clears every cached record. A clear
    /// logs `clear <flag> <tty> <sid> env=<n>`, where `<n>` counts the
    /// environment variables that reached the child, excluding the
    /// runtime-injected locale and SDK variables.
    const FAKE_SUDO_SCRIPT: &str = r#"#!__PYTHON__
import os
import sys
import time

LOG = __LOG__
STATE_DIR = __STATE__
GATE = __GATE__
MODE = "__MODE__"
# Variables Python or the platform runtime inject into an otherwise empty
# environment: macOS CoreFoundation adds __CF_USER_TEXT_ENCODING, Python's
# locale coercion adds LC_CTYPE, and Apple's developer-tools Python wrapper
# adds the SDK paths. Everything else is environment that reached the child.
PLATFORM_ENV = frozenset((
    "__CF_USER_TEXT_ENCODING",
    "LC_CTYPE",
    "SDKROOT",
    "CPATH",
    "LIBRARY_PATH",
    "MANPATH",
))


def log(line):
    with open(LOG, "a") as handle:
        handle.write(line + "\n")


def on_clear():
    if MODE == "slow":
        time.sleep(0.2)
        return 0
    if MODE == "gated":
        while GATE and not os.path.exists(GATE):
            time.sleep(0.02)
        return 0
    if MODE == "fails":
        sys.stderr.write("fake sudo refused to clear\n")
        return 1
    if MODE == "hung":
        time.sleep(3)
        return 0
    return 0


tty = "none"
try:
    tty = os.ttyname(0)
except OSError:
    pass
sid = str(os.getsid(0))
state = os.path.join(STATE_DIR, (tty + "-sid" + sid).replace("/", "_"))

if len(sys.argv) > 1 and sys.argv[1] in ("-k", "-K"):
    flag = sys.argv[1]
    env_count = len([name for name in os.environ if name not in PLATFORM_ENV])
    log("clear %s %s %s env=%d" % (flag, tty, sid, env_count))
    status = on_clear()
    if status != 0:
        sys.exit(status)
    if flag == "-K":
        for name in os.listdir(STATE_DIR):
            ticket = os.path.join(STATE_DIR, name)
            try:
                os.remove(ticket)
            except FileNotFoundError:
                pass
    else:
        try:
            os.remove(state)
        except FileNotFoundError:
            pass
    sys.exit(0)

if os.path.exists(state):
    log("cached %s %s" % (tty, sid))
    print("FAKE_SUDO_CACHED")
    sys.exit(0)

with open(state, "w") as handle:
    handle.write("%s %s\n" % (tty, sid))
log("command %s %s" % (tty, sid))
print("FAKE_SUDO_PROMPT")
"#;

    /// Whether the screen's last non-empty line ends in a prompt sigil.
    fn prompt_shaped(text: &str) -> bool {
        let Some(last) = text.lines().rev().find(|line| !line.trim().is_empty()) else {
            return false;
        };
        last.trim_end()
            .chars()
            .last()
            .is_some_and(|sigil| matches!(sigil, '$' | '#' | '%' | '>' | '❯' | 'λ'))
    }

    /// Wait until the terminal is quiet at a prompt-shaped last line: the
    /// shell is ready for the next command and the screen has settled.
    pub(crate) async fn wait_for_shell(entry: &TerminalEntry) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let state = entry.terminal.state();
            let screen = entry.terminal.screen().text;
            if !state.running && prompt_shaped(&screen) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the shell never settled at its prompt: {state:?}; screen {screen:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Wait until the terminal's exit stream fires.
    pub(crate) async fn wait_for_exit(entry: &TerminalEntry) {
        let mut exit = entry.terminal.exit_stream();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            if *exit.borrow() {
                return;
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(
                !left.is_zero(),
                "the terminal's shell never exited; alive={}",
                entry.terminal.is_alive()
            );
            let _ = tokio::time::timeout(left, exit.changed()).await;
        }
    }

    pub(crate) async fn wait_for_log(path: &Path, lines: usize) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let count = std::fs::read_to_string(path).map_or(0, |text| text.lines().count());
            if count >= lines {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the sudo log never reached {lines} lines: {:?}",
                std::fs::read_to_string(path)
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub(crate) async fn wait_for_screen(entry: &TerminalEntry, needle: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !entry.terminal.screen().text.contains(needle) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the terminal never showed {needle:?}: {:?}",
                entry.terminal.screen().text
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_capture::WarnedEvents;
    use crate::workspace::testing::test_terminal_path;
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;

    async fn hand_off(
        workspace: &Arc<Workspace>,
        slot: &SessionSlot,
        entry: &TerminalEntry,
        ending: HandOffEnding,
    ) -> bool {
        let (id, answer) = workspace
            .register_terminal_hand_off(slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let resolved = workspace.resolve_terminal_hand_off(
            id,
            slot,
            forge_primitives::terminal::TerminalHandOffAnswer {
                ending,
                source: forge_primitives::browser::HandOffSource::Unstated,
                client: None,
            },
        );
        if resolved {
            let _ending = answer.await.expect("an ending");
        }
        resolved
    }

    /// Wait until the clearing mark ends after an ending landed: the mark is
    /// cleared after the wake, so a query made the moment the ending arrives
    /// may still read held.
    async fn wait_unheld(workspace: &Arc<Workspace>, slot: &SessionSlot) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while workspace.terminal_held(slot) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the clearing mark never ended after the ending landed"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Prime the fake sudo's timestamp for this terminal's tty: types
    /// `sudo true` into the terminal, then waits for the log line and the
    /// shell to settle.
    async fn prime_sudo(entry: &TerminalEntry, log: &Path) {
        test_support::wait_for_shell(entry).await;
        entry.terminal.write_text("sudo true\r").expect("type sudo");
        test_support::wait_for_log(log, 1).await;
        test_support::wait_for_shell(entry).await;
        assert!(
            std::fs::read_to_string(log)
                .expect("log")
                .lines()
                .next()
                .is_some_and(|l| l.starts_with("command ")),
            "the primed command logged its timestamp: {:?}",
            std::fs::read_to_string(log)
        );
    }

    /// Resolve a parked hand-off on a plain thread with a capturing
    /// subscriber, so the warn it logs is captured: the plain thread has no
    /// tokio runtime current, so the finish runs inline under this subscriber.
    fn resolve_capturing(
        workspace: &Arc<Workspace>,
        id: uuid::Uuid,
        slot: &SessionSlot,
        ending: HandOffEnding,
    ) -> (bool, WarnedEvents) {
        let captured = WarnedEvents::default();
        let subscriber = tracing_subscriber::layer::SubscriberExt::with(
            tracing_subscriber::Registry::default(),
            captured.clone(),
        );
        let workspace = Arc::clone(workspace);
        let slot = slot.clone();
        let resolved = std::thread::spawn(move || {
            tracing::subscriber::with_default(subscriber, || {
                workspace.resolve_terminal_hand_off(
                    id,
                    &slot,
                    TerminalHandOffAnswer {
                        ending,
                        source: forge_primitives::browser::HandOffSource::Unstated,
                        client: None,
                    },
                )
            })
        })
        .join()
        .expect("the resolve thread joins");
        (resolved, captured)
    }

    /// Close a seat's terminal on a plain thread with a capturing subscriber,
    /// so the close teardown's warning is captured inline: the plain thread has
    /// no tokio runtime current, so the finish runs under this subscriber.
    fn close_capturing(workspace: &Arc<Workspace>, slot: &SessionSlot) -> WarnedEvents {
        let captured = WarnedEvents::default();
        let subscriber = tracing_subscriber::layer::SubscriberExt::with(
            tracing_subscriber::Registry::default(),
            captured.clone(),
        );
        let workspace = Arc::clone(workspace);
        let slot = slot.clone();
        std::thread::spawn(move || {
            tracing::subscriber::with_default(subscriber, || {
                workspace.close_terminal(&slot);
            });
        })
        .join()
        .expect("the close thread joins");
        captured
    }

    /// **One sudo approval is one action.** Every hand-off ending clears the
    /// cached sudo tickets before resolution returns, so a second
    /// sudo command prompts again instead of running on the first unlock.
    #[tokio::test]
    async fn every_hand_off_ending_clears_the_sudo_timestamp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        test_support::wait_for_shell(&entry).await;
        let mut lines = 0usize;
        for ending in [
            HandOffEnding::Done,
            HandOffEnding::NotNow,
            HandOffEnding::Feedback,
            HandOffEnding::Abandoned,
        ] {
            entry.terminal.write_text("sudo true\r").expect("type sudo");
            test_support::wait_for_log(&log, lines + 1).await;
            test_support::wait_for_shell(&entry).await;
            assert!(
                !entry.terminal.screen().text.contains("FAKE_SUDO_CACHED"),
                "sudo ran on a cached timestamp before the hand-off ({ending:?})"
            );
            lines += 1;
            assert!(hand_off(&workspace, &slot, &entry, ending).await);
            let text = std::fs::read_to_string(&log).expect("the sudo log");
            let recorded: Vec<&str> = text.lines().collect();
            assert_eq!(recorded.len(), lines + 1, "resolution ran sudo -K once ({ending:?})");
            assert!(
                recorded[lines].starts_with("clear -K "),
                "the hand-off ran sudo -K ({ending:?}): {}",
                recorded[lines]
            );
            lines += 1;
        }
        assert!(
            !entry.terminal.screen().text.contains("FAKE_SUDO_CACHED"),
            "no sudo command ran on a cached timestamp"
        );
        assert!(
            std::fs::read_to_string(&log)
                .expect("log")
                .lines()
                .all(|line| !line.starts_with("cached ")),
            "no invocation found a cached timestamp"
        );
        workspace.close_terminal(&slot);
    }

    /// **The hand-off clear is `sudo -K` from the server and removes every
    /// cached sudo credential**: a record another session cached goes too,
    /// not only the seat tty's own.
    #[tokio::test]
    async fn the_hand_off_clear_removes_every_cached_sudo_timestamp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let foreign = dir.path().join("state").join("other-tty-sid999");
        std::fs::write(&foreign, b"other tty 999\n").expect("write the foreign ticket");
        assert!(hand_off(&workspace, &slot, &entry, HandOffEnding::Done).await);
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "one command and one clear ran: {text}");
        assert!(
            lines[1].starts_with("clear -K none "),
            "the clear ran with null stdin so the tty is none: {text}"
        );
        assert!(lines[1].ends_with(" env=0"), "the clear ran with an empty environment: {text}");
        let remaining = std::fs::read_dir(dir.path().join("state"))
            .expect("state dir")
            .filter_map(Result::ok)
            .count();
        assert_eq!(remaining, 0, "every cached sudo ticket was cleared: {text}");
        workspace.close_terminal(&slot);
    }

    /// **The clear runs from the server, not typed into the shell**: one
    /// `sudo -K` removes the cached ticket and the shell's screen is untouched.
    #[tokio::test]
    async fn the_sudo_clear_runs_from_the_server_and_types_nothing_into_the_shell() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let before = entry.terminal.screen().text;
        assert!(hand_off(&workspace, &slot, &entry, HandOffEnding::Done).await);
        // A quiet window after the resolution lets any stray byte the clear wrote reach the screen before the comparison.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let after = entry.terminal.screen().text;
        assert_eq!(before, after, "the clear typed nothing into the shell");
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "exactly one command and one clear ran: {text}");
        assert!(lines[1].starts_with("clear -K "), "the server ran sudo -K: {text}");
        let remaining = std::fs::read_dir(dir.path().join("state")).expect("state dir").count();
        assert_eq!(remaining, 0, "the cached approval is gone: {text}");
        workspace.close_terminal(&slot);
    }

    /// **The clear lands before the waiter is woken**, so the agent's next
    /// sudo command cannot run between the ending and the clear.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_clear_lands_before_the_waiter_is_woken() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Slow);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let state_dir = dir.path().join("state");
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let checker = tokio::spawn(async move {
            let ending = answer.await.expect("an ending");
            let remaining = std::fs::read_dir(&state_dir).expect("state dir").count();
            (ending, remaining)
        });
        assert!(workspace.resolve_terminal_hand_off(
            id,
            &slot,
            forge_primitives::terminal::TerminalHandOffAnswer {
                ending: HandOffEnding::Done,
                source: forge_primitives::browser::HandOffSource::Unstated,
                client: None,
            },
        ));
        let (ending, remaining) = checker.await.expect("joins");
        assert_eq!(ending, HandOffEnding::Done);
        assert_eq!(remaining, 0, "the timestamp was gone before the waiter woke");
        workspace.close_terminal(&slot);
    }

    /// **A candidate that cannot execute falls through to the next
    /// executable `sudo` on the seat PATH**, like execvp's search.
    #[tokio::test]
    async fn a_candidate_that_cannot_execute_falls_through_to_the_next_sudo() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let broken = dir.path().join("broken");
        std::fs::create_dir_all(&broken).expect("broken dir");
        let path = env.get("PATH").cloned().expect("fake PATH");
        env.insert("PATH".to_owned(), format!("{}:{path}", broken.display()));
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        // The shell primes through the fake sudo while the earlier PATH
        // entry is still an empty directory; the broken executable is put
        // there before the clear resolves.
        prime_sudo(&entry, &log).await;
        let decoy = broken.join("sudo");
        std::fs::write(&decoy, "#!/nonexistent/forge-test-interpreter\nexit 0\n")
            .expect("broken sudo");
        let mut perms = std::fs::metadata(&decoy).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&decoy, perms).expect("chmod");
        assert!(hand_off(&workspace, &slot, &entry, HandOffEnding::Done).await);
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "the executable sudo after the broken one cleared: {text}");
        assert!(lines[1].starts_with("clear -K "), "{text}");
        workspace.close_terminal(&slot);
    }

    /// **When every candidate fails to start, the warn joins the spawn error
    /// with the missing-sudo sentence** naming the seat PATH that was
    /// searched.
    #[tokio::test]
    async fn an_unstartable_sudo_candidate_warns_with_the_missing_sudo_sentence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let broken = dir.path().join("broken");
        std::fs::create_dir_all(&broken).expect("broken dir");
        let decoy = broken.join("sudo");
        std::fs::write(&decoy, "#!/nonexistent/forge-test-interpreter\nexit 0\n")
            .expect("broken sudo");
        let mut perms = std::fs::metadata(&decoy).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&decoy, perms).expect("chmod");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).expect("home dir");
        let env = HashMap::from([
            ("HOME".to_owned(), home.display().to_string()),
            ("PATH".to_owned(), broken.display().to_string()),
        ]);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        test_support::wait_for_shell(&entry).await;
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let (resolved, captured) = resolve_capturing(&workspace, id, &slot, HandOffEnding::Done);
        assert!(resolved, "resolution still lands");
        assert_eq!(answer.await.expect("an ending"), HandOffEnding::Done);
        assert!(
            captured.warns("terminal_sudo_timestamp_clear_failed"),
            "the unstartable sudo warned at WARN: {:?}",
            captured.events()
        );
        let fields = captured
            .fields_for("terminal_sudo_timestamp_clear_failed")
            .expect("the failed clear warned");
        assert!(fields.contains("-K could not start"), "the spawn error is named: {fields}");
        assert!(
            fields.contains("; sudo was not found on the seat's PATH"),
            "the missing-sudo sentence is joined after the error: {fields}"
        );
        assert!(fields.contains(&broken.display().to_string()), "the seat PATH is named: {fields}");
        workspace.close_terminal(&slot);
    }

    /// **One `sudo -K` candidate is bounded, capped and classified**: stderr
    /// is drained lossily and truncated with a marker, exit statuses 126/127
    /// and a spawn failure are `NotExecutable`, other failures are `Failed`,
    /// and a descendant left holding stderr after the child exits is killed
    /// so the clear returns promptly.
    #[test]
    fn a_sudo_clear_reports_stderr_and_classifies_exit_statuses() {
        let dir = tempfile::tempdir().expect("tempdir");
        let write_script = |path: &Path, body: &str| {
            std::fs::write(path, body).expect("write script");
            let mut perms = std::fs::metadata(path).expect("metadata").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(path, perms).expect("chmod");
        };
        // **Warm the script inode once**: macOS checks a newly created
        // executable on first run, slow enough under parallel test load to
        // press the 2 s clear bound before the script's own behaviour runs.
        // One shell script dispatches on its invoked name, and hard links
        // share the warmed inode.
        let warm = |path: &Path| {
            let _ = std::process::Command::new(path)
                .arg("-K")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        };
        let failed = |result: Result<(), SudoClearRunError>| match result {
            Err(SudoClearRunError::Failed(error)) => error,
            Err(SudoClearRunError::NotExecutable(error)) => {
                panic!("expected Failed, got NotExecutable({error})")
            }
            Ok(()) => panic!("expected Failed, got Ok"),
        };
        let not_executable = |result: Result<(), SudoClearRunError>| match result {
            Err(SudoClearRunError::NotExecutable(error)) => error,
            Err(SudoClearRunError::Failed(error)) => {
                panic!("expected NotExecutable, got Failed({error})")
            }
            Ok(()) => panic!("expected NotExecutable, got Ok"),
        };

        let pid_file = dir.path().join("descendant.pid");
        let timeout_pid_file = dir.path().join("timeout-descendant.pid");
        let driver = dir.path().join("driver");
        write_script(
            &driver,
            &format!(
                "#!/bin/sh\n\
                 case \"$0\" in\n\
                 *with-stderr) echo boom >&2; exit 1 ;;\n\
                 *without-stderr) exit 1 ;;\n\
                 *invalid-utf8) printf 'prefix\\377\\376suffix' >&2; exit 1 ;;\n\
                 *exit-126) exit 126 ;;\n\
                 *exit-127) exit 127 ;;\n\
                 *truncating) i=0; while [ \"$i\" -lt 2000 ]; do \
                 printf '%%0127d\\n' 0 >&2; i=$((i + 1)); done; exit 1 ;;\n\
                 *timeout-descendant) /bin/sleep 10 & echo $! > \"{}\"; sleep 5 ;;\n\
                 *descendant) sleep 5 & echo $! > \"{}\"; exit 0 ;;\n\
                 esac\n\
                 exit 0\n",
                timeout_pid_file.display(),
                pid_file.display()
            ),
        );
        warm(&driver);
        let link = |name: &str| {
            let path = dir.path().join(name);
            std::fs::hard_link(&driver, &path).expect("hard link script");
            path
        };

        let with_stderr = link("with-stderr");
        let error = failed(run_sudo_clear_all(&with_stderr));
        assert!(error.contains("-K exited with status 1: boom"), "{error}");

        let without_stderr = link("without-stderr");
        let error = failed(run_sudo_clear_all(&without_stderr));
        assert!(error.ends_with("-K exited with status 1"), "{error}");

        let invalid_utf8 = link("invalid-utf8");
        let error = failed(run_sudo_clear_all(&invalid_utf8));
        assert!(
            error.contains("-K exited with status 1: prefix\u{FFFD}\u{FFFD}suffix"),
            "invalid UTF-8 stderr was kept lossily: {error}"
        );

        for (name, status) in [("exit-126", 126), ("exit-127", 127)] {
            let path = link(name);
            let error = not_executable(run_sudo_clear_all(&path));
            assert!(error.contains(&format!("-K exited with status {status}")), "{error}");
        }

        let bad_shebang = dir.path().join("bad-shebang");
        write_script(&bad_shebang, "#!/nonexistent/forge-test-interpreter\nexit 0\n");
        let error = not_executable(run_sudo_clear_all(&bad_shebang));
        assert!(error.contains("-K could not start"), "{error}");

        let truncating = link("truncating");
        let truncating_started = Instant::now();
        let error = failed(run_sudo_clear_all(&truncating));
        let truncating_elapsed = truncating_started.elapsed();
        assert!(
            truncating_elapsed < Duration::from_millis(1500),
            "the truncating clear drained stderr while waiting for exit: {truncating_elapsed:?}"
        );
        let prefix = format!("{} -K exited with status 1: ", truncating.display());
        let stderr = error.strip_prefix(&prefix).expect("the exit status and stderr suffix");
        assert!(stderr.ends_with("(stderr truncated)"), "{stderr}");
        assert!(
            stderr.len() <= SUDO_CLEAR_STDERR_MAX + "\n(stderr truncated)".len(),
            "stderr was capped: {} bytes",
            stderr.len()
        );

        let descendant = link("descendant");
        let started = Instant::now();
        if let Err(error) = run_sudo_clear_all(&descendant) {
            let message = match error {
                SudoClearRunError::NotExecutable(message) | SudoClearRunError::Failed(message) => {
                    message
                }
            };
            panic!("the clear should succeed despite its descendant: {message}");
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "the descendant did not hold the clear past the timeout: {elapsed:?}"
        );
        let descendant_pid = std::fs::read_to_string(&pid_file)
            .expect("the descendant pid")
            .trim()
            .parse::<i32>()
            .expect("a pid");
        let descendant_pid = Pid::from_raw(descendant_pid).expect("a process id");
        let deadline = Instant::now() + Duration::from_secs(2);
        while rustix::process::test_kill_process(descendant_pid).is_ok()
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        let gone = rustix::process::test_kill_process(descendant_pid).is_err();
        if !gone {
            let _ = rustix::process::kill_process(descendant_pid, Signal::KILL);
        }
        assert!(gone, "the descendant holding stderr was killed with the group");

        let timeout_descendant = link("timeout-descendant");
        let error = failed(run_sudo_clear_all(&timeout_descendant));
        assert!(error.contains("-K did not answer within 2s"), "{error}");
        let timeout_pid = std::fs::read_to_string(&timeout_pid_file)
            .expect("the timeout descendant pid")
            .trim()
            .parse::<i32>()
            .ok()
            .and_then(Pid::from_raw)
            .expect("a process id");
        let deadline = Instant::now() + Duration::from_secs(1);
        while rustix::process::test_kill_process(timeout_pid).is_ok() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let gone = rustix::process::test_kill_process(timeout_pid).is_err();
        if !gone {
            let _ = rustix::process::kill_process(timeout_pid, Signal::KILL);
        }
        assert!(gone, "the timed-out clear's descendant was killed with the group");
    }

    /// **A descendant that escapes the clear's process group and holds the
    /// stderr pipe open does not hold the clear past its deadline**: the
    /// parent exits 0 at once and the clear returns Ok within its bound
    /// rather than waiting for EOF. The escaped descendant is unreachable by
    /// the production process-group kill and survives the clear; the test
    /// kills it in its own cleanup.
    #[test]
    fn an_escaped_descendant_holding_stderr_does_not_hold_the_clear_past_its_deadline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("escaped.pid");
        let python = test_support::host_python3().expect("host python3");
        let script = dir.path().join("escaped");
        std::fs::write(
            &script,
            format!(
                "#!{}\nimport os, subprocess, sys\nif os.environ.get(\"FORGE_SUDO_WARM\"):\n    sys.exit(0)\nchild = subprocess.Popen([\"/bin/sleep\", \"4\"], start_new_session=True)\nwith open({}, \"w\") as handle:\n    handle.write(str(child.pid))\n",
                python.display(),
                test_support::python_literal(&pid_file.display().to_string())
            ),
        )
        .expect("write script");
        let mut perms = std::fs::metadata(&script).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).expect("chmod");
        // **Warm the script's inode**: macOS's first-run validation of a new
        // executable path takes about half a second, and the marker keeps
        // this warm run from spawning a second child.
        let _ = std::process::Command::new(&script)
            .arg("-K")
            .env("FORGE_SUDO_WARM", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let started = Instant::now();
        let result = run_sudo_clear_all(&script);
        let elapsed = started.elapsed();
        let escaped_pid = std::fs::read_to_string(&pid_file)
            .expect("the escaped child's pid")
            .trim()
            .parse::<i32>()
            .ok()
            .and_then(Pid::from_raw);
        if let Some(pid) = escaped_pid {
            let _ = rustix::process::kill_process(pid, Signal::KILL);
        }
        if let Err(error) = result {
            let message = match error {
                SudoClearRunError::NotExecutable(message) | SudoClearRunError::Failed(message) => {
                    message
                }
            };
            panic!("the clear should succeed despite its escaped descendant: {message}");
        }
        assert!(
            elapsed < SUDO_CLEAR_TIMEOUT + Duration::from_millis(800),
            "the escaped descendant did not hold the clear past its bound: {elapsed:?}"
        );
    }

    /// **`run_terminal_work` still runs its work when the current tokio
    /// runtime is shutting down**: a refusing blocking pool drops the task
    /// without running it, and the drop-guard fallback runs the work instead
    /// of stranding the clearing mark or the waiter.
    #[test]
    fn run_terminal_work_runs_when_the_runtime_is_shutting_down() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().expect("a runtime");
        let handle = runtime.handle().clone();
        let _entered = handle.enter();
        runtime.shutdown_background();
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        run_terminal_work(move || flag.store(true, Ordering::SeqCst));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ran.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "the work never ran on a shutting-down runtime");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// **A `WorkFallback` dropped before the worker ran the work runs it
    /// exactly once**: a blocking task cancelled by runtime shutdown drops
    /// its closure unrun, and the guard takes the remaining work from the
    /// shared slot; a second drop after the work was taken does nothing.
    #[test]
    fn work_fallback_runs_unrun_work_once() {
        let ran = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&ran);
        let slot = Arc::new(Mutex::new(Some(move || {
            count.fetch_add(1, Ordering::SeqCst);
        })));
        drop(WorkFallback { slot: Arc::clone(&slot) });
        assert_eq!(ran.load(Ordering::SeqCst), 1, "the dropped guard ran the work");
        drop(WorkFallback { slot });
        assert_eq!(ran.load(Ordering::SeqCst), 1, "the work ran only once");
    }

    /// **The stderr reader stops at its deadline while the write end is
    /// still open**: the configured non-blocking pipe returns the captured
    /// bytes and then `WouldBlock`, and the drain returns by the deadline
    /// instead of blocking until the writer closes.
    #[test]
    fn the_stderr_reader_stops_at_its_deadline_with_the_pipe_still_open() {
        use std::io::Write as _;
        let (reader, mut writer) = std::os::unix::net::UnixStream::pair().expect("a socket pair");
        configure_stderr_pipe(&reader).expect("the pipe becomes non-blocking");
        assert!(
            rustix::fs::fcntl_getfl(&reader)
                .expect("read the pipe flags")
                .contains(rustix::fs::OFlags::NONBLOCK),
            "the configured pipe is non-blocking"
        );
        writer.write_all(b"boom\n").expect("write stderr");
        let started = Instant::now();
        let (stderr, truncated) = drain_sudo_stderr(reader, started + Duration::from_millis(120));
        let elapsed = started.elapsed();
        assert_eq!(stderr, "boom");
        assert!(!truncated, "short stderr was not truncated");
        assert!(
            elapsed >= Duration::from_millis(100),
            "the reader waited for the open write end until its deadline: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "the reader returned promptly at its deadline: {elapsed:?}"
        );
        drop(writer);
    }

    /// **Only absolute, regular, executable, control-character-free candidates are searched.**
    #[test]
    fn sudo_candidates_keeps_only_absolute_executable_regular_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let good = dir.path().join("good");
        let noexec = dir.path().join("noexec");
        let notfile = dir.path().join("notfile");
        let newline = dir.path().join("new\nline");
        let control = dir.path().join("ctrl\tchar");
        let absent = dir.path().join("absent");
        for entry in [&good, &noexec, &notfile, &newline, &control] {
            std::fs::create_dir_all(entry).expect("bin dir");
        }
        let exec_candidate = good.join("sudo");
        std::fs::write(&exec_candidate, "#!/bin/sh\nexit 0\n").expect("sudo");
        let mut perms = std::fs::metadata(&exec_candidate).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&exec_candidate, perms).expect("chmod");
        let non_exec = noexec.join("sudo");
        std::fs::write(&non_exec, "#!/bin/sh\nexit 0\n").expect("sudo");
        let mut perms = std::fs::metadata(&non_exec).expect("metadata").permissions();
        perms.set_mode(0o644);
        std::fs::set_permissions(&non_exec, perms).expect("chmod");
        std::fs::create_dir_all(notfile.join("sudo")).expect("directory named sudo");
        for dir in [&newline, &control] {
            let candidate = dir.join("sudo");
            std::fs::write(&candidate, "#!/bin/sh\nexit 0\n").expect("sudo");
            let mut perms = std::fs::metadata(&candidate).expect("metadata").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&candidate, perms).expect("chmod");
        }
        let path = format!(
            "relative:{}::{}:{}:{}:{}:{}:{}",
            noexec.display(),
            notfile.display(),
            absent.display(),
            newline.display(),
            control.display(),
            good.display(),
            good.display()
        );
        assert_eq!(sudo_candidates(Some(&path)), vec![exec_candidate]);
        assert!(sudo_candidates(None).is_empty());
        assert_eq!(
            missing_sudo_error(None),
            "sudo was not found on the seat's PATH (the seat env carries no PATH)"
        );
    }

    /// **A quoted fake-sudo root still produces a script Python parses and
    /// runs**: the baked log, state and gate paths are escaped literals.
    #[test]
    fn a_quoted_fake_sudo_root_still_produces_a_runnable_script() {
        let dir = tempfile::Builder::new().prefix("forge-sudo-\"q\"-").tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let path = env.get("PATH").cloned().expect("fake PATH");
        let bin = path.split(':').next().expect("fake bin dir");
        let sudo = Path::new(bin).join("sudo");
        let status = std::process::Command::new(&sudo)
            .arg("-K")
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run the fake sudo");
        assert!(status.success(), "the fake sudo script parsed and ran: {status:?}");
        let log = std::fs::read_to_string(dir.path().join("sudo.log")).expect("the sudo log");
        assert!(log.starts_with("clear -K "), "the fake sudo logged the clear: {log}");
    }

    /// **A seat PATH with only relative entries never resolves** and never
    /// falls back to the server's PATH; the clear fails open with the warn.
    #[tokio::test]
    async fn a_seat_path_with_only_relative_entries_fails_open_without_server_fallback() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).expect("home dir");
        let env = HashMap::from([
            ("HOME".to_owned(), home.display().to_string()),
            ("PATH".to_owned(), "relative-bin:./bin:../bin".to_owned()),
        ]);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        test_support::wait_for_shell(&entry).await;
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("park");
        let (resolved, captured) = resolve_capturing(&workspace, id, &slot, HandOffEnding::Done);
        assert!(resolved, "resolution still lands");
        assert_eq!(answer.await.expect("an ending"), HandOffEnding::Done);
        assert!(
            captured.warns("terminal_sudo_timestamp_clear_failed"),
            "a relative-only seat PATH warned: {:?}",
            captured.events()
        );
        let fields = captured
            .fields_for("terminal_sudo_timestamp_clear_failed")
            .expect("the failed clear warned");
        assert!(fields.contains("seat=TestOrg/proj/orchestrator"), "{fields}");
        assert!(fields.contains(&format!("terminal={}", entry.id)), "{fields}");
        assert!(
            fields.contains("sudo was not found on the seat's PATH"),
            "the warn names the missing sudo: {fields}"
        );
        assert!(
            fields.contains("relative-bin:./bin:../bin"),
            "the warn names the seat PATH that was searched: {fields}"
        );
        workspace.close_terminal(&slot);
    }

    /// **Resolution does not block its runtime worker on the clear**, stays
    /// held while the clear is in flight, and refuses a second resolve of
    /// the same id.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn resolution_offloads_the_clear_and_holds_the_seat_until_it_lands() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Gated);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let gate = dir.path().join("gate");
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let answer_value = || TerminalHandOffAnswer {
            ending: HandOffEnding::Done,
            source: forge_primitives::browser::HandOffSource::Unstated,
            client: None,
        };
        let resolve_handle = {
            let workspace = Arc::clone(&workspace);
            let slot = slot.clone();
            let answer = answer_value();
            tokio::task::spawn_blocking(move || {
                workspace.resolve_terminal_hand_off(id, &slot, answer)
            })
        };
        let resolved = tokio::time::timeout(Duration::from_secs(2), resolve_handle)
            .await
            .expect("resolve returned without waiting for the clear")
            .expect("the resolve task joins");
        assert!(resolved, "the park resolved");
        assert!(
            !workspace.resolve_terminal_hand_off(id, &slot, answer_value()),
            "a second resolve of the same id is refused once the park left"
        );
        assert!(
            workspace.terminal_held(&slot),
            "the clear blocked on the gate keeps the seat held"
        );
        assert!(!gate.exists(), "the gate is created after the held check");
        std::fs::write(&gate, b"go").expect("release the clear");
        let ending = tokio::time::timeout(Duration::from_secs(5), answer)
            .await
            .expect("the ending arrives once the gate opens")
            .expect("an ending");
        assert_eq!(ending, HandOffEnding::Done);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while workspace.terminal_held(&slot) {
            assert!(tokio::time::Instant::now() < deadline, "the clear's end releases the seat");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        assert!(
            text.lines().any(|line| line.starts_with("clear -K ")),
            "the gated clear ran: {text}"
        );
        workspace.close_terminal(&slot);
    }

    /// **A hung sudo clear is bounded**: the `sudo -K` child times out after
    /// 2 s, warns fail-open, and resolution still lands.
    #[tokio::test]
    async fn a_hung_sudo_clear_times_out_bounded_and_resolution_still_lands() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Hung);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let started = Instant::now();
        let (resolved, captured) = resolve_capturing(&workspace, id, &slot, HandOffEnding::Done);
        let elapsed = started.elapsed();
        assert!(resolved, "resolution still lands");
        assert_eq!(answer.await.expect("an ending"), HandOffEnding::Done);
        assert!(
            elapsed >= Duration::from_secs(2) && elapsed < Duration::from_secs(4),
            "the clear wait was bounded by the 2 s timeout: {elapsed:?}"
        );
        assert!(
            captured.warns("terminal_sudo_timestamp_clear_failed"),
            "the timed-out clear warned at WARN: {:?}",
            captured.events()
        );
        let fields = captured
            .fields_for("terminal_sudo_timestamp_clear_failed")
            .expect("the timed-out clear warned");
        assert!(fields.contains("seat=TestOrg/proj/orchestrator"), "{fields}");
        assert!(fields.contains(&format!("terminal={}", entry.id)), "{fields}");
        assert!(fields.contains("-K did not answer within 2s"), "{fields}");
        // **The hung child is killed, not left running**: the fake hung clear
        // would delete its tickets at 3 s, so an unkilled child would clear
        // the ticket afterward.
        let settle = Duration::from_millis(3_200);
        let wait = settle.saturating_sub(started.elapsed());
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        let remaining = std::fs::read_dir(dir.path().join("state"))
            .expect("state dir")
            .filter_map(Result::ok)
            .count();
        assert_eq!(remaining, 1, "the timed-out clear left the cached ticket in place");
        workspace.close_terminal(&slot);
    }

    /// **A failing or missing sudo never fails the hand-off.** The clear
    /// warns at WARN with the event, seat, terminal and error; resolution
    /// still succeeds and the terminal stays usable.
    #[tokio::test]
    async fn a_failed_sudo_clear_does_not_fail_the_hand_off_resolution() {
        for arm in 0..3 {
            let dir = tempfile::tempdir().expect("tempdir");
            let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
            let slot = SessionSlot::orchestrator("TestOrg", "proj");
            let env = match arm {
                0 => test_support::fake_sudo_env(dir.path(), test_support::Clear::Fails),
                1 => {
                    let empty = dir.path().join("empty");
                    let home = dir.path().join("home");
                    std::fs::create_dir_all(&empty).expect("empty dir");
                    std::fs::create_dir_all(&home).expect("home dir");
                    HashMap::from([
                        ("HOME".to_owned(), home.display().to_string()),
                        ("PATH".to_owned(), empty.display().to_string()),
                    ])
                }
                _ => {
                    let home = dir.path().join("home");
                    std::fs::create_dir_all(&home).expect("home dir");
                    HashMap::from([
                        ("HOME".to_owned(), home.display().to_string()),
                        ("PATH".to_owned(), String::new()),
                    ])
                }
            };
            workspace.seed_test_project_with_env("proj", "/tmp", env);
            let entry = workspace.terminal_for(&slot).expect("a terminal");
            if arm == 0 {
                // **Warm the fake sudo script**: its first execution on a fresh
                // path is slow enough to press the 2 s clear bound under load,
                // and this arm measures the clear's own failure.
                let log = dir.path().join("sudo.log");
                prime_sudo(&entry, &log).await;
            } else {
                test_support::wait_for_shell(&entry).await;
            }
            let (id, answer) = workspace
                .register_terminal_hand_off(&slot, entry.id, "the sudo password")
                .expect("a hand-off parks");
            let (resolved, captured) =
                resolve_capturing(&workspace, id, &slot, HandOffEnding::Done);
            assert!(resolved, "resolution still lands (arm {arm})");
            assert_eq!(answer.await.expect("an ending"), HandOffEnding::Done);
            assert!(
                captured.warns("terminal_sudo_timestamp_clear_failed"),
                "the failed clear warned at WARN (arm {arm}): {:?}",
                captured.events()
            );
            let fields = captured
                .fields_for("terminal_sudo_timestamp_clear_failed")
                .expect("the failed clear warned");
            assert!(fields.contains("seat=TestOrg/proj/orchestrator"), "{fields}");
            assert!(fields.contains(&format!("terminal={}", entry.id)), "{fields}");
            assert!(fields.contains("error="), "{fields}");
            let detail = if arm == 0 {
                "-K exited with status 1: fake sudo refused to clear"
            } else {
                "sudo was not found"
            };
            assert!(
                fields.contains(detail),
                "the warn carries sudo's stderr or the missing-sudo error (arm {arm}): {fields}"
            );
            if arm == 0 {
                assert!(
                    fields.contains("cached sudo credentials"),
                    "the warn message body is captured: {fields}"
                );
            }
            entry.terminal.write_text("echo STILL_ALIVE_$((6*7))\r").expect("a write");
            test_support::wait_for_screen(&entry, "STILL_ALIVE_42").await;
            workspace.close_terminal(&slot);
        }
    }

    /// **A dead terminal's cached tickets still clear**: the clear runs from
    /// the server through the park's captured seat PATH, and resolution
    /// still lands without a failed-clear warning.
    #[tokio::test]
    async fn clearing_on_a_dead_terminal_still_clears_the_cached_tickets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        entry.terminal.write_text("exit\r").expect("exit the shell");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while entry.terminal.is_alive() {
            assert!(tokio::time::Instant::now() < deadline, "the shell never exited");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let (resolved, captured) = resolve_capturing(&workspace, id, &slot, HandOffEnding::Done);
        assert!(resolved);
        assert_eq!(answer.await.expect("an ending"), HandOffEnding::Done);
        assert!(
            !captured.warns("terminal_sudo_timestamp_clear_failed"),
            "a dead terminal's clear must not warn: {:?}",
            captured.events()
        );
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "the dead terminal's cached tickets were cleared: {text}");
        assert!(lines[1].starts_with("clear -K "), "the clear ran sudo -K: {text}");
        let remaining = std::fs::read_dir(dir.path().join("state"))
            .expect("state dir")
            .filter_map(Result::ok)
            .count();
        assert_eq!(remaining, 0, "every cached sudo ticket was cleared: {text}");
        workspace.close_terminal(&slot);
    }

    /// **A failed clear on a dead terminal still warns**: the clear runs from
    /// the server through the park's captured seat PATH, fails, and the warn
    /// carries the seat, terminal and sudo error while resolution still lands.
    #[tokio::test]
    async fn a_failed_clear_on_a_dead_terminal_still_warns() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Fails);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        entry.terminal.write_text("exit\r").expect("exit the shell");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while entry.terminal.is_alive() {
            assert!(tokio::time::Instant::now() < deadline, "the shell never exited");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let (resolved, captured) = resolve_capturing(&workspace, id, &slot, HandOffEnding::Done);
        assert!(resolved);
        assert_eq!(answer.await.expect("an ending"), HandOffEnding::Done);
        assert!(
            captured.warns("terminal_sudo_timestamp_clear_failed"),
            "a dead terminal's failed clear must warn: {:?}",
            captured.events()
        );
        let fields = captured
            .fields_for("terminal_sudo_timestamp_clear_failed")
            .expect("the failed clear warned");
        assert!(fields.contains("seat=TestOrg/proj/orchestrator"), "{fields}");
        assert!(fields.contains(&format!("terminal={}", entry.id)), "{fields}");
        assert!(
            fields.contains("-K exited with status 1: fake sudo refused to clear"),
            "the warn carries the clear failure: {fields}"
        );
        workspace.close_terminal(&slot);
    }

    /// **A shell exit during the clear is gated, so the overlap is proven**:
    /// the clear is held on the gate while the shell exits, then released, so
    /// the resolution lands without the failed-clear warning and the cached
    /// ticket is gone.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_shell_exit_during_the_sudo_clear_still_resolves_without_warning() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Gated);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let gate = dir.path().join("gate");
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let captured = WarnedEvents::default();
        let subscriber = tracing_subscriber::layer::SubscriberExt::with(
            tracing_subscriber::Registry::default(),
            captured.clone(),
        );
        let resolver = {
            let workspace = Arc::clone(&workspace);
            let slot = slot.clone();
            std::thread::spawn(move || {
                tracing::subscriber::with_default(subscriber, || {
                    workspace.resolve_terminal_hand_off(
                        id,
                        &slot,
                        TerminalHandOffAnswer {
                            ending: HandOffEnding::Done,
                            source: forge_primitives::browser::HandOffSource::Unstated,
                            client: None,
                        },
                    )
                })
            })
        };
        test_support::wait_for_log(&log, 2).await;
        assert!(!gate.exists(), "the clear is blocked on the gate");
        entry.terminal.write_text("exit\r").expect("exit the shell");
        let deadline = Instant::now() + Duration::from_millis(800);
        while entry.terminal.is_alive() {
            assert!(Instant::now() < deadline, "the shell exit did not publish within 800 ms");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!gate.exists(), "the clear was still in flight when the shell exited");
        std::fs::write(&gate, b"go").expect("release the clear");
        let landed = resolver.join().expect("the resolve thread joins");
        assert!(landed, "resolution still lands");
        assert_eq!(answer.await.expect("an ending"), HandOffEnding::Done);
        assert!(
            !captured.warns("terminal_sudo_timestamp_clear_failed"),
            "a shell exit during the clear must not warn: {:?}",
            captured.events()
        );
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        assert!(text.lines().any(|line| line.starts_with("clear -K ")), "the clear ran: {text}");
        let remaining = std::fs::read_dir(dir.path().join("state"))
            .expect("state dir")
            .filter_map(Result::ok)
            .count();
        assert_eq!(remaining, 0, "the cached ticket is gone: {text}");
        workspace.close_terminal(&slot);
    }

    /// **A shell exit during a hung clear still warns and resolves**: the
    /// clear is bounded by the child timeout, not the shell's life, and no
    /// skip event is logged.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_shell_exit_during_a_hung_sudo_clear_still_warns_and_resolves() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Hung);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let captured = WarnedEvents::default();
        let subscriber = tracing_subscriber::layer::SubscriberExt::with(
            tracing_subscriber::Registry::default(),
            captured.clone(),
        );
        let resolver = {
            let workspace = Arc::clone(&workspace);
            let slot = slot.clone();
            std::thread::spawn(move || {
                tracing::subscriber::with_default(subscriber, || {
                    workspace.resolve_terminal_hand_off(
                        id,
                        &slot,
                        TerminalHandOffAnswer {
                            ending: HandOffEnding::Done,
                            source: forge_primitives::browser::HandOffSource::Unstated,
                            client: None,
                        },
                    )
                })
            })
        };
        test_support::wait_for_log(&log, 2).await;
        entry.terminal.write_text("exit\r").expect("exit the shell");
        let deadline = Instant::now() + Duration::from_millis(800);
        while entry.terminal.is_alive() {
            assert!(Instant::now() < deadline, "the shell exit did not publish within 800 ms");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let landed = resolver.join().expect("the resolve thread joins");
        assert!(landed, "resolution still lands");
        assert_eq!(answer.await.expect("an ending"), HandOffEnding::Done);
        assert!(
            captured.warns("terminal_sudo_timestamp_clear_failed"),
            "the hung clear warned at WARN: {:?}",
            captured.events()
        );
        let fields = captured
            .fields_for("terminal_sudo_timestamp_clear_failed")
            .expect("the hung clear warned");
        assert!(fields.contains("seat=TestOrg/proj/orchestrator"), "{fields}");
        assert!(fields.contains(&format!("terminal={}", entry.id)), "{fields}");
        assert!(fields.contains("-K did not answer within 2s"), "{fields}");
        assert!(
            !captured.names().iter().any(|name| name == "terminal_sudo_clear_skipped"),
            "no skip event is logged: {:?}",
            captured.events()
        );
        let remaining = std::fs::read_dir(dir.path().join("state"))
            .expect("state dir")
            .filter_map(Result::ok)
            .count();
        assert_eq!(remaining, 1, "the timed-out clear left the cached ticket in place");
        workspace.close_terminal(&slot);
    }

    /// **A missing terminal entry still clears the cached tickets**: the
    /// park's captured seat PATH runs the clear after the entry is gone, and
    /// resolution lands without a warning.
    #[tokio::test]
    async fn a_missing_terminal_entry_still_clears_the_cached_tickets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let removed = workspace.terminals.lock().remove(&slot);
        assert!(removed.is_some(), "the entry was removed");
        let (resolved, captured) = resolve_capturing(&workspace, id, &slot, HandOffEnding::Done);
        assert!(resolved, "resolution still lands without an entry");
        assert_eq!(answer.await.expect("an ending"), HandOffEnding::Done);
        assert!(
            !captured.warns("terminal_sudo_timestamp_clear_failed"),
            "a missing terminal entry must not warn: {:?}",
            captured.events()
        );
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "the park's seat PATH still cleared: {text}");
        assert!(lines[1].starts_with("clear -K "), "the clear ran sudo -K: {text}");
        let remaining = std::fs::read_dir(dir.path().join("state"))
            .expect("state dir")
            .filter_map(Result::ok)
            .count();
        assert_eq!(remaining, 0, "every cached sudo ticket was cleared: {text}");
        drop(removed);
        entry.terminal.close();
    }

    /// **The terminal still takes input and draws output after a resolution.**
    #[tokio::test]
    async fn the_terminal_stays_usable_after_a_hand_off_resolution() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        assert!(hand_off(&workspace, &slot, &entry, HandOffEnding::Done).await);
        entry.terminal.write_text("echo AFTER_RESOLVE_$((6*7))\r").expect("a write");
        test_support::wait_for_screen(&entry, "AFTER_RESOLVE_42").await;
        workspace.close_terminal(&slot);
    }

    /// **Close resolves a parked hand-off**: the entry and the parked
    /// hand-off leave the registry under the locks, then the offloaded close
    /// finish clears the cached sudo tickets and closes the shell. The gated
    /// sibling test proves the ending waits for the clear.
    #[tokio::test]
    async fn closing_the_terminal_with_a_parked_hand_off_clears_the_sudo_timestamp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        workspace.close_terminal(&slot);
        assert_eq!(answer.await.expect("an ending"), HandOffEnding::Abandoned);
        assert!(!workspace.terminal_handoff_waiting(id, &slot));
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "close cleared the cached sudo tickets: {text}");
        assert!(lines[1].starts_with("clear -K "), "{text}");
    }

    /// **A default-seeded terminal's PATH resolves no real sudo**, so
    /// resolving a hand-off on it fails open with the missing-sudo warn and
    /// never runs the host's sudo.
    #[tokio::test]
    async fn a_default_seeded_terminal_has_no_real_sudo_on_its_path() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let seat_path = entry.seat_path.as_deref().expect("a seat PATH");
        assert_eq!(seat_path, test_terminal_path());
        assert!(
            sudo_candidates(Some(seat_path)).is_empty(),
            "the default test PATH resolves no sudo: {seat_path}"
        );
        test_support::wait_for_shell(&entry).await;
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let (resolved, captured) = resolve_capturing(&workspace, id, &slot, HandOffEnding::Done);
        assert!(resolved, "resolution still lands");
        assert_eq!(answer.await.expect("an ending"), HandOffEnding::Done);
        assert!(
            captured.warns("terminal_sudo_timestamp_clear_failed"),
            "the missing sudo warned fail-open: {:?}",
            captured.events()
        );
        let fields = captured
            .fields_for("terminal_sudo_timestamp_clear_failed")
            .expect("the failed clear warned");
        assert!(fields.contains("sudo was not found on the seat's PATH"), "{fields}");
        workspace.close_terminal(&slot);
    }

    /// **A shell exit and reopen releases the old entry**: the watchers hold
    /// only weak references, and the replaced dead entry and its terminal
    /// both fall away.
    #[tokio::test]
    async fn a_shell_exit_and_reopen_releases_the_old_entry() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let old_id = entry.id;
        test_support::wait_for_shell(&entry).await;
        let terminal = Arc::clone(&entry.terminal);
        let weak_entry = Arc::downgrade(&entry);
        let weak_terminal = Arc::downgrade(&entry.terminal);
        entry.terminal.write_text("exit\r").expect("exit the shell");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while terminal.is_alive() {
            assert!(tokio::time::Instant::now() < deadline, "the shell never exited");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        drop(entry);
        drop(terminal);
        let fresh = workspace.terminal_for(&slot).expect("a fresh terminal");
        assert_ne!(fresh.id, old_id, "the dead shell was replaced by a new terminal");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while weak_entry.upgrade().is_some() || weak_terminal.upgrade().is_some() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the old terminal entry is still held after its replacement"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        workspace.close_terminal(&slot);
    }

    /// **A close that drained a parked hand-off keeps the seat held** until
    /// the clear lands and the Abandoned ending is sent, gated so the clear
    /// stays in flight for as long as the test holds it.
    #[tokio::test]
    async fn closing_the_terminal_with_a_parked_hand_off_holds_the_seat_until_the_ending_lands() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Gated);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let gate = dir.path().join("gate");
        let (id, mut answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        workspace.close_terminal(&slot);
        test_support::wait_for_log(&log, 2).await;
        assert!(
            workspace.terminal_held(&slot),
            "the in-flight clear and its ending keep the seat held after close returns"
        );
        assert!(!workspace.terminal_handoff_waiting(id, &slot));
        assert!(!gate.exists(), "the clear is held on the gate");
        assert!(
            matches!(answer.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)),
            "the ending must not be sent before the clear finishes"
        );
        std::fs::write(&gate, b"go").expect("release the clear");
        let ending = tokio::time::timeout(Duration::from_secs(5), answer)
            .await
            .expect("the Abandoned ending arrives within the clear bound")
            .expect("an ending");
        assert_eq!(ending, HandOffEnding::Abandoned);
        wait_unheld(&workspace, &slot).await;
        assert!(!workspace.terminal_held(&slot), "the clearing mark ended after the ending");
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        assert!(
            text.lines().any(|line| line.starts_with("clear -K ")),
            "the close cleared the cached sudo tickets: {text}"
        );
    }

    /// **A close-path clear failure warns at WARN** with the event, seat,
    /// terminal and error, and the park still resolves as abandoned.
    #[tokio::test]
    async fn closing_with_a_parked_hand_off_warns_when_the_sudo_clear_fails() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Fails);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let captured = close_capturing(&workspace, &slot);
        let ending = tokio::time::timeout(Duration::from_secs(5), answer)
            .await
            .expect("the Abandoned ending arrives")
            .expect("an ending");
        assert_eq!(ending, HandOffEnding::Abandoned);
        assert!(!workspace.terminal_handoff_waiting(id, &slot));
        wait_unheld(&workspace, &slot).await;
        assert!(
            captured.warns("terminal_sudo_timestamp_clear_failed"),
            "the close-path clear failure warned at WARN: {:?}",
            captured.events()
        );
        let fields = captured
            .fields_for("terminal_sudo_timestamp_clear_failed")
            .expect("the failed close clear warned");
        assert!(fields.contains("seat=TestOrg/proj/orchestrator"), "{fields}");
        assert!(fields.contains(&format!("terminal={}", entry.id)), "{fields}");
        assert!(
            fields.contains("-K exited with status 1: fake sudo refused to clear"),
            "the warn carries the clear failure: {fields}"
        );
        assert!(
            fields.contains("cached sudo credentials"),
            "the warn message body is captured: {fields}"
        );
        let remaining = std::fs::read_dir(dir.path().join("state"))
            .expect("state dir")
            .filter_map(Result::ok)
            .count();
        assert_eq!(remaining, 1, "the failed clear left the cached ticket in place");
    }

    /// **Dropping an armed `ClearingFinish` still resolves the park and ends
    /// the clearing mark**: the waiter gets the ending, the views are told
    /// the ask resolved, and the seat reads unheld. A disarmed guard does
    /// nothing: the mark stays up, no frame is sent, and the synthetic unsent
    /// sender (a state the normal finish never disarms with; it disarms only
    /// after sending the ending and ending the mark) drops closed.
    #[tokio::test]
    async fn dropping_an_armed_clearing_finish_ends_the_mark_and_resolves_the_park() {
        let (workspace, mut rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        while rx.try_recv().is_ok() {}
        workspace.terminal_handoffs.lock().begin_clearing(&slot);
        let (sender, mut receiver) = oneshot::channel();
        let id = uuid::Uuid::new_v4();
        let answer = TerminalHandOffAnswer {
            ending: HandOffEnding::Done,
            source: forge_primitives::browser::HandOffSource::Unstated,
            client: None,
        };
        let guard = ClearingFinish {
            workspace: &workspace,
            owner: slot.clone(),
            id,
            answer,
            sender: Some(sender),
            armed: true,
        };
        drop(guard);
        assert_eq!(receiver.try_recv(), Ok(HandOffEnding::Done));
        assert!(!workspace.terminal_held(&slot), "the clearing mark ended on drop");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut told = false;
        while !told && tokio::time::Instant::now() < deadline {
            match rx.try_recv() {
                Ok(frame) => {
                    if matches!(
                        &*frame.update,
                        SessionUpdate::TerminalHandOffResolved { id: resolved, answer: landed, .. }
                            if *resolved == id && *landed == answer
                    ) {
                        told = true;
                    }
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
        assert!(told, "the views were told the dropped finish resolved the park");
        while rx.try_recv().is_ok() {}

        workspace.terminal_handoffs.lock().begin_clearing(&slot);
        let (sender, mut receiver) = oneshot::channel();
        let id = uuid::Uuid::new_v4();
        let guard = ClearingFinish {
            workspace: &workspace,
            owner: slot.clone(),
            id,
            answer,
            sender: Some(sender),
            armed: false,
        };
        drop(guard);
        assert!(workspace.terminal_held(&slot), "a disarmed guard leaves the mark up");
        assert!(matches!(
            receiver.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ));
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    &*frame.update,
                    SessionUpdate::TerminalHandOffResolved { id: resolved, .. } if *resolved == id
                ),
                "a disarmed guard sent TerminalHandOffResolved for {id}"
            );
        }
        workspace.terminal_handoffs.lock().end_clearing(&slot);
    }

    /// **Dropping an armed `CloseFinish` still resolves the drained parks and
    /// ends the clearing marks**: the waiter gets the Abandoned ending, the
    /// views are told, and the seat reads unheld. A disarmed guard does
    /// nothing: the mark stays up, no frame is sent, and the synthetic unsent
    /// sender (a state the normal finish never disarms with; it disarms only
    /// after sending the ending and ending the mark) drops closed.
    #[tokio::test]
    async fn dropping_an_armed_close_finish_resolves_parks_and_ends_the_mark() {
        let (workspace, mut rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        while rx.try_recv().is_ok() {}
        workspace.terminal_handoffs.lock().begin_clearing(&slot);
        let (sender, mut receiver) = oneshot::channel();
        let id = uuid::Uuid::new_v4();
        let guard = CloseFinish {
            workspace: &workspace,
            slot: &slot,
            clears: 1,
            parks: vec![CloseFinishPark {
                owner: slot.clone(),
                id,
                terminal: 7,
                seat_path: None,
                sender: Some(sender),
                done: false,
            }],
            armed: true,
        };
        drop(guard);
        assert_eq!(receiver.try_recv(), Ok(HandOffEnding::Abandoned));
        assert!(!workspace.terminal_held(&slot), "the clearing mark ended on drop");
        let abandoned = TerminalHandOffAnswer {
            ending: HandOffEnding::Abandoned,
            source: forge_primitives::browser::HandOffSource::Abandoned,
            client: None,
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut told = false;
        while !told && tokio::time::Instant::now() < deadline {
            match rx.try_recv() {
                Ok(frame) => {
                    if matches!(
                        &*frame.update,
                        SessionUpdate::TerminalHandOffResolved { id: resolved, answer, .. }
                            if *resolved == id && *answer == abandoned
                    ) {
                        told = true;
                    }
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
        assert!(told, "the views were told the dropped finish abandoned the park");
        while rx.try_recv().is_ok() {}

        workspace.terminal_handoffs.lock().begin_clearing(&slot);
        let (sender, mut receiver) = oneshot::channel();
        let id = uuid::Uuid::new_v4();
        let guard = CloseFinish {
            workspace: &workspace,
            slot: &slot,
            clears: 1,
            parks: vec![CloseFinishPark {
                owner: slot.clone(),
                id,
                terminal: 8,
                seat_path: None,
                sender: Some(sender),
                done: false,
            }],
            armed: false,
        };
        drop(guard);
        assert!(workspace.terminal_held(&slot), "a disarmed guard leaves the mark up");
        assert!(matches!(
            receiver.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ));
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    &*frame.update,
                    SessionUpdate::TerminalHandOffResolved { id: resolved, .. } if *resolved == id
                ),
                "a disarmed guard sent TerminalHandOffResolved for {id}"
            );
        }
        workspace.terminal_handoffs.lock().end_clearing(&slot);
    }

    /// **A park names the terminal it was parked on, but its clear runs
    /// through the captured seat PATH**: after the shell exited and the seat
    /// reopened a fresh terminal, resolving the old park clears the cached
    /// tickets without stealing the new terminal's control.
    #[tokio::test]
    async fn resolving_a_park_after_the_shell_was_replaced_clears_without_touching_the_new_terminal()
     {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let old_id = entry.id;
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        entry.terminal.write_text("exit\r").expect("exit the shell");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while entry.terminal.is_alive() {
            assert!(tokio::time::Instant::now() < deadline, "the shell never exited");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let dir2 = tempfile::tempdir().expect("tempdir");
        let env2 = test_support::fake_sudo_env(dir2.path(), test_support::Clear::Normal);
        {
            let mut projects = workspace.test_extra_projects.lock();
            projects.retain(|project| project.name != "proj");
        }
        workspace.seed_test_project_with_env("proj", "/tmp", env2);
        let fresh = workspace.terminal_for(&slot).expect("a fresh terminal");
        assert_ne!(fresh.id, old_id, "the shell was replaced");
        assert_ne!(
            fresh.seat_path.as_deref(),
            entry.seat_path.as_deref(),
            "the replacement terminal runs with the second seat PATH"
        );
        fresh.take_control(9);
        let (resolved, captured) = resolve_capturing(&workspace, id, &slot, HandOffEnding::Done);
        assert!(resolved, "the old park still resolves");
        assert_eq!(answer.await.expect("an ending"), HandOffEnding::Done);
        assert_eq!(fresh.controller(), Some(9), "the new terminal's control was not stolen");
        assert!(
            !captured.warns("terminal_sudo_timestamp_clear_failed"),
            "the replaced terminal's clear must not warn: {:?}",
            captured.events()
        );
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "the old park's clear ran through its seat PATH: {text}");
        assert!(lines[1].starts_with("clear -K "), "the clear ran sudo -K: {text}");
        let remaining = std::fs::read_dir(dir.path().join("state"))
            .expect("state dir")
            .filter_map(Result::ok)
            .count();
        assert_eq!(remaining, 0, "every cached sudo ticket was cleared: {text}");
        let second_log = std::fs::read_to_string(dir2.path().join("sudo.log")).unwrap_or_default();
        assert!(
            !second_log.lines().any(|line| line.starts_with("clear -K ")),
            "the replacement's seat PATH ran no clear: {second_log}"
        );
        workspace.close_terminal(&slot);
    }

    /// **A close draining a park from a replaced terminal preserves the new
    /// terminal's control and clears through the park's captured seat PATH**:
    /// close tears down the seat's current (new) terminal as usual, but the
    /// old park's clear uses the park's captured seat PATH and skips
    /// `clear_control` for the new (close-removed) entry (the parked id names
    /// the old terminal), so that entry's controller field still reads 9 and
    /// its control stream saw no control-loss notification; the old park
    /// resolves as abandoned and logs no warning. Teardown of the new terminal
    /// is not asserted here.
    #[tokio::test]
    async fn closing_after_the_shell_was_replaced_preserves_the_new_terminals_control() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let old_id = entry.id;
        let (_id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        entry.terminal.write_text("exit\r").expect("exit the shell");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while entry.terminal.is_alive() {
            assert!(tokio::time::Instant::now() < deadline, "the shell never exited");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let dir2 = tempfile::tempdir().expect("tempdir");
        let env2 = test_support::fake_sudo_env(dir2.path(), test_support::Clear::Normal);
        {
            let mut projects = workspace.test_extra_projects.lock();
            projects.retain(|project| project.name != "proj");
        }
        workspace.seed_test_project_with_env("proj", "/tmp", env2);
        let fresh = workspace.terminal_for(&slot).expect("a fresh terminal");
        assert_ne!(fresh.id, old_id, "the shell was replaced");
        assert_ne!(
            fresh.seat_path.as_deref(),
            entry.seat_path.as_deref(),
            "the replacement terminal runs with the second seat PATH"
        );
        // Subscribe first so the take's send records its value on the watch,
        // then consume that change; the close must not send again.
        let mut control = fresh.control_stream();
        fresh.take_control(9);
        let _ = control.borrow_and_update();
        let captured = close_capturing(&workspace, &slot);
        let ending = tokio::time::timeout(Duration::from_secs(5), answer)
            .await
            .expect("the Abandoned ending arrives")
            .expect("an ending");
        assert_eq!(ending, HandOffEnding::Abandoned);
        assert_eq!(
            fresh.controller(),
            Some(9),
            "the old park did not clear the new terminal's control"
        );
        assert_eq!(*control.borrow(), Some(9), "the new terminal's control role is unchanged");
        assert!(
            !control.has_changed().expect("the new terminal's control stream stays open"),
            "the new terminal's control stream saw no control-loss notification"
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while workspace.terminal_held(&slot) {
            assert!(tokio::time::Instant::now() < deadline, "the clearing mark ended");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !captured.warns("terminal_sudo_timestamp_clear_failed"),
            "the replaced terminal's clear must not warn: {:?}",
            captured.events()
        );
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "the old park's clear ran through its seat PATH: {text}");
        assert!(lines[1].starts_with("clear -K "), "the clear ran sudo -K: {text}");
        let remaining = std::fs::read_dir(dir.path().join("state"))
            .expect("state dir")
            .filter_map(Result::ok)
            .count();
        assert_eq!(remaining, 0, "every cached sudo ticket was cleared: {text}");
        let second_log = std::fs::read_to_string(dir2.path().join("sudo.log")).unwrap_or_default();
        assert!(
            !second_log.lines().any(|line| line.starts_with("clear -K ")),
            "the replacement's seat PATH ran no clear: {second_log}"
        );
    }

    /// **A clear on a closed terminal still clears the cached tickets**: the
    /// clear runs from the server through the seat PATH, so closing the
    /// terminal does not skip it and no failed-clear warning is logged.
    #[tokio::test]
    async fn a_clear_on_a_closed_terminal_still_clears_the_cached_tickets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        entry.terminal.close();
        let captured = WarnedEvents::default();
        let subscriber = tracing_subscriber::layer::SubscriberExt::with(
            tracing_subscriber::Registry::default(),
            captured.clone(),
        );
        let result = tracing::subscriber::with_default(subscriber, || {
            clear_sudo_timestamp(entry.seat_path.as_deref())
        });
        assert!(result.is_ok(), "a closed terminal's clear still runs: {result:?}");
        assert!(
            !captured.warns("terminal_sudo_timestamp_clear_failed"),
            "a closed terminal must not warn: {:?}",
            captured.events()
        );
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "the closed terminal's cached tickets were cleared: {text}");
        assert!(lines[1].starts_with("clear -K "), "the clear ran sudo -K: {text}");
        let remaining = std::fs::read_dir(dir.path().join("state"))
            .expect("state dir")
            .filter_map(Result::ok)
            .count();
        assert_eq!(remaining, 0, "every cached sudo ticket was cleared: {text}");
        workspace.close_terminal(&slot);
    }

    /// **A resolution whose terminal was closed under it still clears the
    /// cached tickets**: the park carries the seat PATH, so the clear runs and
    /// the resolution lands without a warning.
    #[tokio::test]
    async fn resolving_after_the_terminal_closed_still_clears_the_cached_tickets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        entry.terminal.close();
        let (resolved, captured) = resolve_capturing(&workspace, id, &slot, HandOffEnding::Done);
        assert!(resolved, "the park resolves after the close");
        assert_eq!(answer.await.expect("an ending"), HandOffEnding::Done);
        wait_unheld(&workspace, &slot).await;
        assert!(!workspace.terminal_held(&slot), "the clearing mark ended");
        assert!(
            !captured.warns("terminal_sudo_timestamp_clear_failed"),
            "the closed terminal's clear must not warn: {:?}",
            captured.events()
        );
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "the closed terminal's cached tickets were cleared: {text}");
        assert!(lines[1].starts_with("clear -K "), "the clear ran sudo -K: {text}");
        let remaining = std::fs::read_dir(dir.path().join("state"))
            .expect("state dir")
            .filter_map(Result::ok)
            .count();
        assert_eq!(remaining, 0, "every cached sudo ticket was cleared: {text}");
        workspace.close_terminal(&slot);
    }

    /// **The terminal belongs to the slot, not the occupant.** `/new` and
    /// `/resume` swap the session id and leave the slot alone, so a second
    /// `terminal_for` on the same slot finds the same PTY - which is what
    /// makes the shell and its scrollback outlive both.
    #[tokio::test]
    async fn the_terminal_belongs_to_the_slot_across_occupants() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let first = workspace.terminal_for(&slot).expect("a terminal");
        // A `/new` or `/resume` is a new occupant on the same slot; the
        // registry is keyed by the slot, so the next read is the same value.
        let again = workspace.terminal_for(&slot).expect("the same terminal");
        assert_eq!(again.id, first.id, "the terminal id is the slot's terminal");
        assert!(
            Arc::ptr_eq(&first.terminal, &again.terminal),
            "the same PTY, shell and scrollback are what a new occupant finds",
        );
        workspace.close_terminal(&slot);
    }

    /// **A hand-off parks on the terminal and blinds the agent**: while one is
    /// held, the write and read tools refuse before touching the screen.
    #[tokio::test]
    async fn a_parked_hand_off_blinds_the_agent() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let (_id, _answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        assert!(workspace.terminal_held(&slot), "the person owns the input");
        let refused = crate::mcp_host::terminal::ProdTerminalFacade::from_workspace(&workspace);
        assert!(
            refused.read(&slot, entry.id, None, 200, 32 * 1024).await.is_err(),
            "a read while parked is refused",
        );
        assert!(
            refused.write(&slot, entry.id, Some("x".to_owned()), Vec::new()).await.is_err(),
            "a write while parked is refused",
        );
        workspace.close_terminal(&slot);
    }

    /// **The person's take is theirs, and an agent's call takes it back.**
    /// Another client's take overrides the holder; a read is allowed while
    /// the person holds the keyboard; a write takes it from them.
    #[tokio::test]
    async fn an_agents_write_takes_the_keyboard_from_the_person() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        entry.take_control(7);
        assert!(workspace.terminal_controlled(&slot), "the person holds the terminal");
        assert!(!workspace.terminal_held(&slot), "which is not a hand-off");
        let facade = crate::mcp_host::terminal::ProdTerminalFacade::from_workspace(&workspace);
        assert!(
            facade.read(&slot, entry.id, None, 10, 1024).await.is_ok(),
            "a read while the person controls is allowed",
        );
        assert!(
            facade.write(&slot, entry.id, Some("x".to_owned()), Vec::new()).await.is_ok(),
            "a write lands and takes the keyboard from the person",
        );
        assert!(!workspace.terminal_controlled(&slot), "and the person no longer holds it");
        entry.take_control(8);
        assert_eq!(entry.controller(), Some(8), "another client's take overrides the holder");
        assert!(!entry.release_control(7), "the old holder's release does not land");
        assert!(entry.release_control(8), "the holder releases it");
        assert!(!workspace.terminal_controlled(&slot), "the agent owns the input again");
        workspace.close_terminal(&slot);
    }

    /// **A wait already in flight stops when a hand-off parks.** The entry
    /// check is not enough: the person can take the screen while the agent
    /// is polling it, and a wait that keeps reading would return what they
    /// type.
    #[tokio::test]
    async fn a_wait_in_flight_stops_when_a_hand_off_parks() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let facade = crate::mcp_host::terminal::ProdTerminalFacade::from_workspace(&workspace);
        let waiter = {
            let facade = Arc::clone(&facade);
            let slot = slot.clone();
            let id = entry.id;
            tokio::spawn(async move {
                facade
                    .wait(
                        &slot,
                        id,
                        forge_terminal::tools::facade::WaitUntil::Pattern("NEVER_SHOWN".to_owned()),
                        5_000,
                    )
                    .await
            })
        };
        // Let the wait reach its poll loop before the person takes the screen.
        tokio::time::sleep(Duration::from_millis(150)).await;
        let (_id, _answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let joined = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("the wait returns once the person holds the screen")
            .expect("the wait task joins");
        assert!(joined.is_err(), "a wait in flight must refuse once a hand-off parks: {joined:?}");
        workspace.close_terminal(&slot);
    }

    /// **`terminal__run` is a terminal call too.** A hand-off owns the seat's
    /// terminal and its input; a run started behind it is the same call the
    /// other tools refuse.
    #[tokio::test]
    async fn run_is_refused_while_a_hand_off_is_parked() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let (_id, _answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let facade = crate::mcp_host::terminal::ProdTerminalFacade::from_workspace(&workspace);
        let result = facade.run(&slot, "echo x", None, 1_000).await;
        assert!(result.is_err(), "run is refused while the person owns the screen");
        workspace.close_terminal(&slot);
    }

    /// **An answer settles the park**: the waiter gets the ending, the seat
    /// stops being held, and the views are told the ask resolved.
    #[tokio::test]
    async fn a_hand_off_answer_settles_the_park() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, mut rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        assert!(workspace.terminal_handoff_waiting(id, &slot));
        let resolved = workspace.resolve_terminal_hand_off(
            id,
            &slot,
            TerminalHandOffAnswer {
                ending: HandOffEnding::Done,
                source: forge_primitives::browser::HandOffSource::Unstated,
                client: None,
            },
        );
        assert!(resolved, "the registered hand-off resolves");
        assert_eq!(answer.await.expect("an ending"), HandOffEnding::Done);
        wait_unheld(&workspace, &slot).await;
        assert!(!workspace.terminal_held(&slot), "the agent owns the input again");
        assert!(!workspace.terminal_handoff_waiting(id, &slot));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut told = false;
        while !told && tokio::time::Instant::now() < deadline {
            match rx.try_recv() {
                Ok(frame) => {
                    if matches!(
                        &*frame.update,
                        SessionUpdate::TerminalHandOffResolved { id: resolved, .. } if *resolved == id
                    ) {
                        told = true;
                    }
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
        assert!(told, "the views were told the ask resolved");
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "the answer cleared the cached sudo tickets: {text}");
        assert!(lines[1].starts_with("clear -K "), "{text}");
        workspace.close_terminal(&slot);
    }

    /// **A seat that ends with a hand-off parked abandons it**, so the waiter
    /// stops and no dock outlives its asker.
    #[tokio::test]
    async fn ending_the_seat_abandons_a_parked_hand_off() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        workspace.release_session(&slot);
        assert_eq!(
            answer.await.expect("an ending"),
            HandOffEnding::Abandoned,
            "the seat ended, so the ask cannot be answered"
        );
        assert!(!workspace.terminal_handoff_waiting(id, &slot));
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "the seat ending cleared the cached sudo tickets: {text}");
        assert!(lines[1].starts_with("clear -K "), "{text}");
    }

    /// A hand-off id another seat names resolves nothing: the park is the
    /// owner's alone.
    #[tokio::test]
    async fn another_seat_cannot_resolve_a_hand_off() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let other = SessionSlot::orchestrator("OtherOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let (id, _answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let resolved = workspace.resolve_terminal_hand_off(
            id,
            &other,
            TerminalHandOffAnswer {
                ending: HandOffEnding::Done,
                source: forge_primitives::browser::HandOffSource::Unstated,
                client: None,
            },
        );
        assert!(!resolved, "another seat's answer is refused");
        assert!(workspace.terminal_held(&slot), "the ask still parks on its owner");
        workspace.close_terminal(&slot);
    }

    /// **A park with no answering client is withdrawn under the hand-offs
    /// lock**: no held state and no waiting park remain, and the seat reads
    /// unheld again.
    #[tokio::test]
    async fn an_unanswerable_park_is_withdrawn_under_the_lock() {
        let (workspace, rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        drop(rx);
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let (id, mut receiver) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("the unanswerable park returns its dead receiver");
        assert!(!workspace.terminal_held(&slot), "the withdrawn park left the seat unheld");
        assert!(
            !workspace.terminal_handoff_waiting(id, &slot),
            "the park was removed under the lock"
        );
        assert!(
            matches!(receiver.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Closed)),
            "the dead receiver answers nothing"
        );
        workspace.close_terminal(&slot);
    }

    /// **A spawn that loses the race to a live entry closes its own terminal
    /// and keeps the registered one**, and a spawn replacing a dead entry
    /// swaps it under the lock. Both arms run through the post-spawn
    /// continuation the spawn itself uses.
    #[tokio::test]
    async fn a_spawn_that_loses_the_race_closes_its_terminal_and_keeps_the_live_entry() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let SpawnStart::Starting(ticket) = workspace.terminal_spawn_start(&slot) else {
            panic!("an empty seat starts a spawn at its close epoch");
        };
        let epoch = ticket.epoch();
        let live = workspace.terminal_for(&slot).expect("a live terminal");
        let spawned = workspace.spawn_terminal(&slot, None).expect("a spawned terminal");
        let spawned_id = spawned.id;
        let spawned_terminal = Arc::clone(&spawned.terminal);
        let entry = workspace
            .finish_terminal_spawn(&slot, spawned, epoch)
            .expect("the live entry wins and the spawn returns it");
        assert_eq!(entry.id, live.id, "the live entry was kept");
        assert_eq!(workspace.terminal_if_any(&slot).map(|entry| entry.id), Some(live.id));
        assert_ne!(spawned_id, live.id);
        assert!(spawned_terminal.is_closed(), "the spawned terminal that lost the race was closed");

        // The registered entry dies: the next spawn replaces it under the lock.
        live.terminal.close();
        let mut exit = live.terminal.exit_stream();
        tokio::time::timeout(Duration::from_secs(5), exit.wait_for(|exited| *exited))
            .await
            .expect("the live shell exits")
            .expect("the exit stream stays open");
        let fresh = workspace.spawn_terminal(&slot, None).expect("a fresh terminal");
        let fresh_id = fresh.id;
        let entry = workspace
            .finish_terminal_spawn(&slot, fresh, epoch)
            .expect("a dead entry must be replaced");
        assert_eq!(entry.id, fresh_id);
        assert_eq!(
            workspace.terminal_if_any(&slot).map(|entry| entry.id),
            Some(fresh_id),
            "the dead entry was replaced by the fresh one"
        );
        workspace.close_terminal(&slot);
    }

    /// **A close that lands while a spawn is in flight refuses the insert**:
    /// the spawned terminal is closed rather than left live on a seat the
    /// close released, and nothing announces it as open.
    #[tokio::test]
    async fn a_close_that_lands_while_a_spawn_runs_refuses_the_insert_and_closes_it() {
        let (workspace, mut rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let SpawnStart::Starting(ticket) = workspace.terminal_spawn_start(&slot) else {
            panic!("an empty seat starts a spawn at its close epoch");
        };
        let epoch = ticket.epoch();
        let spawned = workspace.spawn_terminal(&slot, None).expect("a spawned terminal");
        let spawned_terminal = Arc::clone(&spawned.terminal);
        // The close bumps the slot's epoch while the spawn is still in flight.
        workspace.close_terminal(&slot);
        let error = workspace
            .finish_terminal_spawn(&slot, spawned, epoch)
            .err()
            .expect("the insert was refused after the close");
        assert!(error.contains("closed"), "the refusal names the close: {error}");
        assert_eq!(
            workspace.terminal_if_any(&slot).map(|entry| entry.id),
            None,
            "the closed seat has no terminal registered"
        );
        assert!(spawned_terminal.is_closed(), "the refused terminal was closed");
        assert!(rx.try_recv().is_err(), "no stale open announce was sent for the refused spawn");
        drop(ticket);
        assert!(
            workspace.terminal_close_epochs.lock().is_empty(),
            "the refused spawn's ticket removed its close-epoch entry"
        );
    }

    /// **Closing seats with no spawn in flight leaves no close-epoch entry**:
    /// the map grows only with spawns that are actually running.
    #[tokio::test]
    async fn closing_many_seats_leaves_the_close_epoch_map_empty() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        for index in 0..64 {
            let slot = SessionSlot::thread("TestOrg", "proj", format!("seat-{index}"));
            workspace.close_terminal(&slot);
        }
        assert!(
            workspace.terminal_close_epochs.lock().is_empty(),
            "closing seats without spawns left close-epoch entries"
        );
    }

    /// **A successful spawn and its close leave no close-epoch entry**: the
    /// spawn's ticket drops its entry once the spawn finishes, and the later
    /// close has nothing to bump.
    #[tokio::test]
    async fn a_successful_spawn_and_close_leaves_the_close_epoch_map_empty() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        assert!(
            workspace.terminal_close_epochs.lock().is_empty(),
            "the finished spawn's ticket removed its close-epoch entry"
        );
        workspace.close_terminal(&slot);
        assert!(
            workspace.terminal_close_epochs.lock().is_empty(),
            "closing a registered terminal left a close-epoch entry"
        );
        drop(entry);
    }

    /// **A stale open announce cannot resurrect a closed slot**: the open
    /// frame is sent under the registry lock only while the entry it names is
    /// still the registered one.
    #[tokio::test]
    async fn a_stale_open_announce_does_not_resurrect_a_closed_slot() {
        let (workspace, mut rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        while rx.try_recv().is_ok() {}
        workspace.close_terminal(&slot);
        workspace.announce_inserted_terminal(&slot, &entry);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && !entry.terminal.is_closed() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    &*frame.update,
                    SessionUpdate::TerminalChanged { key, terminal: Some(_) } if key == &slot
                ),
                "a stale open announce resurrected the closed slot"
            );
        }
    }

    /// **A successful `finish_terminal_spawn` announces the open frame
    /// synchronously**: the inserted entry is announced with its id while it
    /// is still registered, queued before `finish_terminal_spawn` returns so
    /// a watcher's later state frame cannot stand in for it.
    #[tokio::test]
    async fn a_successful_spawn_finish_announces_the_open_terminal() {
        let (workspace, mut rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let SpawnStart::Starting(ticket) = workspace.terminal_spawn_start(&slot) else {
            panic!("an empty seat starts a spawn at its close epoch");
        };
        let spawned = workspace.spawn_terminal(&slot, None).expect("a spawned terminal");
        let entry = workspace
            .finish_terminal_spawn(&slot, spawned, ticket.epoch())
            .expect("the spawn inserts");
        // No await or yield since `finish_terminal_spawn` returned, so a
        // watcher task spawned during it has not run on this current-thread
        // runtime; only the open announce itself can be queued at this point.
        let frame =
            rx.try_recv().expect("finish_terminal_spawn queued the open announce before returning");
        let opened = matches!(
            &*frame.update,
            SessionUpdate::TerminalChanged { key, terminal: Some(summary) }
                if key == &slot && summary.id == entry.id
        );
        assert!(opened, "the queued frame is the inserted entry's open announce");
        workspace.close_terminal(&slot);
    }

    /// **A stale announce for an old entry emits nothing while a different
    /// live entry occupies the slot**: `announce_inserted_terminal` guards on
    /// pointer equality, not merely on the slot being present.
    #[tokio::test]
    async fn a_stale_open_announce_for_an_old_entry_emits_nothing_with_a_live_replacement() {
        let (workspace, mut rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let old = workspace.terminal_for(&slot).expect("an old terminal");
        workspace.close_terminal(&slot);
        let fresh = workspace.terminal_for(&slot).expect("a fresh terminal");
        assert_ne!(old.id, fresh.id, "the replacement has a fresh id");
        crate::terminal::test_support::wait_for_shell(&fresh).await;
        while rx.try_recv().is_ok() {}
        // Positive control: announcing the live entry emits its open frame.
        workspace.announce_inserted_terminal(&slot, &fresh);
        let mut fresh_announced = false;
        while let Ok(frame) = rx.try_recv() {
            if let SessionUpdate::TerminalChanged { key, terminal: Some(summary) } = &*frame.update
                && key == &slot
                && summary.id == fresh.id
            {
                fresh_announced = true;
            }
        }
        assert!(fresh_announced, "announcing the live entry emitted its open frame");
        // Announcing the old entry while the fresh one occupies the slot emits
        // nothing; a presence check alone would overwrite the fresh summary.
        workspace.announce_inserted_terminal(&slot, &old);
        let mut frames = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            frames.push(frame.update);
        }
        assert!(
            frames.iter().all(|update| !matches!(
                &**update,
                SessionUpdate::TerminalChanged { terminal: Some(summary), .. }
                    if summary.id == old.id
            )),
            "the stale announce for the old entry emitted a frame"
        );
        workspace.close_terminal(&slot);
    }

    /// **Dropping an idle action gate prunes its map entry** without a
    /// close: the guard was the last owner of the gate's Arc.
    #[tokio::test]
    async fn dropping_an_idle_action_gate_prunes_its_entry_without_a_close() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let gate = workspace.lock_terminal_action(&slot).await;
        assert!(
            workspace.terminal_gates.lock().contains_key(&slot),
            "the action created a gate entry"
        );
        drop(gate);
        assert!(
            !workspace.terminal_gates.lock().contains_key(&slot),
            "the guard's drop pruned the idle gate"
        );
        workspace.close_terminal(&slot);
        drop(entry);
    }

    /// **A gate a holder still owns is kept** when the seat closes, and the
    /// guard's own drop prunes it once released: no later close is needed.
    #[tokio::test]
    async fn closing_a_terminal_keeps_a_held_gate_until_the_guard_drops() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let gate = workspace.lock_terminal_action(&slot).await;
        workspace.close_terminal(&slot);
        assert!(
            workspace.terminal_gates.lock().contains_key(&slot),
            "a gate with a live holder is not pruned by close"
        );
        drop(gate);
        assert!(
            !workspace.terminal_gates.lock().contains_key(&slot),
            "the guard's drop pruned the gate without another close"
        );
        drop(entry);
    }

    /// **`close_terminal`'s prune stays**: an entry another Arc owner keeps
    /// past the guard's drop is pruned by close once only the map holds it.
    #[tokio::test]
    async fn close_terminal_prunes_a_gate_only_the_map_holds() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let gate = workspace.lock_terminal_action(&slot).await;
        let keep = Arc::clone(
            workspace.terminal_gates.lock().get(&slot).expect("the action created a gate"),
        );
        drop(gate);
        assert!(
            workspace.terminal_gates.lock().contains_key(&slot),
            "a gate another Arc owner keeps is not pruned by the guard's drop"
        );
        drop(keep);
        workspace.close_terminal(&slot);
        assert!(
            !workspace.terminal_gates.lock().contains_key(&slot),
            "close_terminal pruned the idle gate the map alone held"
        );
        drop(entry);
    }

    /// **Closing many seats leaves both per-seat maps empty**: idle gates
    /// prune on guard drop and close-epoch entries exist only while spawns
    /// are in flight.
    #[tokio::test]
    async fn closing_many_seats_leaves_the_terminal_gate_and_epoch_maps_empty() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let live = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&live).expect("a terminal");
        let gate = workspace.lock_terminal_action(&live).await;
        drop(gate);
        workspace.close_terminal(&live);
        for index in 0..32 {
            let slot = SessionSlot::thread("TestOrg", "proj", format!("seat-{index}"));
            let gate = workspace.lock_terminal_action(&slot).await;
            drop(gate);
            workspace.close_terminal(&slot);
        }
        assert!(workspace.terminal_gates.lock().is_empty(), "closing many seats left gate entries");
        assert!(
            workspace.terminal_close_epochs.lock().is_empty(),
            "closing many seats left close-epoch entries"
        );
        drop(entry);
    }

    /// **A second park is refused under the lock** while the first is held,
    /// and the first resolution keeps the seat held through its clear, gated
    /// so the clear stays in flight until the test releases it.
    #[tokio::test]
    async fn resolving_one_park_keeps_a_second_park_reported_as_held() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Gated);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let gate = dir.path().join("gate");
        let (first_id, first_answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the first ask")
            .expect("a first hand-off parks");
        let refused = workspace.register_terminal_hand_off(&slot, entry.id, "the second ask");
        assert_eq!(
            refused.err(),
            Some("a terminal hand-off is already in progress on this terminal".to_owned()),
            "a second park is refused under the hand-offs lock"
        );
        assert!(workspace.terminal_held(&slot), "the first park still holds the seat");
        assert!(workspace.resolve_terminal_hand_off(
            first_id,
            &slot,
            TerminalHandOffAnswer {
                ending: HandOffEnding::Done,
                source: forge_primitives::browser::HandOffSource::Unstated,
                client: None,
            },
        ));
        assert!(workspace.terminal_held(&slot), "the in-flight clear keeps the seat held");
        assert!(!gate.exists(), "the clear is held on the gate");
        std::fs::write(&gate, b"go").expect("release the clear");
        assert_eq!(first_answer.await.expect("an ending"), HandOffEnding::Done);
        wait_unheld(&workspace, &slot).await;
        assert!(!workspace.terminal_held(&slot), "the clear's end releases the seat");
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        assert!(
            text.lines().any(|line| line.starts_with("clear -K ")),
            "the first park's clear ran: {text}"
        );
        workspace.close_terminal(&slot);
    }

    /// **An in-flight clear still reads as held**, and the mark ends only
    /// when the last clear on the seat finishes.
    #[test]
    fn the_clearing_mark_keeps_a_seat_held_until_it_ends() {
        let mut registry = TerminalHandOffs::default();
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        assert!(!registry.is_held(&slot));
        registry.begin_clearing(&slot);
        assert!(registry.is_held(&slot), "an in-flight clear holds the seat");
        registry.begin_clearing(&slot);
        registry.end_clearing(&slot);
        assert!(registry.is_held(&slot), "one clear still in flight keeps it held");
        registry.end_clearing(&slot);
        assert!(!registry.is_held(&slot), "the last clear ends the mark");
        registry.end_clearing(&slot);
        assert!(!registry.is_held(&slot), "an unmatched end is harmless");
    }

    /// **A command starting is pushed to the views**, so the strip says it is
    /// running without waiting for a record re-read.
    #[tokio::test]
    async fn a_command_start_is_pushed_to_the_views() {
        let (workspace, mut rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline
            && entry.terminal.screen().text.trim().is_empty()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // The open's own announcements are not this test's.
        while rx.try_recv().is_ok() {}
        entry.terminal.write_text("sleep 1\r").expect("a write");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut running = false;
        while tokio::time::Instant::now() < deadline && !running {
            match rx.try_recv() {
                Ok(frame) => {
                    if let SessionUpdate::TerminalChanged { terminal: Some(summary), .. } =
                        &*frame.update
                    {
                        running |= summary.state.running;
                    }
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
        assert!(running, "a TerminalChanged said the command is running");
        workspace.close_terminal(&slot);
    }

    /// **The seat ending ends its terminal.** The release path is the one
    /// place teardown happens; a `/new` or `/resume` never reaches it.
    #[tokio::test]
    async fn ending_the_seat_closes_its_terminal() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        workspace.release_session(&slot);
        assert!(
            workspace.terminal_if_any(&slot).is_none(),
            "the seat ended, so its terminal left the registry with it",
        );
        entry.terminal.close();
    }

    /// **The door follows the seat read.** A declared seat answers its read
    /// before anything starts in it, so its door opens and the terminal it
    /// starts appears in the record. A thread never spawned has no working
    /// tree, its read is refused, and its door refuses with the same words.
    #[tokio::test]
    async fn opening_a_terminal_follows_the_seat_read() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");

        let declared = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.open_terminal(&declared).expect("a declared seat answers its read");
        drop(entry);
        workspace.close_terminal(&declared);

        let unstarted = SessionSlot::thread("TestOrg", "proj", "nobody");
        assert!(
            workspace.open_terminal(&unstarted).is_err(),
            "a seat with no working tree opened a terminal",
        );
        assert!(workspace.terminal_if_any(&unstarted).is_none(), "and none was registered");
    }

    /// **The answer command is the client's real door to resolve a park**,
    /// and it clears the cached sudo tickets through the same path.
    #[tokio::test]
    async fn the_answer_command_resolves_the_park_and_clears_the_sudo_timestamp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        workspace
            .dispatch(crate::protocol::Command::RespondTerminalHandOff {
                key: slot.clone(),
                id,
                answer: TerminalHandOffAnswer {
                    ending: HandOffEnding::Done,
                    source: forge_primitives::browser::HandOffSource::Unstated,
                    client: None,
                },
            })
            .expect("the answer command dispatches");
        assert_eq!(answer.await.expect("an ending"), HandOffEnding::Done);
        assert!(!workspace.terminal_handoff_waiting(id, &slot));
        wait_unheld(&workspace, &slot).await;
        assert!(!workspace.terminal_held(&slot));
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "the answer command cleared the cached sudo tickets: {text}");
        assert!(lines[1].starts_with("clear -K "), "{text}");
        workspace.close_terminal(&slot);
    }

    /// **A `/new` occupant replacement abandons a parked hand-off** and
    /// clears the cached sudo tickets through the same resolution.
    #[tokio::test]
    async fn a_new_session_replacement_clears_a_parked_hand_off_sudo_timestamp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = test_support::fake_sudo_env(dir.path(), test_support::Clear::Normal);
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project_with_env("proj", "/tmp", env);
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let log = dir.path().join("sudo.log");
        prime_sudo(&entry, &log).await;
        let (id, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");
        let (handle, _agent_rx) = Workspace::testing_stub_handle();
        workspace.pool.lock().insert(
            slot.clone(),
            crate::workspace::PooledAgent {
                handle: Arc::new(handle),
                account: forge_gateway::AccountKey("TestAccount".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: slot.display(),
            },
        );
        workspace
            .dispatch(crate::protocol::Command::NewSession {
                key: slot.clone(),
                cwd: "/tmp".to_owned(),
                launch_settings: forge_agent::client::SessionLaunchSettings {
                    settings: Some(serde_json::json!({})),
                    ..Default::default()
                },
                session_id: None,
                handoff_build: false,
            })
            .expect("the /new dispatch lands");
        assert_eq!(answer.await.expect("an ending"), HandOffEnding::Abandoned);
        assert!(!workspace.terminal_handoff_waiting(id, &slot));
        let text = std::fs::read_to_string(&log).expect("the sudo log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "the /new replacement cleared the cached sudo tickets: {text}");
        assert!(lines[1].starts_with("clear -K "), "{text}");
        workspace.close_terminal(&slot);
    }

    /// **The person takes the keyboard during a park, and the ending clears
    /// it.** The ask raises the surface as a viewer; the take is the person's
    /// explicit door, and the ending hands the keyboard back to the agent.
    #[tokio::test]
    async fn a_take_lands_during_a_park_and_the_ending_clears_it() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let (parked, answer) = workspace
            .register_terminal_hand_off(&slot, entry.id, "the sudo password")
            .expect("a hand-off parks");

        assert!(
            workspace.take_terminal_control(&slot, entry.id, 7).is_ok(),
            "the person's take lands while the ask waits",
        );
        assert!(workspace.terminal_controlled(&slot), "and they hold the keyboard");

        assert!(workspace.resolve_terminal_hand_off(
            parked,
            &slot,
            TerminalHandOffAnswer {
                ending: HandOffEnding::Done,
                source: forge_primitives::browser::HandOffSource::Takeover,
                client: Some(7),
            },
        ));
        assert!(!workspace.terminal_controlled(&slot), "the ending gave the keyboard back");
        let _ = answer.await;
        entry.terminal.close();
    }

    /// **A take names the terminal it is viewing.** A replaced shell has a
    /// new id; resolving the seat's current one would hand a role no push
    /// could reach, and a seat with no terminal refuses rather than
    /// pretending the press landed.
    #[tokio::test]
    async fn a_take_on_a_replaced_or_missing_terminal_is_refused() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        let stale = entry.id;
        workspace.close_terminal(&slot);
        let fresh = workspace.terminal_for(&slot).expect("a fresh terminal");
        assert_ne!(fresh.id, stale, "the shell was replaced with a new id");
        assert!(
            workspace.take_terminal_control(&slot, stale, 7).is_err(),
            "a take on a replaced terminal landed",
        );
        assert!(!workspace.terminal_controlled(&slot), "and no role was handed out");
        assert!(
            workspace.take_terminal_control(&slot, fresh.id, 7).is_ok(),
            "the terminal this client is viewing takes the role",
        );

        let empty = SessionSlot::thread("TestOrg", "proj", "nobody");
        assert!(
            workspace.take_terminal_control(&empty, 1, 8).is_err(),
            "a take with no terminal was answered as though it landed",
        );
        workspace.close_terminal(&slot);
    }

    /// **A park cannot land on a terminal the person holds**: the control
    /// check shares the lock with the insert, so a take racing a hand-off
    /// cannot leave one behind.
    #[tokio::test]
    async fn a_park_takes_the_keyboard_from_the_person() {
        let (workspace, _rx) = Workspace::testing_stub_with_terminal_shell("/bin/bash");
        workspace.seed_test_project("proj", "/tmp");
        let slot = SessionSlot::orchestrator("TestOrg", "proj");
        let entry = workspace.terminal_for(&slot).expect("a terminal");
        entry.take_control(7);
        assert!(
            workspace.register_terminal_hand_off(&slot, entry.id, "the sudo password").is_ok(),
            "a hand-off parks over a person's take",
        );
        assert!(workspace.terminal_held(&slot), "and the ask is registered");
        assert!(!workspace.terminal_controlled(&slot), "while the park owns the keyboard");
        entry.terminal.close();
    }

    /// The crate's state crosses to the wire unchanged, so a model reading the
    /// tool result sees the same answer the classifier wrote.
    #[test]
    fn the_crates_state_crosses_verbatim() {
        let state = forge_terminal::State {
            running: true,
            exit: Some(forge_terminal::Exit { code: Some(3), signal: None }),
            source: forge_terminal::Source::Heuristic,
        };
        let wire = wire_state(&state);
        assert!(wire.running);
        assert_eq!(wire.exit, Some(TerminalExit { code: Some(3), signal: None }));
        assert_eq!(wire.source, TerminalSource::Heuristic);
    }

    /// forge-terminal duplicates the wire bounds because the leaf rule keeps
    /// it from depending on primitives; the two sets must stay equal, or a
    /// resize one half accepts the other refuses.
    #[test]
    fn the_terminal_bounds_match_the_wire_bounds() {
        assert_eq!(forge_terminal::terminal::MIN_COLS, forge_primitives::terminal::MIN_COLS);
        assert_eq!(forge_terminal::terminal::MAX_COLS, forge_primitives::terminal::MAX_COLS);
        assert_eq!(forge_terminal::terminal::MIN_ROWS, forge_primitives::terminal::MIN_ROWS);
        assert_eq!(forge_terminal::terminal::MAX_ROWS, forge_primitives::terminal::MAX_ROWS);
    }
}
