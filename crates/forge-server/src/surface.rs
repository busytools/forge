//! The surface a view uses: named read verbs by subject, returning values
//! that carry no view type, and one dispatch verb for what a view acts
//! with.
//!
//! [`ViewSurface::dispatch`] is a verb rather than an accessor, so a second
//! view is handed the commands it needs and not the whole core, and changes
//! arrive on [`ViewSurface::subscribe_client`].

pub mod accounts;
pub mod agents;
pub mod biometric;
pub mod board;
pub mod composer;
pub mod connectors;
pub mod dictate;
pub mod extensions;
pub mod inspector;
pub mod plugins;
pub mod reviews;
pub mod roster;
pub mod session;
pub mod threads;
pub mod upload;
pub mod usage;
pub mod vault;
pub mod voice;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use forge_primitives::SessionSlot;
use forge_workspace::{Command, DispatchError, Workspace};

pub use agents::{AgentRow, Agents, PendingKind};
pub use dictate::DictateView;
pub use extensions::{ExtensionsView, LspServerCheck};
pub use forge_primitives::document::DocumentRead;
// A view compares the values the surface hands it, so it needs their names
// too - re-exported here rather than reached for in the crates below, which
// a view does not name.
pub use forge_primitives::ConversationHistory;
pub use forge_workspace::env::cli_version::CliVersionInfo;
pub use forge_workspace::protocol::PendingAsk;
pub use forge_workspace::{DictateFailure, DictateModelState, DictateOutcome, LoadingState};
pub use roster::Roster;
pub use session::{SessionState, machine_turn};
pub use threads::{ThreadRef, Threads};

/// How long one whole-conversation read answers asks, while the transcript's
/// own bytes have not moved.
///
/// **A return is a burst of repairs, not a stream of new questions.** The
/// client's ordering gate asks one range per hole it finds after a hidden
/// spell, and each ask used to parse the whole transcript and every sub-agent
/// sidecar again: on 2026-12-04 a 38 MB transcript was read about twelve
/// times a second, writing 45,420 DEBUG lines over 2 min 13 s and spending the
/// server's CPU on identical parses. What the cache guarantees is **at most
/// one parse per window while its entry is held, plus one per change; empty,
/// over-bound and evicted reads are not kept.** An unchanged revision serves exactly
/// the rows a fresh read would, and a moved transcript, a moved sidecar or a
/// new delivered prompt takes a fresh read. The live orchestrator session's files
/// changed 0.70 times a second, so a burst that asked twelve times a second
/// parses at most about once a second (the window's own expiry) plus once per
/// change - a few a second, not twelve.
///
/// **The window bounds what an entry may still answer; it is not a retention
/// clock.** An expired entry is dropped by the seat's own next ask or by any
/// insert that sweeps the map, so between bursts a stale entry can stand until
/// the next insert; [`CONVERSATION_READ_CACHE_BYTES`] is what bounds the
/// memory.
///
/// The inputs the key does not carry are stated so a reader knows what can
/// still differ inside the window: the wall clock `now_ms` the re-key's
/// five-minute orphan expiry reads (a record exactly at the edge can pair one
/// ask and age out the next), and the cron-name store a row's block is
/// attached from (a cron created after the read is attached by the next one).
const CONVERSATION_READ_WINDOW: std::time::Duration = std::time::Duration::from_secs(1);

/// How much wire the repair reads may hold between them.
///
/// **A held read is a second copy of a seat's transcript, so it is charged
/// like one**: an upper bound on the wire bytes the read may parse (see
/// `TranscriptRevision::parsed_bytes`) plus the same per-message
/// overhead the conversation windows are charged
/// (`conversation_window::MESSAGE_OVERHEAD_BYTES`), evicting the oldest held
/// read once the total would pass this bound. The cache sits
/// outside `[server] conversation_memory_budget_bytes`, so this is its own
/// bound and the two are documented together.
///
/// **A read past the bound is never cached.** That is the largest seats, and
/// they keep the per-ask read this cache exists to remove; the bound is stated
/// here so the acceptance claims only the seats under it.
///
/// **Sized from the measured seat, with room for a second.** The live orchestrator
/// seat's read charged about 54.1 MB, so the 64 MiB bound (67.1 MB decimal)
/// left almost no room for the next seat's burst; 128 MiB holds two such
/// seats.
const CONVERSATION_READ_CACHE_BYTES: u64 = 128 * 1024 * 1024;

/// One seat's last whole read: the file revision it saw, the delivery state
/// its transforms saw, when it was taken, and the rows it produced.
struct CachedConversationRead {
    /// The occupant the read belongs to; a `/new` or `/resume` moves it.
    session: String,
    /// **The resolved working directory the read came from.** A revision is a
    /// fingerprint (lengths, mtimes, sidecar list), not a file identity: a
    /// seat whose cwd moves to a project holding a same-fingerprint copy of
    /// the transcript would otherwise be served the other file's rows. The
    /// cwd is what resolves the transcript's path, so equal cwds are equal
    /// paths.
    cwd: String,
    /// The on-disk state the rows were parsed from.
    revision: forge_workspace::userdata::catalog::scan::TranscriptRevision,
    /// The delivered state the read's re-key saw. **The whole stamp, not a
    /// sample**: the ring drops its oldest when it passes its cap, so a push
    /// and a pop inside one millisecond leave a length-and-newest-time key
    /// unchanged while the rows the re-key pairs have moved.
    delivered: forge_primitives::messages::DeliveredStamp,
    at: std::time::Instant,
    /// An upper bound on the wire bytes the read may parse (see
    /// `TranscriptRevision::parsed_bytes`) plus its per-message overhead,
    /// charged against [`CONVERSATION_READ_CACHE_BYTES`].
    charge: u64,
    read: Arc<ConversationHistory>,
}

/// Where a test interposes on a repair read: each of the next `passes` asks
/// parks with its pre-flight key until `parked` clears, then again until
/// `resume` clears, so a test can hold several asks past their miss and can
/// change the transcript between one ask's two keys. Test-only.
#[cfg(any(test, feature = "testing"))]
#[derive(Clone)]
pub struct ConversationReadGate {
    /// How many asks park here; each barrier takes this many plus the test.
    pub passes: usize,
    /// Each parked ask and the test meet here after the ask's pre-flight key.
    pub parked: Arc<std::sync::Barrier>,
    /// Each parked ask waits here until the test has made its change.
    pub resume: Arc<std::sync::Barrier>,
}

/// The armed form of [`ConversationReadGate`]: how many of its asks have yet
/// to pass. Spent and dropped when the last one takes its pass, so an ask
/// after the generation never parks alone.
#[cfg(any(test, feature = "testing"))]
struct ArmedReadGate {
    passes: usize,
    parked: Arc<std::sync::Barrier>,
    resume: Arc<std::sync::Barrier>,
}

/// The seats whose held reads give way to one more: oldest held first, until
/// `incoming` fits under `bound`. **The order is the entry's creation, not a
/// hit-refreshed recency**: a hit may not extend the window, so an entry's
/// age is also its expiry, and the eviction order is FIFO within it. Pure, so
/// the order is a test's to state.
fn evictions_for(
    held: &[(SessionSlot, std::time::Instant, u64)],
    incoming: u64,
    bound: u64,
) -> Vec<SessionSlot> {
    let mut ordered: Vec<&(SessionSlot, std::time::Instant, u64)> = held.iter().collect();
    ordered.sort_by_key(|(_, at, _)| *at);
    let mut total: u64 = held.iter().map(|(_, _, charge)| *charge).sum();
    let mut evicted = Vec::new();
    for (slot, _, charge) in ordered {
        if total.saturating_add(incoming) <= bound {
            break;
        }
        evicted.push(slot.clone());
        total = total.saturating_sub(*charge);
    }
    evicted
}

/// Why a lookup answered nothing, for the record that says a read happened.
#[derive(Clone, Copy)]
enum ReadMiss {
    /// No transcript file on disk to key a read by.
    NoFile,
    /// The seat held no read at all.
    NoEntry,
    /// The held read had outlived its window.
    Expired { age_ms: u64 },
    /// The held read was taken from other files or another delivery state.
    Moved { age_ms: u64 },
}

impl ReadMiss {
    /// The reason as a log record spells it.
    fn reason(self) -> &'static str {
        match self {
            Self::NoFile => "no transcript file",
            Self::NoEntry => "no held read",
            Self::Expired { .. } => "the held read expired",
            Self::Moved { .. } => "the held read's key moved",
        }
    }

    /// How old the entry that missed was, in milliseconds; 0 when none.
    fn prior_age_ms(self) -> u64 {
        match self {
            Self::Expired { age_ms } | Self::Moved { age_ms } => age_ms,
            Self::NoFile | Self::NoEntry => 0,
        }
    }
}

/// A view's read handle on the core.
pub struct ViewSurface {
    workspace: Arc<Workspace>,
    /// The pool's last scan and when it was taken, so a reader asking twice
    /// inside the window does not walk it twice. A `Mutex` rather than a
    /// second cache type: one report, one window.
    usage_cache:
        std::sync::Mutex<Option<(std::time::Instant, forge_primitives::token_usage::UsageReport)>>,
    /// Whether a pricing refresh is already out. The fetch crosses the
    /// network, so the ask that finds one running is not a reason for a
    /// second.
    pricing_refill: std::sync::atomic::AtomicBool,
    /// The one scan a cold cache runs: a second reader waits here rather than
    /// walking the pool beside the first.
    usage_scan: tokio::sync::Mutex<()>,
    /// How many scans were started, so a test can prove two misses ran one.
    #[cfg(any(test, feature = "testing"))]
    usage_scans: std::sync::atomic::AtomicU64,
    /// Holds every miss at one point, so the race the guard covers is a
    /// barrier rather than a large pool that might finish first.
    #[cfg(any(test, feature = "testing"))]
    usage_gate: std::sync::Mutex<Option<Arc<tokio::sync::Barrier>>>,
    /// The shared-file inbox every connection's uploads land in. Process-wide
    /// because an upload outlives the connection that began it: a reconnected
    /// client resumes the same entry.
    uploads: Arc<upload::Uploads>,
    /// The last whole read per seat, so a catch-up burst's repairs share one
    /// parse (see [`CONVERSATION_READ_WINDOW`]).
    conversation_reads:
        std::sync::Mutex<std::collections::HashMap<SessionSlot, CachedConversationRead>>,
    /// How long a held read may still answer, in milliseconds: the window is
    /// a field rather than the constant so a test drives expiry instead of
    /// racing a real clock.
    conversation_read_window_ms: std::sync::atomic::AtomicU64,
    /// The total wire the held reads may reach, as a field for the same
    /// reason: a test can force an eviction without a 128 MiB transcript.
    conversation_read_cache_bytes: std::sync::atomic::AtomicU64,
    /// One read in flight per seat: two asks that missed together parse once,
    /// and the follower re-checks the map after the leader's read lands.
    /// Pruned by [`Self::release_flight`] so the map holds no lock per seat
    /// the process ever asked for.
    conversation_read_flights:
        std::sync::Mutex<std::collections::HashMap<SessionSlot, Arc<std::sync::Mutex<()>>>>,
    /// Where a test parks a generation of asks between their miss and their
    /// flight, so they all miss before any reads, and can change the files
    /// between an ask's pre-flight key and its post-wait key. Test-only.
    #[cfg(any(test, feature = "testing"))]
    conversation_read_gate: std::sync::Mutex<Option<ArmedReadGate>>,
    /// How many whole reads were parsed, so a test can prove a burst shared
    /// one and a changed file took a fresh one.
    #[cfg(any(test, feature = "testing"))]
    conversation_reads_run: std::sync::atomic::AtomicU64,
}

/// The update the core emits, re-exported: it is the workspace-to-view
/// protocol already, so a view subscribes to it rather than to a second
/// vocabulary this crate would have to keep in step.
pub use forge_workspace::SeatUpdate;
pub use forge_workspace::SessionUpdate;

/// The wire shape a turn that finished arrives as. A view marking a
/// completion reads the `Result` through this rather than deciding for
/// itself which results count.
pub fn is_success_result(is_error: bool, subtype: &str) -> bool {
    !is_error && subtype == "success"
}

/// A `[server]` size key in KB as bytes: `0` means no bound (`tool_record_cap_kb`
/// serves the records whole, `first_frame_cap_kb` the page the turn count asks
/// for), and a value too large for this machine is clamped rather than
/// truncated to zero.
fn cap_bytes(kb: u64) -> usize {
    if kb == 0 {
        usize::MAX
    } else {
        usize::try_from(kb.saturating_mul(1024)).unwrap_or(usize::MAX)
    }
}

impl ViewSurface {
    pub fn new(workspace: Arc<Workspace>) -> Self {
        let uploads = upload::Uploads::new(workspace.app_support_dir());
        Self {
            workspace,
            usage_cache: std::sync::Mutex::new(None),
            pricing_refill: std::sync::atomic::AtomicBool::new(false),
            usage_scan: tokio::sync::Mutex::new(()),
            #[cfg(any(test, feature = "testing"))]
            usage_scans: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            usage_gate: std::sync::Mutex::new(None),
            uploads: Arc::new(uploads),
            conversation_reads: std::sync::Mutex::new(std::collections::HashMap::new()),
            conversation_read_window_ms: std::sync::atomic::AtomicU64::new(
                u64::try_from(CONVERSATION_READ_WINDOW.as_millis()).unwrap_or(u64::MAX),
            ),
            conversation_read_cache_bytes: std::sync::atomic::AtomicU64::new(
                CONVERSATION_READ_CACHE_BYTES,
            ),
            conversation_read_flights: std::sync::Mutex::new(std::collections::HashMap::new()),
            #[cfg(any(test, feature = "testing"))]
            conversation_read_gate: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            conversation_reads_run: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// The shared-file inbox: an upload's registry and its partial files.
    ///
    /// **Every operation on it is blocking I/O**, so a caller runs each on a
    /// blocking thread rather than on the connection's loop.
    pub fn uploads(&self) -> &Arc<upload::Uploads> {
        &self.uploads
    }

    /// The terminal a client asked to view, with this connection counted as
    /// a viewer. **An attach naming a terminal the seat no longer has is
    /// refused**; an attach naming none opens the seat's terminal, which is
    /// the person's door on a seat no agent has touched.
    pub fn terminal_attach_or_open(
        &self,
        seat: &SessionSlot,
        id: Option<u16>,
    ) -> Result<Arc<forge_workspace::terminal::TerminalEntry>, String> {
        let entry = match id {
            Some(id) => self.workspace.terminal_by_id(seat, id)?,
            // **The person's door on an untouched seat.** An attach that
            // names no terminal opens the seat's, creating it on first use.
            None => self.workspace.open_terminal(seat)?,
        };
        entry.attached.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(entry)
    }

    /// The person's own take: always explicit, and landing even during a
    /// parked hand-off, whose surface opens as a viewer's.
    pub fn take_terminal_control(
        &self,
        seat: &SessionSlot,
        id: u16,
        viewer: u64,
    ) -> Result<(), String> {
        self.workspace.take_terminal_control(seat, id, viewer)
    }

    /// The person's close door: end the terminal's process group.
    pub fn terminal_close(&self, seat: &SessionSlot, id: u16) -> Result<(), String> {
        self.workspace.terminal_by_id(seat, id)?;
        self.workspace.close_terminal(seat);
        Ok(())
    }

    /// The attached surface changed size.
    pub fn terminal_resize(
        &self,
        seat: &SessionSlot,
        id: u16,
        cols: u16,
        rows: u16,
    ) -> Result<(), String> {
        let entry = self.workspace.terminal_by_id(seat, id)?;
        entry.terminal.resize(cols, rows).map_err(|error| error.to_string())
    }

    /// The person's own keystrokes, written to the PTY. They are not logged
    /// or forwarded, but the shell may echo them onto the screen the terminal
    /// tools read once the hand-off resolves.
    pub fn terminal_write(&self, seat: &SessionSlot, id: u16, bytes: &[u8]) -> Result<(), String> {
        let entry = self.workspace.terminal_by_id(seat, id)?;
        entry.terminal.write_bytes(bytes).map_err(|error| error.to_string())
    }

    /// Whether a hand-off parked on the seat's terminal owns its input.
    pub fn terminal_held(&self, seat: &SessionSlot) -> bool {
        self.workspace.terminal_held(seat)
    }

    /// The seat's terminal as the record draws it, when it has one.
    pub fn terminal(
        &self,
        seat: &SessionSlot,
    ) -> Option<forge_primitives::terminal::TerminalSummary> {
        let held = self.workspace.terminal_held(seat);
        self.workspace.terminal_if_any(seat).map(|entry| entry.summary(seat, held))
    }

    /// How many pool scans this surface started. Test-only: the single-flight
    /// guard's whole claim is that two concurrent misses start one.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_usage_scans(&self) -> u64 {
        self.usage_scans.load(std::sync::atomic::Ordering::Acquire)
    }

    /// How many whole transcript reads this surface parsed. Test-only: the
    /// repair burst's whole claim is that several asks share one.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_conversation_reads(&self) -> u64 {
        self.conversation_reads_run.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Drive the repair read's validity window, so a test states expiry
    /// rather than racing a real second. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn set_conversation_read_window(&self, window: std::time::Duration) {
        self.conversation_read_window_ms.store(
            u64::try_from(window.as_millis()).unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// Drive the repair cache's byte bound, so a test forces an eviction or
    /// the over-bound skip without a 128 MiB transcript. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn set_conversation_read_cache_bytes(&self, bytes: u64) {
        self.conversation_read_cache_bytes.store(bytes, std::sync::atomic::Ordering::Relaxed);
    }

    /// Park the next `passes` asks between their miss and their flight, so
    /// they all miss before any reads, and hold a second barrier a test
    /// clears after changing the files the key is taken from. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_conversation_read_gate(&self, gate: ConversationReadGate) {
        *self.conversation_read_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(ArmedReadGate { passes: gate.passes, parked: gate.parked, resume: gate.resume });
    }

    /// **One generation, `passes` asks wide.** Each ask that reaches the
    /// gate takes one pass and parks; the seed is spent and dropped when the
    /// last one takes its own, so an ask after the generation - or after the
    /// scope's assertion - passes straight through instead of parking alone.
    #[cfg(any(test, feature = "testing"))]
    fn pass_test_conversation_read_gate(&self) {
        let mut held =
            self.conversation_read_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut spent = false;
        let gate = match held.as_mut() {
            Some(state) if state.passes > 0 => {
                state.passes -= 1;
                spent = state.passes == 0;
                Some((Arc::clone(&state.parked), Arc::clone(&state.resume)))
            }
            _ => None,
        };
        if spent {
            *held = None;
        }
        drop(held);
        if let Some((parked, resume)) = gate {
            parked.wait();
            resume.wait();
        }
    }

    /// Hold every usage miss here until the test lets it go. Test-only, and
    /// `None` outside the tests that seed one.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_test_usage_gate(&self, gate: Arc<tokio::sync::Barrier>) {
        *self.usage_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(gate);
    }

    #[cfg(any(test, feature = "testing"))]
    async fn pass_test_usage_gate(&self) {
        let gate =
            self.usage_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some(gate) = gate {
            gate.wait().await;
        }
    }

    /// The byte cap one frame's `tool_use_result` may reach in a served
    /// page (#2374): `[server] tool_record_cap_kb`, with `0` meaning whole.
    pub fn tool_record_cap_bytes(&self) -> usize {
        cap_bytes(self.workspace.server_config().tool_record_cap_kb)
    }

    /// The conversation bytes a session's first snapshot may carry:
    /// `[server] first_frame_cap_kb`, with `0` meaning the turn count alone
    /// decides the page.
    pub fn first_frame_cap_bytes(&self) -> usize {
        cap_bytes(self.workspace.server_config().first_frame_cap_kb)
    }

    /// The conversation bytes a `more` page may carry:
    /// `[server] more_page_cap_kb`, with `0` meaning the turn count alone
    /// decides the page.
    pub fn more_page_cap_bytes(&self) -> usize {
        cap_bytes(self.workspace.server_config().more_page_cap_kb)
    }

    /// Dispatch one command to the core, which is how a view acts rather
    /// than only reads.
    ///
    /// A verb rather than an accessor, on purpose: a second view is handed
    /// the writes it needs and not the whole core, so nothing here grows a
    /// way to reach the workspace itself.
    pub fn dispatch(&self, command: Command) -> Result<(), DispatchError> {
        // A view's entry rather than the core's: the press is routed through
        // the view's own door, and no frame marks who sent it since v27.
        self.workspace.dispatch_from_view(command)
    }

    /// The last fatal error, or `None` when nothing has failed fatally.
    ///
    /// App-level rather than the seat's: it names a startup that could not
    /// happen. It is held because the update carries no state of its own,
    /// so a view that attached afterwards has no other way to learn of it.
    pub fn fatal_error(&self) -> Option<forge_primitives::error::AppError> {
        self.workspace.last_fatal_error()
    }

    /// The statuspage's last answer, or `None`.
    ///
    /// App-level: the answer is the same for every viewer, so the core
    /// probes it once and every view reads this rather than fetching its
    /// own. `None` covers both a healthy statuspage and one that could not
    /// be reached, which is the fetch's own contract.
    pub fn service_status(&self) -> Option<forge_primitives::cloud::service_status::ServiceIssue> {
        self.workspace.service_status()
    }

    /// What the seat at `slot` is holding, with a draft leading and the rest
    /// oldest first, so a view that attached after a prompt landed still
    /// draws what it offers. Empty when the seat is holding nothing.
    pub fn pending_asks(&self, slot: &SessionSlot) -> Vec<PendingAsk> {
        self.workspace.pending_asks(slot)
    }

    /// The core's own update stream for a consumer that reads it WITHOUT
    /// answering.
    ///
    /// **The caller this exists for is a process-wide fold.** It folds into
    /// state of its own and never replies, so the answering role would hand
    /// it the browser and terminal hand-offs it has no surface to draw.
    ///
    /// A view with a dock to answer from takes [`Self::subscribe_client`].
    pub fn subscribe_mirror(&self) -> tokio::sync::mpsc::UnboundedReceiver<SeatUpdate> {
        self.workspace.subscribe_mirror()
    }

    /// The core's stream for a connecting client, registered with the
    /// role that client declared.
    ///
    /// **A stream carries what follows its own subscribe and nothing
    /// before it**, whatever the role: a client that attaches late reads what
    /// it missed from the subject's snapshot.
    ///
    /// The role decides one thing: whether the browser and terminal hand-offs
    /// may raise on this connection. `answering` is the client's own statement
    /// that it can show and answer one.
    pub fn subscribe_client(
        &self,
        answering: bool,
    ) -> tokio::sync::mpsc::UnboundedReceiver<SeatUpdate> {
        if answering {
            self.workspace.subscribe_answerer()
        } else {
            self.workspace.subscribe_mirror()
        }
    }

    /// The projects, their sessions, and the per-project lists the home
    /// page renders.
    pub fn roster(&self) -> Roster {
        Roster::collect(Arc::clone(&self.workspace))
    }

    /// One session's operational state. `cwd_raw` is the caller's own
    /// cwd for the session, which a git thread's worktree overrides.
    pub fn session(&self, slot: &SessionSlot, cwd_raw: &Path) -> SessionState {
        SessionState::collect(&self.workspace, slot, cwd_raw)
    }

    /// The directory `slot` works in: its project's root, or the worktree a
    /// git thread was forked into.
    ///
    /// **The cheap door, not [`crate::surface::Roster::cwd_for`].** A roster
    /// read collects every project's view; the transport asks this once per
    /// update it routes to decide whether another session's news moves a
    /// seat's resume list, which a roster read per frame cannot pay.
    pub fn cwd_for_session(&self, slot: &SessionSlot) -> Option<std::path::PathBuf> {
        self.workspace.cwd_for_session(slot).map(std::path::PathBuf::from)
    }

    /// The number `slot`'s next frame will be minted under: the read a
    /// client makes when it attaches. It belongs to the epoch its occupant
    /// names - a seat whose occupant changed starts over at 1 - so the two
    /// are read together.
    pub fn seat_next_seq(&self, slot: &SessionSlot) -> u64 {
        self.workspace.seat_next_seq(slot)
    }

    /// The frames `slot`'s stream emitted under the numbers in `from..=to`,
    /// oldest first: the answer to a client's range ask while the seat's own
    /// window holds them.
    pub fn seat_frames_between(&self, slot: &SessionSlot, from: u64, to: u64) -> Vec<SeatUpdate> {
        self.workspace.seat_frames_between(slot, from, to)
    }

    /// The oldest number `slot`'s window still holds, `None` for a seat that
    /// has emitted nothing: what tells a range answered from memory from one
    /// that has to be read off the transcript.
    pub fn seat_oldest_kept_seq(&self, slot: &SessionSlot) -> Option<u64> {
        self.workspace.seat_oldest_kept_seq(slot)
    }

    /// How many of the numbers in `from..=to` on `slot`'s stream no window
    /// holds: the frames that close an epoch are numbered but kept out of the
    /// ring, so a reader measuring whether a copy covers a stretch leaves them
    /// out of what it must account for.
    pub fn seat_unringed_between(&self, slot: &SessionSlot, from: u64, to: u64) -> u64 {
        self.workspace.seat_unringed_between(slot, from, to)
    }

    /// How many times `slot`'s stream has compacted: what a copy rebuilt from
    /// the seat's window reports, since the window holds only the boundaries
    /// after its front.
    pub fn seat_compaction_count(&self, slot: &SessionSlot) -> u32 {
        self.workspace.seat_compaction_count(slot)
    }

    /// How many times `slot`'s stream had compacted before frame `seq`: the
    /// count a copy rebuilt from the window seeds with, so the boundaries it
    /// applies are counted exactly once.
    pub fn seat_compaction_count_before(&self, slot: &SessionSlot, seq: u64) -> u32 {
        self.workspace.seat_compaction_count_before(slot, seq)
    }

    /// Whether `slot`'s latest epoch-opening seal carried rows, which no ring
    /// holds.
    pub fn seat_epoch_opened_with_rows(&self, slot: &SessionSlot) -> bool {
        self.workspace.seat_epoch_opened_with_rows(slot)
    }

    /// The live threads, per project.
    pub fn threads(&self) -> Threads {
        Threads::collect(Arc::clone(&self.workspace))
    }

    /// The installed and npm-published `claude` CLI versions. The same
    /// answer for every viewer, so the core holds it and a change arrives
    /// as `SessionUpdate::CliVersionChanged`; `None` until the boot probe
    /// lands.
    pub fn cli_version(&self) -> Option<CliVersionInfo> {
        self.workspace.cli_version()
    }

    /// The live `[server]` snapshot, read by the socket's origin gate on
    /// every upgrade so a reload's new allowances apply to the next
    /// connection without a restart.
    pub fn server_config(&self) -> forge_primitives::ServerConfig {
        self.workspace.server_config()
    }

    /// The `[client]` settings a connection greets with. Read when the
    /// connection opens, so an edit applies to the next connection.
    pub fn client_config(&self) -> forge_primitives::ClientConfig {
        self.workspace.client_config()
    }

    /// One document, read out of the seat's own tree for a viewer's route.
    ///
    /// `path` resolves against the session's working directory and
    /// `reviewable` is what the hand-off flagged; both go to the read in
    /// `forge_agent::env::documents`, whose refusals are the sentences a
    /// route draws and a refused hand-off returns. The seat's project's
    /// `document_roots` go with them, so a document the hand-off accepted
    /// opens here too. The read is blocking (a file off disk), so a
    /// caller offloads it rather than running it in a handler.
    pub fn read_document(
        &self,
        seat: &SessionSlot,
        path: &str,
        reviewable: bool,
    ) -> Result<DocumentRead, String> {
        let Some(cwd) = self.roster().cwd_for(seat) else {
            return Err(format!("forge holds no session for {}", seat.display()));
        };
        forge_workspace::env::documents::read(
            &cwd,
            &self.roster().document_roots_for(seat),
            path,
            reviewable,
            self.workspace.document_max_bytes(),
        )
        .map_err(|refusal| refusal.to_string())
    }

    /// The byte ceiling every whole-file read takes, which the record's
    /// whole-file anchor fallback shares with the review page's expansion.
    pub fn document_max_bytes(&self) -> u64 {
        self.workspace.document_max_bytes()
    }

    /// One file's whole content at a revision, for a review page's
    /// between-hunk expansion.
    ///
    /// `sha` names the revision - a commit's own tree for a commit scope -
    /// and `None` reads the seat's branch tip, which is the new side of the
    /// all-changes diff. The read is bounded by the same ceiling a document
    /// read is, and a file cut at that ceiling answers the lines it carried,
    /// flagged, rather than refusing: the gaps those lines reach are still
    /// worth drawing.
    ///
    /// **`None` is the branch tip read NOW, and it is stated rather than
    /// pinned for want of anything to pin it to.** The record's diff was
    /// scanned from this same seat, but it carries no revision for its
    /// branch layer - its commit chain names only the commits ahead of the
    /// default - so a branch that moves between the record's read and the
    /// reader's ask can draw newer lines against frozen hunks. The window is
    /// the record's age, the page draws its own controls only for lines the
    /// read reaches, and the alternative (carrying the scanned revision on
    /// the record, and a wire field with it) buys a race nobody has hit for
    /// a field every reader would pay.
    pub async fn file_content(
        &self,
        seat: &SessionSlot,
        path: &str,
        sha: Option<&str>,
    ) -> Result<forge_workspace::env::git_diff::file::FileLines, String> {
        let Some(cwd) = self.roster().cwd_for(seat) else {
            return Err(format!("forge holds no session for {}", seat.display()));
        };
        forge_workspace::env::git_diff::file::read_file_lines(
            &cwd,
            sha.unwrap_or("HEAD"),
            path,
            self.workspace.document_max_bytes(),
        )
        .await
        .map_err(|refusal| refusal.to_string())
    }

    /// The conversation the session at `slot` holds, read from its own
    /// transcript on disk: the same read a resume performs, for a view
    /// that arrived after the session was already running or one opening a
    /// seat that is asleep (the id is the live occupant's when there is one,
    /// and the store's own row otherwise - `transcript_place` resolves it).
    ///
    /// Subscribe first, then call this. The read is the baseline the stream
    /// is applied on top of, so a message may be in both: a view resolves
    /// that by dropping the stream's copy when the read already carries its
    /// id, and reading first instead would lose whatever arrived in between,
    /// which no later read brings back.
    ///
    /// A prompt the workspace injects draws its stream row under the id it was
    /// dispatched with, and the CLI records that same id on the row this read
    /// returns, so the two halves reconcile by id like any other row - the
    /// delivery-failure notice included, whose forged row carries the prompt's
    /// own id.
    ///
    /// This reads a whole transcript off disk on the calling thread, with no
    /// size cap: a real session costs milliseconds, and the largest
    /// transcript on this machine 2.5 s in a release build. A caller must
    /// offload it rather than run it in a handler, the way this project's
    /// other async work does with a spawned task on its own channel.
    ///
    /// `cwd_raw` is the session's own cwd, which a git thread's worktree
    /// overrides. An empty `cwd_raw` resolves to the slot's recorded path,
    /// because the read's no-directory arm walks every `projects/` directory
    /// for the first file named after the session: that pays the walk per
    /// call and takes whichever copy of the same session it meets first. A
    /// slot with no live session, or one whose cwd no record places, reads as
    /// an empty conversation, and records which of the two it was, so a view
    /// drawing nothing can say which of them it met rather than only that it
    /// has nothing to draw.
    ///
    /// **This is the surface's read for a view that does not hold its own,
    /// and the transport reads it only for a seat it holds nothing for.**
    /// A live seat's conversation is the one the session task seeds, so no
    /// request walks a file for it; a sleeping one has no task to ask and
    /// this read is what answers it (`transport::wire::seed_from_transcript`).
    /// A view keeps its own copy in session state. The verb's other
    /// callers are the surface's own tests and the measurement harness, which
    /// is what a surface test is for rather than a sign it is unused.
    pub fn conversation(&self, slot: &SessionSlot, cwd_raw: &Path) -> ConversationHistory {
        let Some((session_id, cwd)) = self.transcript_place(slot, cwd_raw) else {
            return ConversationHistory::default();
        };
        self.read_conversation(slot, &session_id, &cwd)
    }

    /// [`Self::conversation`] as a shared read a burst can reuse, so a caller
    /// that serves a slice rather than the whole record - a seat-range repair
    /// - clones only what it serves.
    ///
    /// **A burst of repairs shares one parse.** A return after a hidden spell
    /// has the client asking range after range, and every ask used to read
    /// the transcript from disk again; the read answers the burst for up to
    /// [`CONVERSATION_READ_WINDOW`] and is keyed by the files' own revision
    /// and the delivery state, so an unchanged transcript answers every ask in
    /// the burst from the first parse and anything that moved is read fresh.
    /// **The window is validity, not retention**: an expired entry stands in
    /// the map until the next insert sweeps it, and the cache's own bound is
    /// what keeps the memory. Two asks that miss together share one read
    /// through the seat's flight.
    pub(crate) fn conversation_shared(
        &self,
        slot: &SessionSlot,
        cwd_raw: &Path,
    ) -> Option<Arc<ConversationHistory>> {
        let (session_id, cwd) = self.transcript_place(slot, cwd_raw)?;
        let (revision, delivered) = self.conversation_key(slot, &session_id, &cwd);
        // **The pre-flight miss is kept.** Its lookup is the one that drops
        // a stale entry, so the post-wait lookup then finds nothing; without
        // this the record would say "no held read" for a read that was
        // replaced after its files moved.
        let preflight =
            match self.held_conversation(slot, &session_id, &cwd, revision.as_ref(), &delivered) {
                Ok(read) => return Some(read),
                Err(miss) => miss,
            };
        // **One read in flight per seat.** Two asks that missed together
        // would otherwise parse the same file twice; the follower waits here
        // and finds the leader's read in the map above.
        let flight = {
            let mut flights = self
                .conversation_read_flights
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(flights.entry(slot.clone()).or_default())
        };
        #[cfg(any(test, feature = "testing"))]
        self.pass_test_conversation_read_gate();
        let flying = flight.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // **The key this ask reads and keeps under is the one after the
        // wait.** A follower that kept its pre-wait revision or stamp could
        // drop a newer valid entry another ask just stored and parse again
        // behind it; an old key would also hold rows under files that have
        // already moved.
        let Some((session_id, cwd)) = self.transcript_place(slot, cwd_raw) else {
            drop(flying);
            drop(flight);
            self.release_flight();
            return None;
        };
        let (revision, delivered) = self.conversation_key(slot, &session_id, &cwd);
        let miss =
            match self.held_conversation(slot, &session_id, &cwd, revision.as_ref(), &delivered) {
                Ok(read) => {
                    drop(flying);
                    drop(flight);
                    self.release_flight();
                    return Some(read);
                }
                // **The pre-flight lookup already dropped the stale entry**,
                // so its own miss is this ask's reason when the post-wait
                // lookup finds nothing: otherwise a re-read after a file move
                // would report itself as a first read.
                Err(ReadMiss::NoEntry) => preflight,
                Err(miss) => miss,
            };
        let history = Arc::new(self.read_conversation(slot, &session_id, &cwd));
        self.keep_conversation(slot, &session_id, &cwd, revision, delivered, &history, miss);
        drop(flying);
        drop(flight);
        self.release_flight();
        Some(history)
    }

    /// The key a read of `slot`'s transcript would be taken under right now:
    /// the files' own revision and the delivery stamp the transforms read.
    fn conversation_key(
        &self,
        slot: &SessionSlot,
        session_id: &str,
        cwd: &str,
    ) -> (
        Option<forge_workspace::userdata::catalog::scan::TranscriptRevision>,
        forge_primitives::messages::DeliveredStamp,
    ) {
        (
            forge_workspace::userdata::catalog::scan::transcript_revision(
                self.workspace.config_dir(),
                session_id,
                Some(cwd),
            ),
            self.workspace.delivered_stamp(slot),
        )
    }

    /// Let every seat's flight go that no ask holds.
    ///
    /// **A sweep, not the caller's entry alone.** Two asks leaving the same
    /// seat at once each see the other's clone, so neither can tell the entry
    /// is unheld; the caller drops its own clone first, and whoever runs this
    /// last finds it at one. Entries another ask still holds, or is about to
    /// wait on, stay.
    fn release_flight(&self) {
        let mut flights = self
            .conversation_read_flights
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        flights.retain(|_, held| Arc::strong_count(held) > 1);
    }

    /// The held read `slot`'s current files and delivery state can answer
    /// with, and the entry dropped when they cannot:
    /// **an entry past its window or past its key answers nothing again**, so
    /// an ask that turns out to need a fresh read does not leave it standing.
    /// The miss says why, for the record the read writes.
    fn held_conversation(
        &self,
        slot: &SessionSlot,
        session_id: &str,
        cwd: &str,
        revision: Option<&forge_workspace::userdata::catalog::scan::TranscriptRevision>,
        delivered: &forge_primitives::messages::DeliveredStamp,
    ) -> Result<Arc<ConversationHistory>, ReadMiss> {
        let Some(revision) = revision else {
            // **A vanished transcript still drops its held entry**, so the
            // "dropped by the seat's own next ask" the window doc promises
            // holds for this path too.
            self.conversation_reads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(slot);
            return Err(ReadMiss::NoFile);
        };
        let window = std::time::Duration::from_millis(
            self.conversation_read_window_ms.load(std::sync::atomic::Ordering::Relaxed),
        );
        let mut reads =
            self.conversation_reads.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(cached) = reads.get(slot) else {
            return Err(ReadMiss::NoEntry);
        };
        let age = cached.at.elapsed();
        if cached.session == session_id
            && cached.cwd == cwd
            && &cached.revision == revision
            && &cached.delivered == delivered
            && age < window
        {
            return Ok(Arc::clone(&cached.read));
        }
        reads.remove(slot);
        let age_ms = u64::try_from(age.as_millis()).unwrap_or(u64::MAX);
        if age >= window {
            Err(ReadMiss::Expired { age_ms })
        } else {
            Err(ReadMiss::Moved { age_ms })
        }
    }

    /// Hold `history` for the next ask, if the next ask could hit it and the
    /// cache's bound can take it.
    ///
    /// **An empty read is not kept.** It is what a transcript that could not
    /// be opened answers with, and holding that emptiness for the window would
    /// answer every ask in the burst from a file that was there to retry.
    fn keep_conversation(
        &self,
        slot: &SessionSlot,
        session_id: &str,
        cwd: &str,
        revision: Option<forge_workspace::userdata::catalog::scan::TranscriptRevision>,
        delivered: forge_primitives::messages::DeliveredStamp,
        history: &Arc<ConversationHistory>,
        miss: ReadMiss,
    ) {
        let Some(revision) = revision else {
            tracing::debug!(
                event_name = "conversation_read_uncached",
                slot = %slot.display(),
                reason = miss.reason(),
                "the whole transcript read is not kept: there is no file to key it by, so a \
                 file that appears is read on the next ask",
            );
            return;
        };
        if history.messages.is_empty() {
            tracing::debug!(
                event_name = "conversation_read_uncached",
                slot = %slot.display(),
                reason = "the read answered empty",
                "the whole transcript read is not kept: an empty answer is not cached, so a \
                 transcript that could not be read is retried on the next ask",
            );
            return;
        }
        let overhead = u64::try_from(
            forge_workspace::conversation_window::MESSAGE_OVERHEAD_BYTES
                .saturating_mul(history.messages.len()),
        )
        .unwrap_or(u64::MAX);
        let charge = revision.parsed_bytes().saturating_add(overhead);
        let bound = self.conversation_read_cache_bytes.load(std::sync::atomic::Ordering::Relaxed);
        let window = std::time::Duration::from_millis(
            self.conversation_read_window_ms.load(std::sync::atomic::Ordering::Relaxed),
        );
        let mut reads =
            self.conversation_reads.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        reads.retain(|_, cached| cached.at.elapsed() < window);
        if charge > bound {
            tracing::debug!(
                event_name = "conversation_read_uncached",
                slot = %slot.display(),
                charge,
                bound,
                reason = "the read is past the cache's bound",
                "the whole transcript read is not kept: it is past the repair cache's bound, so \
                 the next ask reads the file again",
            );
            return;
        }
        let held: Vec<(SessionSlot, std::time::Instant, u64)> =
            reads.iter().map(|(seat, cached)| (seat.clone(), cached.at, cached.charge)).collect();
        let evicted = evictions_for(&held, charge, bound);
        for seat in &evicted {
            reads.remove(seat);
        }
        let total = reads.values().map(|cached| cached.charge).sum::<u64>().saturating_add(charge);
        reads.insert(
            slot.clone(),
            CachedConversationRead {
                session: session_id.to_owned(),
                cwd: cwd.to_owned(),
                revision,
                delivered,
                at: std::time::Instant::now(),
                charge,
                read: Arc::clone(history),
            },
        );
        let evicted = evicted.iter().map(SessionSlot::display).collect::<Vec<_>>().join(",");
        tracing::debug!(
            event_name = "conversation_read_cached",
            slot = %slot.display(),
            charge,
            bound,
            total,
            evicted = %evicted,
            miss = miss.reason(),
            prior_age_ms = miss.prior_age_ms(),
            "a whole transcript read is kept for the repair burst",
        );
    }

    /// One whole read of a placed session's transcript, with the transforms
    /// every path that serves the record shares.
    fn read_conversation(
        &self,
        slot: &SessionSlot,
        session_id: &str,
        cwd: &str,
    ) -> ConversationHistory {
        // **Every parse passes here**, so this is where a read is counted:
        // the burst's claim is that several asks share one, and the transport
        // test reads this to prove the call site still takes the shared path.
        #[cfg(any(test, feature = "testing"))]
        self.conversation_reads_run.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // **A dispatch row's expansion is drawn from these frames.** The
        // page carries the sub-agent's own rows so the chat can render the
        // timeline under the call; the row list skips them client-side
        // (#1763).
        let read = forge_workspace::session_history(self.workspace.config_dir(), session_id, cwd);
        // **The page carries the delivery id, not the CLI's** (#3073). A
        // prompt pressed into a running turn comes back from the transcript
        // under an id the CLI minted; this process's own record of what it
        // drew puts its id back, so a client holds one id for one prompt and
        // the live row and the page row are the same row.
        let delivered = self.workspace.delivered_log(slot);
        let mut messages = crate::transcript::rekey_delivered(
            crate::transcript::notices_as_blocks(read.messages),
            &delivered,
            crate::transcript::now_ms(),
        );
        // **The read half of the row's own block**, attached where the
        // transcript is read so every path cut from it - the cold open, a page
        // below the held window, the seed a reconnect takes - serves the same
        // row the live frame drew.
        self.workspace.attach_cron_blocks(slot, &mut messages);
        ConversationHistory {
            messages,
            compaction_count: read.compaction_count,
            session_id: Some(session_id.to_owned()),
        }
    }

    /// The rows of `slot`'s transcript that sit strictly before `below`, for a
    /// paging read that has walked below the held window's floor.
    ///
    /// **A bounded row read.** `below` is the row the page above stopped at -
    /// the id it carries and, once a read has seen it, the byte it starts at -
    /// and `None` reads the file's own newest rows, which is what a walk asks
    /// for on a window that holds no row to name. `None` when the transcript
    /// cannot answer: no session for the slot, no file, or an anchor the file
    /// does not carry.
    pub fn transcript_rows(
        &self,
        slot: &SessionSlot,
        cwd_raw: &Path,
        below: Option<&forge_primitives::TranscriptAnchor>,
        rows: usize,
    ) -> Option<forge_primitives::TranscriptSpan> {
        let (session_id, cwd) = self.transcript_place(slot, cwd_raw)?;
        let mut span = forge_workspace::transcript_rows(
            self.workspace.config_dir(),
            &session_id,
            &cwd,
            below,
            rows,
        )?;
        self.workspace.attach_cron_blocks(slot, &mut span.messages);
        Some(span)
    }

    /// The session id and the working directory a transcript read for `slot`
    /// needs, each unmet case recorded as it was met.
    ///
    /// **The id is the live occupant's when there is one, and the store's own
    /// row otherwise.** A sleeping seat still has a session - the one a wake
    /// resumes - and its transcript is what a view opening on it reads, so a
    /// read that resolved only pooled sessions drew a sleeping seat empty.
    fn transcript_place(&self, slot: &SessionSlot, cwd_raw: &Path) -> Option<(String, String)> {
        let Some(session_id) = self.workspace.transcript_session_id_for(slot) else {
            tracing::debug!(
                event_name = "conversation_no_session",
                org = slot.org(),
                project = slot.project(),
                label = slot.label(),
                "no session is recorded for this slot - nothing live and no stored id - \
                 so nothing here can find its transcript; drawing the conversation empty",
            );
            return None;
        };
        let cwd_raw = if cwd_raw.as_os_str().is_empty() {
            let Some(recorded) = self.workspace.cwd_for_session(slot) else {
                tracing::debug!(
                    event_name = "conversation_cwd_unplaced",
                    org = slot.org(),
                    project = slot.project(),
                    label = slot.label(),
                    session_id = %session_id,
                    "no record places this session's working directory, so its transcript \
                     cannot be looked up; drawing the conversation empty",
                );
                return None;
            };
            PathBuf::from(recorded)
        } else {
            cwd_raw.to_path_buf()
        };
        let cwd = self.workspace.git_scan_cwd_for_session(slot, &cwd_raw);
        Some((session_id, cwd.to_string_lossy().into_owned()))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use forge_primitives::{Message, SessionSlot};
    use forge_workspace::Workspace;

    use super::{ConversationHistory, ConversationReadGate, ViewSurface, evictions_for};
    use crate::test_support::logged;

    /// The claude versions are facts about the world rather than about a
    /// viewer, so a view reads the core's answer instead of probing for
    /// itself: nothing probed yet reads as nothing.
    #[tokio::test]
    async fn the_surface_reads_the_claude_version_the_core_holds() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));

        assert!(surface.cli_version().is_none(), "nothing probed yet reads as nothing");

        workspace.seed_test_cli_version(Some("2.1.156"), Some("2.1.201"));
        let held = surface.cli_version().expect("the core's snapshot reaches the view");

        assert_eq!(
            held.installed.as_deref(),
            Some("2.1.156"),
            "the verb carries the installed version the core holds",
        );
        assert_eq!(held.latest.as_deref(), Some("2.1.201"), "and the published one beside it");
    }

    /// The mirror is the call site, not the fanout. Both verbs sit on one
    /// `UpdateFanout`, whose own test pins its two halves; what this pins
    /// is which half each one calls.
    ///
    /// **The role decides what the two viewer hand-offs can claim.** Every
    /// prompt reaches every subscriber, and a permission, question or tool
    /// ask parks for the person however the subscribers declared
    /// themselves. The browser and terminal hand-offs fail closed without an
    /// answerer, so a view that draws a dock while declaring itself an
    /// observer is handed a hand-off the core has already let go - and
    /// nothing in a build or a test would say so. This is the one place in
    /// the tree that tells the two apart.
    #[tokio::test]
    async fn a_surface_client_subscribes_with_the_role_it_declared() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));

        let _answering = surface.subscribe_client(true);
        let _mirror = surface.subscribe_client(false);
        let _fold = surface.subscribe_mirror();

        assert_eq!(
            workspace.test_answering_count(),
            1,
            "only the client that declared it answers counts as an answerer",
        );
        assert_eq!(workspace.test_subscriber_count(), 3, "each verb registers a stream of its own");
    }

    const SESSION_A: &str = "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45";
    const SESSION_B: &str = "6c2d3e4f-5061-4b72-8839-ad1e2f3a4b56";
    const SESSION_C: &str = "7d3e4f50-6172-4c83-9849-be2f3a4b5c67";
    const SESSION_D: &str = "8e4f5061-7283-4d94-a95a-cf3a4b5c6d78";

    /// Write `turns` user rows as the transcript of `session_id`, under the
    /// project key `cwd` resolves to: where the CLI would have left them.
    fn seed_transcript(projects: &Path, session_id: &str, turns: usize) {
        use std::fmt::Write as _;
        let mut body = String::new();
        for i in 0..turns {
            let _ = writeln!(
                body,
                "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"turn {i}\"}}}}"
            );
        }
        std::fs::write(projects.join(format!("{session_id}.jsonl")), body).expect("write");
    }

    /// A thread's transcript is written under its worktree's project key,
    /// not the project root's, so the verb has to resolve the cwd the way
    /// the session verb beside it does: a caller handing it the project
    /// root still reads the thread's own conversation rather than an
    /// empty one.
    #[test]
    fn conversation_resolves_a_threads_worktree() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _updates) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let project_root = dir.path().join("project");
        std::fs::create_dir_all(&project_root).expect("project dir");
        workspace.seed_test_project("forge", &project_root.to_string_lossy());

        let thread = SessionSlot::thread("TestOrg", "forge", "probe-a");
        let worktree = project_root.join(".claude/worktrees/probe-a");
        std::fs::create_dir_all(&worktree).expect("worktree");
        workspace.seed_test_running_session_id(&thread, SESSION_A);
        let project = ViewSurface::new(Arc::clone(&workspace))
            .roster()
            .project_named("forge")
            .expect("seeded project")
            .key
            .clone();
        workspace.insert_live_thread(
            &project,
            forge_workspace::ThreadEntry {
                label: "probe-a".to_owned(),
                charter: "charter".to_owned(),
                slot: thread.clone(),
                session_id: None,
                status: forge_primitives::ThreadLiveness::Running,
                spawned_at: std::time::SystemTime::UNIX_EPOCH,
                spawned_by: SessionSlot::orchestrator("TestOrg", "forge"),
                needs_tag: false,
                is_git_repo_at_spawn: true,
                cwd: None,
                diagnostic: None,
                kick: None,
            },
        );

        let worktree_str = worktree.to_string_lossy().into_owned();
        let projects = dir.path().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some(
                &worktree_str,
            )),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);

        let read = ViewSurface::new(Arc::clone(&workspace)).conversation(&thread, &project_root);

        assert_eq!(read.messages.len(), 2, "the thread reads its worktree transcript");
    }

    /// An empty `cwd_raw` is a state a project picker produces, and the read
    /// must not carry it on. The slot's own record places the read instead,
    /// so a caller that holds no path still gets the session's conversation.
    /// The fixture writes a real `forge.toml`: the project has to be one the
    /// workspace loaded, not one only the test overlay knows.
    #[test]
    fn conversation_places_an_empty_cwd_from_the_session_record() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);

        // The fixture's one project lives at `/tmp`; the transcript lands
        // under its key inside the fixture's own config dir.
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);

        let read =
            ViewSurface::new(Arc::clone(&workspace)).conversation(&orchestrator, Path::new(""));

        assert_eq!(read.messages.len(), 2, "the record places the read the caller could not");
    }

    /// **A catch-up burst shares one parse.** A return after a hidden spell
    /// has the client's ordering gate asking range after range, and every ask
    /// used to parse the whole transcript and its sub-agent sidecars again:
    /// on 2026-12-04 a 38 MB transcript was read about twelve times a second,
    /// 45,420 DEBUG lines over 2 min 13 s. An unchanged file answers the
    /// second ask from the first read; either file the read opens moving
    /// takes a fresh one, so no repair is ever served rows the file lost.
    #[test]
    fn a_conversation_burst_reads_the_transcript_once_until_a_file_moves() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);

        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);
        let sidecar_dir = projects.join(SESSION_A).join("subagents");
        std::fs::create_dir_all(&sidecar_dir).expect("sidecar dir");
        let sidecar = sidecar_dir.join("agent-one.jsonl");
        std::fs::write(&sidecar, "{\"type\":\"user\"}\n").expect("sidecar");

        let surface = ViewSurface::new(Arc::clone(&workspace));
        // Long enough that the test states the window instead of racing it.
        surface.set_conversation_read_window(std::time::Duration::from_secs(60));
        let reads = || surface.test_conversation_reads();
        let repair = || {
            surface
                .conversation_shared(&orchestrator, Path::new(""))
                .expect("the transcript is there")
        };

        let first = repair();
        let second = repair();
        assert_eq!(first.messages.len(), 2);
        assert_eq!(second.messages.len(), 2, "the answer is the read's own rows");
        assert_eq!(reads(), 1, "a second ask inside the window shares the first parse");

        seed_transcript(&projects, SESSION_A, 3);
        let third = repair();
        assert_eq!(third.messages.len(), 3, "a grown transcript is read fresh");
        assert_eq!(reads(), 2, "the transcript's own stamp moved");

        let mut body = std::fs::read_to_string(&sidecar).expect("the sidecar");
        body.push_str("{\"type\":\"user\"}\n");
        std::fs::write(&sidecar, body).expect("append");
        let fourth = repair();
        assert_eq!(fourth.messages.len(), 3);
        assert_eq!(reads(), 3, "a sidecar that moved takes a fresh read of its own");
    }

    /// **An entry past its window answers nothing.** The window is the only
    /// bound on a held read's validity, and a read that outlived it must be
    /// taken again rather than served because its files happen to be still.
    #[test]
    fn a_backdated_read_past_the_window_is_read_again() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);

        let surface = ViewSurface::new(Arc::clone(&workspace));
        let repair = || {
            surface
                .conversation_shared(&orchestrator, Path::new(""))
                .expect("the transcript is there")
        };

        assert_eq!(repair().messages.len(), 2);
        assert_eq!(surface.test_conversation_reads(), 1);

        {
            let mut reads =
                surface.conversation_reads.lock().expect("the read cache is not poisoned");
            let entry = reads.get_mut(&orchestrator).expect("the read is held");
            entry.at = std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(61))
                .expect("the test clock has 61 s to give");
        }

        assert_eq!(repair().messages.len(), 2);
        assert_eq!(surface.test_conversation_reads(), 2, "an expired entry is read again");
    }

    /// **A prompt delivered between two asks is read back.** The re-key pairs
    /// transcript rows with the delivery log, so a cache keyed only by the
    /// files would serve rows under the CLI's id while the live frames drew
    /// forge's - one prompt drawn twice.
    #[test]
    fn a_delivered_prompt_between_two_asks_takes_a_fresh_read() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);

        let surface = ViewSurface::new(Arc::clone(&workspace));
        surface.set_conversation_read_window(std::time::Duration::from_secs(60));
        let repair = || {
            surface
                .conversation_shared(&orchestrator, Path::new(""))
                .expect("the transcript is there")
        };

        assert_eq!(repair().messages.len(), 2);
        assert_eq!(surface.test_conversation_reads(), 1);

        workspace.seed_test_delivered_prompts(&orchestrator, &[("forge_prompt_1", "steer there")]);
        assert_eq!(repair().messages.len(), 2);
        assert_eq!(
            surface.test_conversation_reads(),
            2,
            "a delivery the re-key has not seen takes a fresh read",
        );
    }

    /// **An empty read is not kept.** A transcript that could not be opened
    /// answers empty, and holding that answer would make the burst retry
    /// nothing while the file is right there.
    #[test]
    fn an_empty_read_is_not_cached() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        std::fs::write(projects.join(format!("{SESSION_A}.jsonl")), "").expect("empty transcript");

        let surface = ViewSurface::new(Arc::clone(&workspace));
        surface.set_conversation_read_window(std::time::Duration::from_secs(60));
        let repair = || {
            surface
                .conversation_shared(&orchestrator, Path::new(""))
                .expect("the transcript is there")
        };

        assert!(repair().messages.is_empty());
        assert!(repair().messages.is_empty());
        assert_eq!(surface.test_conversation_reads(), 2, "an empty answer is taken again");
    }

    /// **A read past the cache's bound is taken every ask**, not held: the
    /// largest seats keep the per-ask read, and the bound is stated rather
    /// than silently skipped.
    #[test]
    fn a_read_past_the_cache_bound_is_not_kept() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);

        let surface = ViewSurface::new(Arc::clone(&workspace));
        surface.set_conversation_read_window(std::time::Duration::from_secs(60));
        surface.set_conversation_read_cache_bytes(1);
        let repair = || {
            surface
                .conversation_shared(&orchestrator, Path::new(""))
                .expect("the transcript is there")
        };

        assert_eq!(repair().messages.len(), 2);
        assert_eq!(repair().messages.len(), 2);
        assert_eq!(
            surface.test_conversation_reads(),
            2,
            "a read past the bound is not held, so the next ask reads again",
        );
    }

    /// **The cache gives way oldest read first, and only when it must.** The
    /// order is pure so the test states it rather than racing timestamps.
    #[test]
    fn the_cache_evicts_the_oldest_reads_only_to_make_room() {
        use std::time::{Duration, Instant};

        let now = Instant::now();
        let held = |name: &str, age: u64, charge: u64| {
            (
                SessionSlot::orchestrator("TestOrg", name),
                now.checked_sub(Duration::from_secs(age)).expect("the test clock has time to give"),
                charge,
            )
        };
        let reads = vec![held("newest", 1, 40), held("oldest", 30, 40), held("middle", 10, 40)];

        let fits = evictions_for(&reads, 20, 140);
        assert!(fits.is_empty(), "a read that fits evicts nothing: {fits:?}");

        let evicted = evictions_for(&reads, 60, 120);
        let names: Vec<&str> = evicted.iter().map(SessionSlot::project).collect();
        assert_eq!(
            names,
            vec!["oldest", "middle"],
            "the bound sheds the oldest held read first, and only as many as it must",
        );

        let everything = evictions_for(&reads, 200, 120);
        assert_eq!(everything.len(), 3, "a read too large for any room sheds the whole cache");
    }

    /// **The shipped window is one second, and never zero.** Every other
    /// test drives its own window, so a shipped constant of zero would let
    /// the per-ask hot loop back in with this whole suite green.
    #[test]
    fn the_shipped_read_window_holds_a_burst() {
        use std::sync::atomic::Ordering;

        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let shipped =
            u64::try_from(super::CONVERSATION_READ_WINDOW.as_millis()).unwrap_or(u64::MAX);

        assert!(shipped > 0, "a zero window serves the per-ask read the cache exists to stop");
        assert_eq!(shipped, 1000, "the shipped window is one second");
        assert_eq!(
            surface.conversation_read_window_ms.load(Ordering::Relaxed),
            shipped,
            "the surface's field starts at the shipped window",
        );
    }

    /// **Two asks that miss together share one flight's parse.** Both park on
    /// a gate between their miss and the flight, so neither can win by being
    /// first: the leader parses and the follower finds the leader's read.
    /// **A flight-less loser parses**, so removing the per-seat lock makes
    /// this test read twice.
    #[test]
    fn two_asks_that_miss_together_parse_once() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);

        let surface = ViewSurface::new(Arc::clone(&workspace));
        surface.set_conversation_read_window(std::time::Duration::from_secs(60));
        // One generation wide enough for both asks and the test.
        let parked = Arc::new(std::sync::Barrier::new(3));
        let resume = Arc::new(std::sync::Barrier::new(3));
        surface.seed_test_conversation_read_gate(ConversationReadGate {
            passes: 2,
            parked: Arc::clone(&parked),
            resume: Arc::clone(&resume),
        });

        std::thread::scope(|scope| {
            let asks: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        surface
                            .conversation_shared(&orchestrator, Path::new(""))
                            .map(|read| read.messages.len())
                    })
                })
                .collect();
            parked.wait();
            resume.wait();
            for ask in asks {
                assert_eq!(ask.join().expect("the ask thread finishes"), Some(2));
            }
        });

        assert_eq!(
            surface.test_conversation_reads(),
            1,
            "two asks that both missed the cache must share the one flight's parse",
        );
        assert!(
            surface
                .conversation_read_flights
                .lock()
                .expect("the flight map is not poisoned")
                .is_empty(),
            "the burst left no flight behind",
        );
    }

    /// **An ask takes its key again after waiting, not the one it held
    /// before.** The transcript changes between the ask's pre-flight key and
    /// its post-wait key; the kept read must be keyed by the file as it is
    /// now, or the next ask re-parses a file it already read.
    #[test]
    fn a_read_re_resolves_its_key_after_waiting() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);

        let surface = ViewSurface::new(Arc::clone(&workspace));
        surface.set_conversation_read_window(std::time::Duration::from_secs(60));
        let parked = Arc::new(std::sync::Barrier::new(2));
        let resume = Arc::new(std::sync::Barrier::new(2));
        surface.seed_test_conversation_read_gate(ConversationReadGate {
            passes: 1,
            parked: Arc::clone(&parked),
            resume: Arc::clone(&resume),
        });

        std::thread::scope(|scope| {
            let ask = scope.spawn(|| {
                surface
                    .conversation_shared(&orchestrator, Path::new(""))
                    .map(|read| read.messages.len())
            });
            // The ask has its pre-flight key now; move the file under it.
            parked.wait();
            seed_transcript(&projects, SESSION_A, 3);
            resume.wait();
            assert_eq!(
                ask.join().expect("the ask thread finishes"),
                Some(3),
                "the read serves the file as it is after the wait",
            );
        });

        let now = forge_workspace::userdata::catalog::scan::transcript_revision(
            workspace.config_dir(),
            SESSION_A,
            Some("/tmp"),
        )
        .expect("the transcript is there");
        {
            let reads = surface.conversation_reads.lock().expect("the read cache is not poisoned");
            assert_eq!(
                reads.get(&orchestrator).expect("the read is held").revision,
                now,
                "the kept read is keyed by the post-wait file, not the pre-flight one",
            );
        }
        assert_eq!(
            surface
                .conversation_shared(&orchestrator, Path::new(""))
                .map(|read| read.messages.len()),
            Some(3),
        );
        assert_eq!(
            surface.test_conversation_reads(),
            1,
            "the next ask hits the read the first one kept under the post-wait key",
        );
        assert!(
            surface
                .conversation_read_flights
                .lock()
                .expect("the flight map is not poisoned")
                .is_empty(),
            "no flight is left behind",
        );
    }

    /// **A revision is a fingerprint, so the cwd is part of the key.** Two
    /// projects can hold same-length transcripts with the same mtime; a seat
    /// whose cwd moves to the second must read it, not be served the first
    /// file's rows for the window.
    #[test]
    fn a_read_from_another_directory_is_not_served_the_first_ones_rows() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        let write = |cwd: &str, text: &str| -> std::path::PathBuf {
            let key =
                forge_workspace::userdata::catalog::scan::project_key_for_directory(Some(cwd));
            let dir = workspace.config_dir().join("projects").join(key);
            std::fs::create_dir_all(&dir).expect("projects dir");
            let path = dir.join(format!("{SESSION_A}.jsonl"));
            std::fs::write(
                &path,
                format!(
                    "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"{text}\"}}}}"
                ),
            )
            .expect("write transcript");
            path
        };
        let alpha = write("/tmp/alpha", "row A");
        let beta = write("/tmp/beta", "row B");
        // **One mtime for both**, so the fingerprint alone cannot tell them
        // apart and only the directory can.
        let when = std::time::SystemTime::now()
            .checked_sub(std::time::Duration::from_secs(60))
            .expect("the test clock has a minute to give");
        for path in [&alpha, &beta] {
            std::fs::File::options()
                .write(true)
                .open(path)
                .expect("open for its mtime")
                .set_modified(when)
                .expect("set its mtime");
        }

        let surface = ViewSurface::new(Arc::clone(&workspace));
        surface.set_conversation_read_window(std::time::Duration::from_secs(60));
        let speaks = |read: &ConversationHistory, text: &str| {
            read.messages.iter().any(|message| format!("{message:?}").contains(text))
        };

        let first =
            surface.conversation_shared(&orchestrator, Path::new("/tmp/alpha")).expect("alpha");
        assert!(speaks(&first, "row A"));
        let second =
            surface.conversation_shared(&orchestrator, Path::new("/tmp/beta")).expect("beta");
        assert!(
            speaks(&second, "row B") && !speaks(&second, "row A"),
            "a same-fingerprint transcript in another directory is read, not shared",
        );
        assert_eq!(surface.test_conversation_reads(), 2, "the moved cwd took its own read");
    }

    /// **A replaced read reports the miss that replaced it.** The pre-flight
    /// lookup drops a stale entry, so the post-wait lookup finds nothing;
    /// the record must still say the files moved and how old the read was,
    /// not "no held read".
    #[test]
    fn a_replaced_read_is_logged_with_its_miss() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);

        let surface = ViewSurface::new(Arc::clone(&workspace));
        surface.set_conversation_read_window(std::time::Duration::from_secs(60));
        let _ = surface.conversation_shared(&orchestrator, Path::new(""));
        assert_eq!(surface.test_conversation_reads(), 1);

        // Age the held read past the resolution of the log's age, then move
        // the transcript so the next ask's pre-flight lookup sees a mismatch.
        {
            let mut reads =
                surface.conversation_reads.lock().expect("the read cache is not poisoned");
            reads.get_mut(&orchestrator).expect("the read is held").at = std::time::Instant::now()
                .checked_sub(std::time::Duration::from_millis(50))
                .expect("the test clock has time to give");
        }
        seed_transcript(&projects, SESSION_A, 3);

        let events = logged(|| {
            let _ = surface.conversation_shared(&orchestrator, Path::new(""));
        });
        let held = events
            .iter()
            .find(|(level, fields)| {
                *level == tracing::Level::DEBUG && fields.contains("conversation_read_cached")
            })
            .unwrap_or_else(|| panic!("no held-read record was written: {events:?}"));
        assert!(
            held.1.contains(r#"miss="the held read's key moved""#),
            "the record names the pre-flight miss, not a first read: {:?}",
            held.1,
        );
        let age = held
            .1
            .split("prior_age_ms=")
            .nth(1)
            .and_then(|rest| rest.split(|ch: char| !ch.is_ascii_digit()).next())
            .and_then(|digits| digits.parse::<u64>().ok())
            .unwrap_or_else(|| panic!("the record carries a numeric prior age: {:?}", held.1));
        assert!(age >= 50, "the prior age is the replaced read's: {age}ms in {:?}", held.1);
    }

    /// **A seat the bound sheds is removed, not just unlinked from the
    /// total.** Three equal reads under a two-read bound: the third takes the
    /// oldest seat's place and the map holds exactly the two youngest.
    #[test]
    fn the_cache_drops_the_seat_it_evicts() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        let one = SessionSlot::thread("TestOrg", "forge", "one");
        let two = SessionSlot::thread("TestOrg", "forge", "two");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        workspace.seed_test_running_session_id(&one, SESSION_B);
        workspace.seed_test_running_session_id(&two, SESSION_C);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);
        seed_transcript(&projects, SESSION_B, 2);
        seed_transcript(&projects, SESSION_C, 2);

        let surface = ViewSurface::new(Arc::clone(&workspace));
        surface.set_conversation_read_window(std::time::Duration::from_secs(60));
        let cwd = Path::new("/tmp");
        assert_eq!(
            surface
                .conversation_shared(&orchestrator, cwd)
                .expect("the orchestrator reads")
                .messages
                .len(),
            2
        );
        assert_eq!(surface.conversation_shared(&one, cwd).expect("one reads").messages.len(), 2);
        let charge = {
            let reads = surface.conversation_reads.lock().expect("the read cache is not poisoned");
            let charge = reads.get(&orchestrator).expect("the orchestrator's read is held").charge;
            assert_eq!(
                reads.get(&one).expect("one's read is held").charge,
                charge,
                "the three transcripts are the same size, so their charges match",
            );
            charge
        };

        // Exactly two reads fit; the third must shed the oldest held read.
        surface.set_conversation_read_cache_bytes(charge.saturating_mul(2));
        let events = logged(|| {
            assert_eq!(
                surface.conversation_shared(&two, cwd).expect("two reads").messages.len(),
                2
            );
        });
        let cached = events
            .iter()
            .find(|(level, fields)| {
                *level == tracing::Level::DEBUG && fields.contains("conversation_read_cached")
            })
            .unwrap_or_else(|| panic!("no held-read record was written: {events:?}"));
        assert!(
            cached.1.contains(&format!("slot={} ", two.display())),
            "the record names the seat it was taken for: {:?}",
            cached.1,
        );
        assert!(
            cached.1.contains(&format!("total={} ", charge.saturating_mul(2))),
            "the total is the map after the eviction, not before it: {:?}",
            cached.1,
        );
        assert!(
            cached.1.contains(&format!("evicted={} ", orchestrator.display())),
            "the record names the seat it shed: {:?}",
            cached.1,
        );
        let held: Vec<SessionSlot> = surface
            .conversation_reads
            .lock()
            .expect("the read cache is not poisoned")
            .keys()
            .cloned()
            .collect();

        assert!(!held.contains(&orchestrator), "the read evicted for room is gone: {held:?}");
        assert!(held.contains(&one) && held.contains(&two), "the two newest are kept: {held:?}");
    }

    /// **Every seat the bound sheds is named, in eviction order.** One
    /// insert that must shed three joins their names, so a seat dropped from
    /// the record ships red.
    #[test]
    fn the_cache_record_lists_every_seat_it_sheds() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        let one = SessionSlot::thread("TestOrg", "forge", "one");
        let two = SessionSlot::thread("TestOrg", "forge", "two");
        let four = SessionSlot::thread("TestOrg", "forge", "four");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        workspace.seed_test_running_session_id(&one, SESSION_B);
        workspace.seed_test_running_session_id(&two, SESSION_C);
        workspace.seed_test_running_session_id(&four, SESSION_D);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        for session in [SESSION_A, SESSION_B, SESSION_C, SESSION_D] {
            seed_transcript(&projects, session, 2);
        }

        let surface = ViewSurface::new(Arc::clone(&workspace));
        surface.set_conversation_read_window(std::time::Duration::from_secs(60));
        let cwd = Path::new("/tmp");
        let _ = surface.conversation_shared(&orchestrator, cwd).expect("the orchestrator reads");
        let _ = surface.conversation_shared(&one, cwd).expect("one reads");
        let _ = surface.conversation_shared(&two, cwd).expect("two reads");
        let charge = surface
            .conversation_reads
            .lock()
            .expect("the read cache is not poisoned")
            .get(&orchestrator)
            .expect("the orchestrator's read is held")
            .charge;

        // Exactly one read fits: the fourth must shed all three, oldest first.
        surface.set_conversation_read_cache_bytes(charge);
        let events = logged(|| {
            let _ = surface.conversation_shared(&four, cwd).expect("four reads");
        });
        let cached = events
            .iter()
            .find(|(level, fields)| {
                *level == tracing::Level::DEBUG && fields.contains("conversation_read_cached")
            })
            .unwrap_or_else(|| panic!("no held-read record was written: {events:?}"));

        assert!(
            cached.1.contains(&format!("slot={} ", four.display())),
            "the record names the seat it was taken for: {:?}",
            cached.1,
        );
        assert!(
            cached.1.contains(&format!("total={charge} ")),
            "the total is the surviving read alone: {:?}",
            cached.1,
        );
        assert!(
            cached.1.contains(&format!(
                "evicted={},{},{} ",
                orchestrator.display(),
                one.display(),
                two.display(),
            )),
            "every shed seat is named, oldest first: {:?}",
            cached.1,
        );
    }

    /// **The charge is wire plus per-message overhead, not wire alone.** A
    /// bound between the two takes no read; a bound at their sum holds one.
    #[test]
    fn the_cache_charge_includes_the_message_overhead() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);
        let parsed = forge_workspace::userdata::catalog::scan::transcript_revision(
            workspace.config_dir(),
            SESSION_A,
            Some("/tmp"),
        )
        .expect("the transcript is there")
        .parsed_bytes();
        let overhead = u64::try_from(forge_workspace::conversation_window::MESSAGE_OVERHEAD_BYTES)
            .unwrap_or(u64::MAX)
            .saturating_mul(2);

        let surface = ViewSurface::new(Arc::clone(&workspace));
        surface.set_conversation_read_window(std::time::Duration::from_secs(60));

        surface.set_conversation_read_cache_bytes(parsed.saturating_add(overhead / 2));
        assert_eq!(
            surface
                .conversation_shared(&orchestrator, Path::new(""))
                .expect("reads")
                .messages
                .len(),
            2,
        );
        assert!(
            surface.conversation_reads.lock().expect("the read cache is not poisoned").is_empty(),
            "a read over wire-plus-overhead is not kept",
        );

        surface.set_conversation_read_cache_bytes(parsed.saturating_add(overhead));
        assert_eq!(
            surface
                .conversation_shared(&orchestrator, Path::new(""))
                .expect("reads")
                .messages
                .len(),
            2,
        );
        assert_eq!(surface.test_conversation_reads(), 2);
        assert_eq!(
            surface
                .conversation_shared(&orchestrator, Path::new(""))
                .expect("reads")
                .messages
                .len(),
            2,
        );
        assert_eq!(
            surface.test_conversation_reads(),
            2,
            "at wire plus overhead the read fits and the next ask shares it",
        );
    }

    /// **The charge counts the sidecar body bytes the read could parse,
    /// capped at its budget.** The expected values are built from the
    /// fixture files and the constants, not from `parsed_bytes`, so a
    /// mutation inside the revision shows here.
    #[test]
    fn the_cache_charge_counts_the_sidecar_body_bytes() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);
        let transcript = projects.join(format!("{SESSION_A}.jsonl"));
        let transcript_len = std::fs::metadata(&transcript).expect("the transcript").len();
        let sidecars = projects.join(SESSION_A).join("subagents");
        std::fs::create_dir_all(&sidecars).expect("sidecars dir");
        let body = sidecars.join("agent-one.jsonl");
        std::fs::write(&body, vec![b'x'; 500]).expect("a known-size body");
        let overhead = u64::try_from(forge_workspace::conversation_window::MESSAGE_OVERHEAD_BYTES)
            .unwrap_or(u64::MAX)
            .saturating_mul(2);

        let surface = ViewSurface::new(Arc::clone(&workspace));
        surface.set_conversation_read_window(std::time::Duration::from_secs(60));
        let charge_of = |events: &[(tracing::Level, String)]| -> String {
            let cached = events
                .iter()
                .find(|(level, fields)| {
                    *level == tracing::Level::DEBUG && fields.contains("conversation_read_cached")
                })
                .unwrap_or_else(|| panic!("no held-read record was written: {events:?}"));
            cached.1.clone()
        };

        let events = logged(|| {
            let _ = surface.conversation_shared(&orchestrator, Path::new(""));
        });
        let expected = transcript_len.saturating_add(500).saturating_add(overhead);
        assert!(
            charge_of(&events).contains(&format!("charge={expected} ")),
            "a 500-byte body is charged its bytes: {:?}",
            charge_of(&events),
        );

        // **A body past the read's budget is charged the budget**, not its
        // own length: the read can parse no more than that.
        let too_big =
            usize::try_from(forge_workspace::userdata::catalog::scan::SIDECAR_BUDGET_BYTES)
                .unwrap_or(usize::MAX)
                .saturating_add(100);
        std::fs::write(sidecars.join("agent-two.jsonl"), vec![b'x'; too_big])
            .expect("an over-budget body");
        let events = logged(|| {
            let _ = surface.conversation_shared(&orchestrator, Path::new(""));
        });
        let capped = transcript_len
            .saturating_add(forge_workspace::userdata::catalog::scan::SIDECAR_BUDGET_BYTES)
            .saturating_add(overhead);
        assert!(
            charge_of(&events).contains(&format!("charge={capped} ")),
            "the over-budget body is charged the budget: {:?}",
            charge_of(&events),
        );
    }

    /// **Both cache events are DEBUG and name what a reader acts on, with
    /// values.** The refusal names its reason, its charge and its bound; the
    /// held read names the slot, its charge, the bound it fits, the map
    /// total, what it evicted and why the previous lookup missed. The empty
    /// and no-file refusals are reached too.
    #[test]
    fn the_cache_records_what_it_held_and_what_it_refused() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);
        let parsed = forge_workspace::userdata::catalog::scan::transcript_revision(
            workspace.config_dir(),
            SESSION_A,
            Some("/tmp"),
        )
        .expect("the transcript is there")
        .parsed_bytes();
        let overhead = u64::try_from(forge_workspace::conversation_window::MESSAGE_OVERHEAD_BYTES)
            .unwrap_or(u64::MAX)
            .saturating_mul(2);
        let charge = parsed.saturating_add(overhead);

        let surface = ViewSurface::new(Arc::clone(&workspace));
        surface.set_conversation_read_window(std::time::Duration::from_secs(60));
        let bound = 64 * 1024 * 1024;
        let events = logged(|| {
            // Over the bound first: the read is refused and says why.
            surface.set_conversation_read_cache_bytes(1);
            let _ = surface.conversation_shared(&orchestrator, Path::new(""));
            // Then under it: the next read is held and says what it knew.
            surface.set_conversation_read_cache_bytes(bound);
            let _ = surface.conversation_shared(&orchestrator, Path::new(""));
        });

        let named = |event_name: &str| {
            events
                .iter()
                .find(|(level, fields)| {
                    *level == tracing::Level::DEBUG && fields.contains(event_name)
                })
                .unwrap_or_else(|| panic!("no DEBUG `{event_name}` record was written: {events:?}"))
        };
        let refused = named("conversation_read_uncached");
        assert!(
            refused.1.contains(r#"reason="the read is past the cache's bound""#),
            "the refusal names why: {:?}",
            refused.1,
        );
        assert!(refused.1.contains(&format!("charge={charge} ")), "its charge: {:?}", refused.1);
        // The trailing separator is what tells the configured bound from the
        // shipped one: `bound=1 ` cannot match `bound=134217728 `.
        assert!(refused.1.contains("bound=1 "), "and the bound it failed: {:?}", refused.1);

        let held = named("conversation_read_cached");
        for field in ["slot=", "charge=", "bound=", "total=", "evicted=", "miss=", "prior_age_ms="]
        {
            assert!(held.1.contains(field), "the held read's record names `{field}`: {:?}", held.1);
        }
        assert!(
            held.1.contains(&format!("slot={} ", orchestrator.display())),
            "the seat it belongs to: {:?}",
            held.1,
        );
        assert!(held.1.contains(&format!("charge={charge} ")), "its charge: {:?}", held.1);
        assert!(held.1.contains(&format!("bound={bound} ")), "the bound it fits: {:?}", held.1);
        // The map is empty before this read, so the total is its own charge.
        assert!(held.1.contains(&format!("total={charge} ")), "the map total: {:?}", held.1);
        assert!(held.1.contains(r#"miss="no held read""#), "its miss: {:?}", held.1);

        // **An empty read** is refused for its own reason.
        std::fs::write(projects.join(format!("{SESSION_A}.jsonl")), "").expect("empty transcript");
        let empty = logged(|| {
            let _ = surface.conversation_shared(&orchestrator, Path::new(""));
        });
        let empty_refused = empty
            .iter()
            .find(|(level, fields)| {
                *level == tracing::Level::DEBUG
                    && fields.contains("conversation_read_uncached")
                    && fields.contains(r#"reason="the read answered empty""#)
            })
            .unwrap_or_else(|| panic!("no empty-read refusal was written: {empty:?}"));
        assert!(
            empty_refused.1.contains(r#"reason="the read answered empty""#),
            "the empty refusal names why: {:?}",
            empty_refused.1,
        );

        // **A vanished transcript** is refused through the no-file reason.
        std::fs::remove_file(projects.join(format!("{SESSION_A}.jsonl")))
            .expect("the transcript is removed");
        let gone = logged(|| {
            let _ = surface.conversation_shared(&orchestrator, Path::new(""));
        });
        assert!(
            gone.iter().any(|(level, fields)| {
                *level == tracing::Level::DEBUG
                    && fields.contains("conversation_read_uncached")
                    && fields.contains(r#"reason="no transcript file""#)
            }),
            "the vanished-transcript refusal names why: {gone:?}",
        );
    }

    /// **A vanished transcript drops its held read on the next ask.** The
    /// no-file path returns before the insert sweep, so without its own
    /// removal the entry would stand until some other seat's insert swept it.
    #[test]
    fn a_vanished_transcript_drops_its_held_read() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);

        let surface = ViewSurface::new(Arc::clone(&workspace));
        surface.set_conversation_read_window(std::time::Duration::from_secs(60));
        assert_eq!(
            surface
                .conversation_shared(&orchestrator, Path::new(""))
                .expect("the transcript")
                .messages
                .len(),
            2,
        );
        assert!(
            surface
                .conversation_reads
                .lock()
                .expect("the read cache is not poisoned")
                .contains_key(&orchestrator),
            "the read is held",
        );

        std::fs::remove_file(projects.join(format!("{SESSION_A}.jsonl")))
            .expect("the transcript is removed");
        let read =
            surface.conversation_shared(&orchestrator, Path::new("")).expect("an empty read");
        assert!(read.messages.is_empty(), "a vanished transcript reads empty");
        assert!(
            !surface
                .conversation_reads
                .lock()
                .expect("the read cache is not poisoned")
                .contains_key(&orchestrator),
            "the no-file ask dropped the held read rather than leaving it for the next sweep",
        );
    }

    /// **The shipped cache bound is 128 MiB.** Every other test drives its
    /// own bound, so a revert to 64 MiB would leave the suite green while
    /// the second measured seat no longer fits.
    #[test]
    fn the_shipped_cache_bound_holds_two_measured_seats() {
        use std::sync::atomic::Ordering;

        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(Arc::clone(&workspace));

        assert_eq!(
            super::CONVERSATION_READ_CACHE_BYTES,
            128 * 1024 * 1024,
            "two 54.1 MB seats fit under 128 MiB and not under 64",
        );
        assert_eq!(
            surface.conversation_read_cache_bytes.load(Ordering::Relaxed),
            super::CONVERSATION_READ_CACHE_BYTES,
            "the surface's field starts at the shipped bound",
        );
    }

    /// **The page carries the delivery id, not the CLI's** (#3073): a prompt
    /// pressed into a running turn comes back from the transcript under an id
    /// the CLI minted, and the read puts forge's id back so the client holds
    /// one id for one prompt across the live row and the page row.
    #[test]
    fn conversation_puts_the_delivery_id_back_on_a_delivered_row() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        workspace.seed_test_delivered_prompts(&orchestrator, &[("forge_prompt_9", "steer there")]);

        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        std::fs::write(
            projects.join(format!("{SESSION_A}.jsonl")),
            "{\"type\":\"user\",\"uuid\":\"cli-minted\",\"message\":{\"role\":\"user\",\"content\":\"steer there\"}}\n",
        )
        .expect("write transcript");

        let read =
            ViewSurface::new(Arc::clone(&workspace)).conversation(&orchestrator, Path::new(""));

        assert_eq!(read.messages.len(), 1);
        let Message::User { uuid, .. } = &read.messages[0] else {
            panic!("expected the user row, got {:?}", read.messages[0]);
        };
        assert_eq!(
            uuid.as_deref(),
            Some("forge_prompt_9"),
            "the row is served under the id the live display row carries",
        );
    }

    /// **A dispatch row's expansion is drawn from these frames.** The read
    /// folds a sidecar in under its dispatch, and the page must carry the
    /// sub-agent's own rows so the chat can render the call's timeline; the
    /// client's row list is what skips them, not this read (#1763).
    #[test]
    fn conversation_carries_subagent_frames() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        std::fs::write(
            projects.join(format!("{SESSION_A}.jsonl")),
            "{\"type\":\"assistant\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_a\",\"name\":\"Agent\",\"input\":{\"prompt\":\"x\"}}]},\"uuid\":\"a1\"}\n\
             {\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_a\",\"content\":\"done\"}]},\"uuid\":\"u1\"}\n",
        )
        .expect("write");
        let sidecars = projects.join(SESSION_A).join("subagents");
        std::fs::create_dir_all(&sidecars).expect("subagents dir");
        std::fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"Explore\",\"toolUseId\":\"toolu_a\"}",
        )
        .expect("meta");
        std::fs::write(
            sidecars.join("agent-abc.jsonl"),
            "{\"type\":\"assistant\",\"message\":{\"id\":\"msg_2\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"text\",\"text\":\"child\"}]},\"uuid\":\"c1\"}\n",
        )
        .expect("sidecar");

        let read =
            ViewSurface::new(Arc::clone(&workspace)).conversation(&orchestrator, Path::new(""));

        assert_eq!(
            read.messages.len(),
            3,
            "the transcript's two rows plus the sidecar frame the row expansion draws",
        );
        assert!(
            read.messages.iter().any(|message| matches!(
                message,
                forge_primitives::Message::Assistant {
                    parent_tool_use_id: Some(parent),
                    ..
                } if parent == "toolu_a"
            )),
            "the sub-agent frame is carried and names the dispatch it ran under",
        );
    }

    /// **A sub-agent's refused result survives the read with its error mark.**
    /// The sidecar fold itself is #1763's; this pins the half a resumed page
    /// needs: the denial comes through as an errored `tool_result` whose
    /// content still carries the refusal's words, under the expansion that
    /// owns it. No measured capture keeps a `permission_denied` row for a
    /// sub-agent's call, so the sidecar row is the only thing a reload can
    /// draw it from.
    #[test]
    fn conversation_carries_a_subagents_denied_result() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        std::fs::write(
            projects.join(format!("{SESSION_A}.jsonl")),
            "{\"type\":\"assistant\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_a\",\"name\":\"Agent\",\"input\":{\"prompt\":\"x\"}}]},\"uuid\":\"a1\"}\n\
             {\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_a\",\"content\":\"done\"}]},\"uuid\":\"u1\"}\n",
        )
        .expect("write");
        let sidecars = projects.join(SESSION_A).join("subagents");
        std::fs::create_dir_all(&sidecars).expect("subagents dir");
        std::fs::write(
            sidecars.join("agent-abc.meta.json"),
            "{\"agentType\":\"general-purpose\",\"toolUseId\":\"toolu_a\"}",
        )
        .expect("meta");
        std::fs::write(
            sidecars.join("agent-abc.jsonl"),
            "{\"type\":\"assistant\",\"agentId\":\"agent-abc\",\"message\":{\"id\":\"msg_2\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5\",\"content\":[{\"type\":\"tool_use\",\"id\":\"call_refused\",\"name\":\"Bash\",\"input\":{\"command\":\"rm -rf /tmp/x\"}}]},\"uuid\":\"c1\"}\n\
             {\"type\":\"user\",\"agentId\":\"agent-abc\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"content\":\"Permission to use Bash with command rm -rf /tmp/x has been denied.\",\"is_error\":true,\"tool_use_id\":\"call_refused\"}]},\"uuid\":\"c2\"}\n",
        )
        .expect("sidecar");

        let read =
            ViewSurface::new(Arc::clone(&workspace)).conversation(&orchestrator, Path::new(""));

        let denied = read
            .messages
            .iter()
            .find_map(|message| match message {
                forge_primitives::Message::User { parent_tool_use_id, message, .. }
                    if parent_tool_use_id.as_deref() == Some("toolu_a") =>
                {
                    message.content.iter().find_map(|block| match block {
                        forge_primitives::ContentBlock::ToolResult {
                            tool_use_id,
                            is_error,
                            content,
                            ..
                        } if tool_use_id == "call_refused" && *is_error => Some(content.clone()),
                        _ => None,
                    })
                }
                _ => None,
            })
            .expect("the sidecar's refused result, under the dispatch it ran under");
        assert!(
            format!("{denied:?}").contains("has been denied"),
            "and it carries the refusal's own words: {denied:?}",
        );
    }

    /// A slot whose cwd no record places reads as empty, and not as whatever
    /// a walk of every project happened to find: given no directory, the scan
    /// answers with the first `<session_id>.jsonl` on disk, which here is
    /// another project directory's copy of the same session.
    #[test]
    fn conversation_does_not_scan_every_project_for_an_empty_cwd() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _updates) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let stranger = dir.path().join("projects").join("some-other-project");
        std::fs::create_dir_all(&stranger).expect("projects dir");
        seed_transcript(&stranger, SESSION_A, 2);

        let unplaced = SessionSlot::orchestrator("TestOrg", "not-a-project");
        workspace.seed_test_running_session_id(&unplaced, SESSION_A);

        let read = ViewSurface::new(Arc::clone(&workspace)).conversation(&unplaced, Path::new(""));

        assert!(read.messages.is_empty(), "no recorded cwd reads as empty, not as a stranger's");
    }

    /// The verb reads the slot's own transcript, and a slot with no session
    /// reads as empty: a view arriving before a session exists must render an
    /// empty conversation, not another session's.
    #[test]
    fn conversation_reads_the_slot_and_not_a_neighbour() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _updates) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(&cwd).expect("project dir");
        let cwd_str = cwd.to_string_lossy().into_owned();
        let projects = dir.path().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some(&cwd_str)),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);
        seed_transcript(&projects, SESSION_B, 3);

        // One project, three seats: the neighbours differ by label rather
        // than by project, so a read that resolves the wrong seat is the
        // one this catches.
        let a = SessionSlot::orchestrator("TestOrg", "forge");
        let b = SessionSlot::thread("TestOrg", "forge", "probe-a");
        let idle = SessionSlot::thread("TestOrg", "forge", "asleep");
        workspace.seed_test_running_session_id(&a, SESSION_A);
        workspace.seed_test_running_session_id(&b, SESSION_B);

        let surface = ViewSurface::new(Arc::clone(&workspace));
        let read_a = surface.conversation(&a, &cwd);
        let read_b = surface.conversation(&b, &cwd);

        assert_eq!(read_a.messages.len(), 2, "each slot reads its own transcript");
        assert_eq!(read_b.messages.len(), 3, "and the neighbour reads its own, not this one");
        let none = surface.conversation(&idle, &cwd);
        assert!(none.messages.is_empty(), "a slot with no session reads as empty");
    }

    /// A view drawing an empty conversation with nothing recorded gives a
    /// reader no way to tell a session with no transcript from a read that
    /// never happened, so each of the two silent paths says which it was,
    /// and names the slot it was silent for.
    #[test]
    fn an_empty_conversation_records_which_kind_of_empty_it_was() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, _updates) = Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let surface = ViewSurface::new(Arc::clone(&workspace));

        // Whether one record carries `event_name`, at debug, naming all three
        // parts of `slot`: the org, project and label a reader acts on.
        let names = |events: &[(tracing::Level, String)], event_name: &str, slot: &SessionSlot| {
            events.iter().any(|(level, fields)| {
                *level == tracing::Level::DEBUG
                    && fields.contains(event_name)
                    && fields.contains(&format!(r#"org="{}""#, slot.org()))
                    && fields.contains(&format!(r#"project="{}""#, slot.project()))
                    && fields.contains(&format!(r#"label="{}""#, slot.label()))
            })
        };

        let idle = SessionSlot::orchestrator("TestOrg", "forge");
        let no_session = logged(|| {
            let read = surface.conversation(&idle, Path::new("/tmp"));
            assert!(read.messages.is_empty(), "a slot with no session still reads as empty");
        });
        assert!(
            names(&no_session, "conversation_no_session", &idle),
            "the slot with no session at all is named, and so is what was missing: \
             {no_session:?}",
        );

        let unplaced = SessionSlot::orchestrator("TestOrg", "not-a-project");
        workspace.seed_test_running_session_id(&unplaced, SESSION_A);
        let no_cwd = logged(|| {
            let read = surface.conversation(&unplaced, Path::new(""));
            assert!(read.messages.is_empty(), "an unplaced cwd still reads as empty");
        });
        let read_as_the_other =
            no_cwd.iter().any(|(_, fields)| fields.contains("conversation_no_session"));
        assert!(
            names(&no_cwd, "conversation_cwd_unplaced", &unplaced)
                && no_cwd.iter().any(|(_, fields)| fields.contains(SESSION_A))
                && !read_as_the_other,
            "a cwd no record places is named as its own reason and not as the other one, \
             for the session it could not place: {no_cwd:?}",
        );
    }

    /// The viewer's route hands the seat's project's document roots to the
    /// read, so a document the hand-off accepted opens here too - and a
    /// path outside the tree and every root keeps the refusal. Dropping
    /// the roots from the read call fails this on the first read.
    #[test]
    fn the_viewer_route_reads_a_document_under_the_seats_document_roots() {
        let tree = tempfile::tempdir().expect("tempdir");
        let documents = tempfile::tempdir().expect("tempdir");
        std::fs::write(documents.path().join("plan.md"), b"# plan\n").expect("the document");
        let elsewhere = tempfile::tempdir().expect("tempdir");
        std::fs::write(elsewhere.path().join("x.md"), b"x").expect("the outside document");
        let (workspace, _dir) =
            crate::surface::testing::workspace_with_document_roots(tree.path(), documents.path());
        let surface = ViewSurface::new(Arc::clone(&workspace));
        let seat = SessionSlot::orchestrator("TestOrg", "forge");

        let plan = documents.path().join("plan.md");
        let document = surface
            .read_document(&seat, &plan.to_string_lossy(), false)
            .expect("the document opens");
        assert_eq!(document.bytes, b"# plan\n");
        assert_eq!(document.path, plan.canonicalize().expect("canonical"), "resolved");

        let outside = elsewhere.path().join("x.md");
        let refusal = surface
            .read_document(&seat, &outside.to_string_lossy(), false)
            .expect_err("outside the tree and every root");
        assert!(
            refusal.contains("resolves outside the session's tree"),
            "the refusal sentence, unchanged: {refusal}"
        );
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::sync::Arc;

    use forge_workspace::Workspace;

    const CONFIG: &str = "\
[[orgs]]
name = \"TestOrg\"
accounts = [\"Granite\", \"OpenRouter-TM\"]

[[orgs.projects]]
name = \"forge\"
path = \"/tmp\"

[[accounts]]
display_name = \"Granite\"
token = \"t\"
models = [\"claude-sonnet-5\"]
provider = \"anthropic\"

[[accounts]]
display_name = \"OpenRouter-TM\"
token = \"t\"
models = [\"deepseek-v4.1-flash\"]
provider = \"openrouter\"
base_url = \"https://openrouter.ai/api\"

[dictate]
enabled = true
models_dir = \"/tmp/forge-dictate-models\"
";

    /// A workspace over a tempdir config with two accounts and one
    /// project, with its store open, plus the tempdir that must outlive
    /// it.
    pub(crate) fn workspace() -> (Arc<Workspace>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let forge = dir.path().join("forge");
        std::fs::create_dir_all(&forge).expect("forge/");
        std::fs::write(forge.join("forge.toml"), CONFIG).expect("write forge.toml");
        let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("workspace");
        workspace.install_db_for_test(
            forge_workspace::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        (Arc::new(workspace), dir)
    }

    /// A workspace whose one project is rooted at `root` and declares
    /// `document_roots`, its store open. Both come from `forge.toml`, so
    /// the seat's cwd and its document roots resolve the way production's
    /// do.
    pub(crate) fn workspace_with_document_roots(
        root: &std::path::Path,
        documents: &std::path::Path,
    ) -> (Arc<Workspace>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let forge = dir.path().join("forge");
        std::fs::create_dir_all(&forge).expect("forge/");
        let config = format!(
            "\
[[orgs]]
name = \"TestOrg\"
accounts = [\"Granite\"]

[[orgs.projects]]
name = \"forge\"
path = \"{}\"
document_roots = [\"{}\"]

[[accounts]]
display_name = \"Granite\"
token = \"t\"
models = [\"claude-sonnet-5\"]
provider = \"anthropic\"
",
            root.display(),
            documents.display(),
        );
        std::fs::write(forge.join("forge.toml"), config).expect("write forge.toml");
        let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("workspace");
        workspace.install_db_for_test(
            forge_workspace::store::Db::open(&dir.path().join("db.redb")).expect("open db"),
        );
        (Arc::new(workspace), dir)
    }

    /// The fixture with the pricing refill driven by `fetcher`: the cache
    /// starts empty, so a scan answers unpriced and kicks the fetch, and
    /// the test owns what the fetch answers and when.
    pub(crate) fn workspace_with_pricing_fetcher(
        fetcher: forge_workspace::PricingFetcher,
    ) -> (Arc<Workspace>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let forge = dir.path().join("forge");
        std::fs::create_dir_all(&forge).expect("forge/");
        std::fs::write(forge.join("forge.toml"), CONFIG).expect("write forge.toml");
        let workspace =
            Workspace::new_for_test_with_pricing_fetcher(dir.path().to_owned(), fetcher)
                .expect("workspace");
        (Arc::new(workspace), dir)
    }

    /// The same fixture with a pricing snapshot already cached: the row is
    /// written into the store before the workspace opens it, the way the
    /// boot load expects to find it, so a scan prices from it with nothing
    /// left to fetch.
    pub(crate) fn workspace_with_pricing(json: &str) -> (Arc<Workspace>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let forge = dir.path().join("forge");
        std::fs::create_dir_all(&forge).expect("forge/");
        std::fs::write(forge.join("forge.toml"), CONFIG).expect("write forge.toml");
        let app_support = dir.path().join("app-support");
        std::fs::create_dir_all(&app_support).expect("app-support/");
        {
            let db_path = forge_workspace::store::path_for(&app_support, dir.path());
            std::fs::create_dir_all(db_path.parent().expect("stores/")).expect("stores/");
            let db = forge_workspace::store::Db::open(&db_path).expect("open db");
            forge_workspace::store::pricing::store(
                &db,
                &forge_workspace::store::pricing::CachedPricing {
                    fetched_at: std::time::SystemTime::now(),
                    json: json.to_owned(),
                },
            )
            .expect("seed the pricing cache");
        }
        let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("workspace");
        (Arc::new(workspace), dir)
    }

    /// A workspace whose durable Gotify and Slack subscriptions were
    /// written before it opened its store, so the boot load puts them in
    /// memory and the reads see real rows.
    pub(crate) fn workspace_with_connector_subs() -> (Arc<Workspace>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let forge = dir.path().join("forge");
        std::fs::create_dir_all(&forge).expect("forge/");
        std::fs::write(forge.join("forge.toml"), CONFIG).expect("write forge.toml");
        let app_support = dir.path().join("app-support");
        std::fs::create_dir_all(&app_support).expect("app-support/");
        {
            // `new_for_test` opens this exact path and loads both sets at
            // construction, so the rows have to be there first.
            let db_path = forge_workspace::store::path_for(&app_support, dir.path());
            std::fs::create_dir_all(db_path.parent().expect("stores/")).expect("stores/");
            let db = forge_workspace::store::Db::open(&db_path).expect("open db");
            forge_workspace::store::gotify::insert(&db, &gotify_sub("forge"))
                .expect("insert gotify sub");
            forge_workspace::store::slack::insert(&db, &slack_sub("forge"))
                .expect("insert slack sub");
        }
        let workspace = Workspace::new_for_test(dir.path().to_owned()).expect("workspace");
        (Arc::new(workspace), dir)
    }

    pub(crate) fn gotify_sub(project: &str) -> forge_primitives::GotifySubscription {
        forge_primitives::GotifySubscription {
            id: uuid::Uuid::new_v4(),
            project: project.to_owned(),
            team_role: None,
            applications: vec!["forge".to_owned()],
            min_priority: None,
            created_at: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    pub(crate) fn slack_sub(project: &str) -> forge_primitives::slack::SlackSubscription {
        forge_primitives::slack::SlackSubscription {
            id: uuid::Uuid::new_v4(),
            workspace: "acme".to_owned(),
            project: project.to_owned(),
            team_role: None,
            target: forge_primitives::slack::SlackSubscriptionTarget::DirectMessages,
            created_at: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    /// **The config's KB crosses as bytes, and `0` as whole** (#2374): the
    /// primitives test pins the field's parse, and this one pins the mapping
    /// the served-page cap is read through - dropping the `* 1024` would omit
    /// every record over 64 bytes with the suite green.
    #[test]
    fn the_record_cap_crosses_kilobytes_and_zero_means_whole() {
        assert_eq!(super::cap_bytes(64), 65_536, "64 KB is 65536 bytes");
        assert_eq!(super::cap_bytes(0), usize::MAX, "0 serves the record whole");
    }
}
