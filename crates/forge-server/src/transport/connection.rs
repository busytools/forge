//! One connection: the upgrade, what the server says first, and the loop
//! that answers what a client asks for.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use futures_util::stream::{FuturesUnordered, SplitStream};
use futures_util::{SinkExt as _, StreamExt};
use tokio::sync::{mpsc, oneshot};

use base64::Engine as _;
use forge_primitives::SessionSlot;
use forge_primitives::browser::{
    BrowserFrame, BrowserInputEvent, BrowserTabList, BrowserViewState, MouseAction,
};
use forge_primitives::document::DocumentRead;
use forge_primitives::wire::COMPRESSED_JSON_TAG;
use forge_workspace::browser::BrowserAttachment;
use serde_json::json;

use super::batch::{self, Batch};
use super::conversation::{SettledDeltaClaim, SettledDeltaKey, SettledDeltaLookup, SettledFrames};
use super::envelope::{
    ClientMessage, ClientSettings, SeatFrameWire, ServerMessage, Subject, is_dictate, is_seal,
};
use super::frame::FrameTransport as _;
use super::origin as origin_gate;
use super::wire::{
    CopyEpoch, FileContentWire, NotReady, OpenTimings, ReviewedThreadWire, SettledRead,
    SettledSnapshot, StreamVersion, cap_message_record, cap_tool_records, carry_checked_base,
    catch_up, conversation_for, copy_epoch_state, encode_subject, encode_subject_timed,
    floor_cursor, page_within, patch_for_record, patch_projection, placement_wire,
};
use super::{PROTOCOL_VERSION, TransportState, WRITE_BOUND, WriteStalled, write_within};
use crate::live::Live;
use crate::surface::{DictateOutcome, ViewSurface};
use crate::{Command, DispatchError, SeatUpdate, SessionUpdate};

/// The seats this connection is holding, each given back when this drops.
///
/// A plain vec would do, except that anything between the hold and the
/// clean-up - a panic in the encode, which folds a transcript and scans a
/// tree - takes the clean-up with it, and a seat's count left standing is a
/// loop the next viewer never gets. A guard runs on the way out of an unwind.
struct Holds<'a> {
    surface: &'a Arc<ViewSurface>,
    seats: Vec<SessionSlot>,
}

/// What this connection is watching, and which of it is on screen.
///
/// The two travel together because only a subject this connection watches can
/// reach it, and only a seat can be shown. **They mean different things**: the
/// subscription carries a seat's frames, and the showing is what spends its
/// marks.
#[derive(Default)]
struct Watching {
    subjects: Vec<Subject>,
    showing: Option<SessionSlot>,
    /// **The enrolment this connection proved, while the store still holds
    /// it.** A rotation is an enrolled client's news and no one else's, so
    /// `vault_rotated` is written only for this connection - and the row is
    /// re-checked at each delivery, so a revoked device's open connection
    /// stops hearing tokens at once rather than at its next reconnect. The
    /// id stays the wire's string; the workspace parsed and matched it
    /// already, and the re-check parses it again.
    vault_claimant: Option<String>,
    /// Whether the connection holds the showing's attach on [`Live`].
    ///
    /// **The two halves can arrive in either order.** Both clients subscribe
    /// first on a resume, but the route effect that sends `showing` races the
    /// page's mount, so a showing can still land before its subscribe. A mark
    /// is spent only when the pair is complete: the showing that lands first
    /// is remembered and the subscribe that completes it spends - never both,
    /// or the count would be two.
    showing_attached: bool,
    /// Each watched subject's last whole record and the version it is at.
    ///
    /// **The base every patch is diffed against.** Seeded by the subscribe
    /// answer and replaced by each patch's own record, so what crosses is
    /// exactly the move from what this connection's store holds to what the
    /// core holds now.
    streams: HashMap<Subject, StreamRecord>,
    /// Subjects whose record may have moved since `streams` was written.
    /// A burst of updates marks the same subject many times and is re-read
    /// once, at the deadline.
    dirty: HashSet<Subject>,
    /// Subjects with a read in flight off the loop.
    ///
    /// **A patch must never overtake the read of the same subject.** The
    /// off-loop read encodes the record before its answer seeds the base, so
    /// a patch fired while it runs is diffed against the OLD base and then
    /// the stale answer reverts it - the reverted field stays reverted. These
    /// subjects are marked dirty like any other and `emit_patches` defers
    /// them: the mark survives the seed, and the diff against the seeded base
    /// is what crosses. `finish_read` clears the entry whatever the outcome.
    reading: HashSet<Subject>,
    /// When the dirty set is re-read. Set by the first mark of a burst, so a
    /// stream that never goes quiet still patches at a bounded rate.
    patches_due: Option<Instant>,
}

/// One watched subject as this connection last served it.
struct StreamRecord {
    version: StreamVersion,
    /// What a patch for this subject can carry, as the base holds it - the
    /// projection, never the whole record (see `patch_projection`). A seat's
    /// base is the handful of fields its patch can name rather than the
    /// conversation and the file index no patch ever carries.
    projection: serde_json::Value,
    /// The tree a seat's `diff` and review slices were last drawn against.
    ///
    /// **`WorkChanged` is the frame that moves a seat's working row.** The
    /// branch layer (which branch, what it is ahead of, what the last base
    /// check measured) and the uncommitted tree both decide what the record's
    /// slices say, so a move in either re-reads the seat; the PR row and the
    /// issues a PR closes do not, and cross as the frame they already are.
    /// Held beside the base so a mark can tell the two apart without a read:
    /// the price is one seat encode per announced tree move, bounded by the
    /// patch coalesce. `None` for a subject whose record is not a seat's, and
    /// for a seat whose read is still in flight.
    stamp: Option<BranchStamp>,
}

/// The tree identity a seat's record states: what its `diff` and review
/// slices are drawn against.
///
/// **The uncommitted tree is part of it** because the tree half's threads are
/// placed against the working files on every record read: a file moving above
/// an anchor moves the placement, and nothing but a re-read would say so. The
/// cost of that is a seat encode per announced tree move, coalesced by
/// [`PATCH_COALESCE`]; the PR row and the issues a PR closes stay out, because
/// no slice is drawn from either.
#[derive(Clone, PartialEq)]
struct BranchStamp {
    branch: Option<String>,
    default_branch: Option<String>,
    ahead: Option<forge_primitives::git_diff::GitBranchAhead>,
    worktree: Option<forge_primitives::git_diff::GitDiffStats>,
    base: Option<forge_primitives::git_diff::BaseState>,
    base_error: Option<String>,
}

impl BranchStamp {
    /// The stamp a `WorkChanged` states.
    fn of(work: &crate::work::WorkState, git: &forge_primitives::git_diff::GitWorkView) -> Self {
        Self {
            branch: work.branch.clone(),
            default_branch: git.default_branch.clone(),
            ahead: git.ahead.clone(),
            worktree: git.worktree.clone(),
            base: git.base,
            base_error: git.base_error.clone(),
        }
    }

    /// The stamp a seat's whole record states, as the subscribe answer holds
    /// it: `work.branch` beside the `git` row the record carries.
    fn of_record(record: &serde_json::Value) -> Self {
        let str_at = |value: Option<&serde_json::Value>, path: &[&str]| -> Option<String> {
            let mut held = value?;
            for step in path {
                held = held.get(*step)?;
            }
            held.as_str().map(str::to_owned)
        };
        let json_at = |path: &[&str]| -> Option<serde_json::Value> {
            let mut held = record;
            for step in path {
                held = held.get(*step)?;
            }
            Some(held.clone())
        };
        Self {
            branch: str_at(Some(record), &["work", "branch"]),
            default_branch: str_at(Some(record), &["git", "default_branch"]),
            ahead: json_at(&["git", "ahead"]).and_then(|held| serde_json::from_value(held).ok()),
            worktree: json_at(&["git", "worktree"])
                .and_then(|held| serde_json::from_value(held).ok()),
            base: json_at(&["git", "base"]).and_then(|held| serde_json::from_value(held).ok()),
            base_error: str_at(Some(record), &["git", "base_error"]),
        }
    }
}

/// How long a dirty subject waits for the burst behind it.
///
/// One client paint's worth, near the frame batch's own window: a task write
/// and the frames it stirs fold into one encode, and a busy fleet patches at
/// this rate rather than once per frame.
const PATCH_COALESCE: Duration = Duration::from_millis(150);

impl Watching {
    /// Note that this subject's record may have moved.
    ///
    /// **A subject with a base is marked, and a subject with a read in flight
    /// is marked too** - `emit_patches` holds its patch until the read's
    /// answer has seeded the base. A subject with neither is dropped: there
    /// is no base to diff against and no answer coming that would make one.
    fn mark_dirty(&mut self, subject: Subject, at: Instant) {
        if !self.reading.contains(&subject) && !self.streams.contains_key(&subject) {
            return;
        }
        self.dirty.insert(subject);
        self.patches_due.get_or_insert(at + PATCH_COALESCE);
    }

    /// Seed the base a whole read hands the client.
    ///
    /// **The answer and its number are seeded together**, so a patch diffs
    /// from exactly what the client was handed; a re-subscribe of the same
    /// subject crosses as the next number. A mark taken while the read was in
    /// flight stays in [`Self::dirty`] and crosses as a patch against this
    /// seed - the read's own answer cannot carry it, because it was encoded
    /// before the update landed.
    fn seed(&mut self, subject: &Subject, data: &serde_json::Value) -> StreamVersion {
        let version = StreamVersion(
            self.streams.get(subject).map_or(1, |held| held.version.0.saturating_add(1)),
        );
        let projection = patch_projection(subject, data);
        let stamp = matches!(subject, Subject::Session(_)).then(|| BranchStamp::of_record(data));
        self.streams.insert(subject.clone(), StreamRecord { version, projection, stamp });
        version
    }
}

impl<'a> Holds<'a> {
    fn new(surface: &'a Arc<ViewSurface>) -> Self {
        Self { surface, seats: Vec::new() }
    }

    /// Remember a seat this connection is now holding.
    fn take(&mut self, slot: &SessionSlot) {
        self.seats.push(slot.clone());
    }

    /// Give back one hold, answering whether this connection had one.
    fn give_back(&mut self, slot: &SessionSlot) -> bool {
        let Some(at) = self.seats.iter().position(|held| held == slot) else {
            return false;
        };
        self.seats.remove(at);
        self.surface.release_seat(slot);
        true
    }
}

impl Drop for Holds<'_> {
    fn drop(&mut self) {
        for slot in &self.seats {
            self.surface.release_seat(slot);
        }
    }
}

/// How often a connection is asked to prove it is still there.
///
/// **The socket carried no keepalive**, so a peer that vanished without
/// closing - a slept machine, a wedged process, a network that went away -
/// left its viewer attached and any companion waiting, with neither side
/// told the other was gone. Every WebSocket client answers a Ping without its
/// app's involvement, so the answer is the proof.
pub(crate) const HEARTBEAT_EVERY: Duration = Duration::from_secs(15);

/// How long a ping may go unanswered before the connection is reaped. Four
/// missed beats: long enough that a busy peer is never cut, short enough that
/// a role is not held by a corpse for the minutes a TCP retransmission timeout
/// takes. **Chosen, not measured**: the one number it changes for a person is
/// how fast a call on a paused host fails (a tool call's own bound is longer).
pub(crate) const HEARTBEAT_DEAD: Duration = Duration::from_secs(60);

/// How long a connection may write nothing before a watchdog outside its
/// future ends it.
///
/// **The keepalive cannot watch its own task.** Its beat is a branch in the
/// connection's own `select!`, so a task parked in an await never reaches it:
/// no ping goes out, no reap happens, and the socket stays open while the
/// server says nothing. That is the 2026-11-09 freeze, 26.7 minutes of
/// silence with the process alive and the log's last line a hook response.
///
/// **The bound is on completed writes, not loop turns.** The longest gap a
/// healthy connection can leave between two of them is one write waiting out
/// its whole bound ([`WRITE_BOUND`]) plus the snapshot encode this server does
/// on the loop, which has no bound of its own; an idle connection still writes
/// its keepalive ping every [`HEARTBEAT_EVERY`]. So the wedge bound is four
/// write bounds: far above the slowest write measured (31.6 s) and above
/// anything a giant seat's encode has been seen to take, because a healthy
/// connection reaped mid-record would redial into the same record for ever.
/// **Chosen, not measured**: the number it changes for a person is how fast a
/// connection wedged behind a stalled subsystem is let go.
pub(crate) const WEDGE_DEAD: Duration = Duration::from_secs(240);

/// The connection's own clock: one stamp per **completed socket write**, and
/// the seat it last said it was showing.
///
/// **A task cannot watch itself.** The keepalive answers a peer that went
/// away while the loop still runs; it cannot see the loop itself parked in an
/// await, because a `select!` branch never fires while another branch is being
/// driven. **A loop turn is not progress either**: one pass can issue several
/// bounded writes (`batch::flush` feeds one or two frames, then a snapshot,
/// then an optional home snapshot), so a turn-based stamp would claim progress
/// the connection did not make. The stamp sits where every frame crosses - the
/// [writer](Writer), on a completed flush - so the watchdog's bound means "no
/// write completed in the bound", which is what it claims.
#[derive(Debug)]
struct Progress {
    /// `tokio`'s clock rather than the standard one, so a test that pauses
    /// time pauses the watchdog with it.
    base: tokio::time::Instant,
    at: std::sync::atomic::AtomicU64,
    /// The seat this connection last showed, for a wedge's own record: a
    /// connection can watch several seats, and the one on screen is what a
    /// person would name.
    showing: std::sync::Mutex<Option<SessionSlot>>,
}

impl Progress {
    fn new() -> Self {
        Self {
            base: tokio::time::Instant::now(),
            at: std::sync::atomic::AtomicU64::new(0),
            showing: std::sync::Mutex::new(None),
        }
    }

    /// One write completed and its bytes were flushed.
    fn stamp(&self) {
        let millis = u64::try_from(self.base.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.at.store(millis, Ordering::Relaxed);
    }

    /// How long the connection has been parked since its last write.
    fn silent_for(&self, now: tokio::time::Instant) -> Duration {
        let last = Duration::from_millis(self.at.load(Ordering::Relaxed));
        now.saturating_duration_since(self.base + last)
    }

    /// Record the seat this connection says it is showing.
    fn note_showing(&self, seat: Option<&SessionSlot>) {
        *self.showing.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = seat.cloned();
    }

    /// The seat this connection was showing when it stopped.
    fn showing_seat(&self) -> Option<SessionSlot> {
        self.showing.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

/// A connection task that stopped making progress.
///
/// Carried out to the log rather than raised as a failure: the connection is
/// over, and what a reader can act on is which connection it was and for how
/// long it said nothing.
#[derive(Debug)]
struct WedgeStalled {
    bound: Duration,
    silent: Duration,
}

impl std::fmt::Display for WedgeStalled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "no write completed on the connection for {:?}, past its {:?} bound",
            self.silent, self.bound
        )
    }
}

impl std::error::Error for WedgeStalled {}

/// The peer stopped answering the keepalive's ping, so the connection was
/// ended from inside its own loop.
///
/// Its own marker because [`ending`] is what tells a teardown record which
/// way the connection went: a reap is not a clean close, and reporting it as
/// one hid every vanished peer behind `closed`.
#[derive(Debug)]
struct PeerVanished;

impl std::fmt::Display for PeerVanished {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the peer never answered the keepalive's ping")
    }
}

impl std::error::Error for PeerVanished {}

/// The connection's writer task ended without leaving a record, which is
/// forge's own bug rather than the peer leaving.
///
/// **Its own marker because [`ending`] names the way out**: a writer that
/// panicked would otherwise be recorded as a clean close, and a forge bug
/// would be invisible behind the client's own name.
#[derive(Debug)]
struct WriterLost;

impl std::fmt::Display for WriterLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the connection's writer task ended without recording why")
    }
}

impl std::error::Error for WriterLost {}

/// One connection's keepalive: the ping it has out, if any.
///
/// **A silent read is not evidence of a dead peer until something has been
/// asked of it.** A connection can spend longer than the bound writing - a
/// 3.5 MB snapshot to a slow client was measured at 31.6 s - while the peer
/// reads nothing at all, and a rule that counted "no frame read" as silence
/// would kill a live client. What is tracked here is the one thing the peer
/// was actually asked for: an unanswered ping, stamped once the writer
/// reports it on the wire.
#[derive(Debug, Default)]
struct Keepalive {
    state: std::sync::Mutex<KeepaliveState>,
}

#[derive(Debug, Default)]
struct KeepaliveState {
    /// When the outstanding ping was written, `None` when none is out. Any
    /// inbound frame clears it, because any frame is the peer answering in
    /// some form. Tokio's clock rather than the standard one, so a test that
    /// pauses time pauses the deadline with it - the clock [`Progress`]
    /// already keeps.
    sent: Option<tokio::time::Instant>,
    /// How many frames have arrived. **A ping's completion can be polled
    /// after the answer it produced**: the select is biased to reads, so a
    /// Pong and the writer's completion can both be ready on the same pass
    /// and the Pong wins. The generation captured when the ping was queued
    /// is what tells the completion its answer has already landed - without
    /// it, the stamp would arm a deadline for a ping the peer answered and
    /// reap a live streaming client 60 s later.
    heard: u64,
}

/// What one beat should do.
#[derive(Debug, PartialEq, Eq)]
enum Beat {
    /// Send a ping, and wait for an answer.
    Ping,
    /// A ping is out and still inside the bound.
    Wait,
    /// A ping went unanswered past the bound: the peer is not reading.
    Reap,
}

impl Keepalive {
    fn lock(&self) -> std::sync::MutexGuard<'_, KeepaliveState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The outstanding ping's send time, if one is out.
    fn sent(&self) -> Option<tokio::time::Instant> {
        self.lock().sent
    }

    /// A frame arrived, so whatever was asked, the peer is answering.
    fn heard(&self) {
        let mut state = self.lock();
        state.sent = None;
        state.heard = state.heard.wrapping_add(1);
    }

    /// The generation a ping is queued under: any answer that lands after
    /// this point moves it.
    fn generation(&self) -> u64 {
        self.lock().heard
    }

    /// A ping the writer has just written, stamped **only if no frame has
    /// arrived since it was queued**. A ping held behind a stalled frame
    /// owes the peer nothing until it is on the wire, and a ping the peer
    /// already answered owes nothing at all.
    fn stamp_if_unheard(&self, generation: u64, at: tokio::time::Instant) {
        let mut state = self.lock();
        if state.heard == generation {
            state.sent = Some(at);
        }
    }

    /// What this beat should do. **Asking does not stamp the deadline**: the
    /// ping is queued behind whatever the writer is holding, and a deadline
    /// taken before it reaches the wire would expire before the peer saw it.
    fn beat(&self, now: tokio::time::Instant, dead: Duration) -> Beat {
        match self.sent() {
            Some(at) if now.duration_since(at) >= dead => Beat::Reap,
            Some(_) => Beat::Wait,
            None => Beat::Ping,
        }
    }
}

/// One tab this connection is viewing: its profile, its id, its frames and
/// its state.
struct Viewing {
    key: String,
    id: u16,
    /// The tab this connection is on. **Every frame, gesture and state frame
    /// is this tab's**; another tab's paint is not this viewer's to draw.
    tab: u16,
    frames: tokio::sync::watch::Receiver<Option<BrowserFrame>>,
    view: tokio::sync::watch::Receiver<BrowserViewState>,
    nav: tokio::sync::watch::Receiver<Option<forge_primitives::browser::BrowserNavState>>,
    failures: tokio::sync::watch::Receiver<Option<String>>,
    files: tokio::sync::watch::Receiver<Option<forge_primitives::browser::BrowserFileAsk>>,
    downloads: tokio::sync::broadcast::Receiver<forge_primitives::browser::BrowserDownload>,
    audio: tokio::sync::broadcast::Receiver<forge_primitives::browser::BrowserAudio>,
    /// The last sequence written to the socket, so a change that re-announces
    /// the same newest frame is not sent twice.
    last_frame: Option<u32>,
}

impl Viewing {
    fn new(attachment: BrowserAttachment) -> Self {
        Self {
            key: attachment.key,
            id: attachment.id,
            tab: attachment.tab,
            frames: attachment.frames,
            view: attachment.view,
            nav: attachment.nav,
            failures: attachment.failures,
            files: attachment.files,
            downloads: attachment.downloads,
            audio: attachment.audio,
            last_frame: None,
        }
    }
}

/// This connection's browser half: the tab it draws and the strip it follows.
///
/// **One value rather than two arguments**, because the read loop and its
/// per-message handler already carry the connection's whole mutable state and
/// two more fields would push both past the arity a reader can hold.
#[derive(Default)]
struct BrowserViewing {
    viewing: Option<Viewing>,
    tabs: Option<tokio::sync::watch::Receiver<BrowserTabList>>,
}

/// The terminal this connection is viewing.
struct TerminalViewing {
    seat: forge_primitives::SessionSlot,
    id: u16,
    entry: std::sync::Arc<forge_workspace::terminal::TerminalEntry>,
    output: tokio::sync::broadcast::Receiver<forge_workspace::terminal::OutputChunk>,
    /// The controller every viewer follows, so a take or a release reaches
    /// all of a terminal's bars, not only the one that pressed.
    control: tokio::sync::watch::Receiver<Option<u64>>,
    /// This connection's own viewer number, which a bar compares against the
    /// controller to say whether the role is its own.
    viewer: u64,
    /// Set by `terminal_pause`: frames keep arriving from the terminal, and
    /// the loop drops them until a resume sends a fresh repaint.
    paused: bool,
    /// The last sequence written, so a resume can tell the client where the
    /// stream continues.
    last_seq: u32,
}

/// This connection's terminal half.
#[derive(Default)]
struct TerminalViewingState {
    viewing: Option<TerminalViewing>,
    /// **The role this connection holds, so a dropped socket gives the
    /// keyboard back.** A lower releases it explicitly; this is the crash
    /// path, where no detach ever arrives.
    role: Option<(std::sync::Arc<forge_workspace::terminal::TerminalEntry>, u64)>,
}

impl Drop for TerminalViewingState {
    fn drop(&mut self) {
        if let Some((entry, viewer)) = self.role.take() {
            entry.release_control(viewer);
        }
    }
}

/// The viewer halves one connection carries: the browser tab it draws and
/// the terminal it is attached to. **One value rather than four arguments**,
/// because the read loop already carries the connection's whole mutable
/// state and the pair would push every handler past the arity a reader can
/// hold.
#[derive(Default)]
struct Viewers {
    browser: BrowserViewing,
    terminal: TerminalViewingState,
}

impl Drop for TerminalViewing {
    fn drop(&mut self) {
        // **The viewer count comes off however the attachment ends**: a
        // lowered surface, a dropped socket and a re-attach all pass here.
        // The role is the connection's rather than the viewing's -
        // `TerminalViewingState` holds it - so a lower does not release it.
        self.entry.attached.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Send the attached terminal's screen as a VT stream, and where the stream
/// continues from.
fn send_terminal_view<S>(
    socket: &mut ClientSocket<S>,
    viewing: &TerminalViewing,
    repaint: &[u8],
) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin + Send,
{
    send(
        socket,
        ServerMessage::TerminalView {
            seat: viewing.seat.clone(),
            id: viewing.id,
            cols: viewing.entry.terminal.cols(),
            rows: viewing.entry.terminal.rows(),
            seq: viewing.last_seq,
            screen: String::from_utf8_lossy(repaint).into_owned(),
            viewers: u32::try_from(
                viewing.entry.attached.load(std::sync::atomic::Ordering::Relaxed),
            )
            .unwrap_or(u32::MAX),
            viewer: viewing.viewer,
            controller: viewing.entry.controller(),
        },
    )
}

/// What the terminal has for the loop.
enum TerminalEvent {
    Chunk(forge_workspace::terminal::OutputChunk),
    /// The person's control moved to or from a viewer.
    Control(Option<u64>),
    /// The viewer fell further behind than the broadcast holds: the next
    /// thing it hears is a fresh screen, not a lossy byte stream.
    Resync,
    /// The terminal went away.
    Gone,
}

/// The next thing this connection's terminal has for the loop.
async fn next_terminal_event(viewing: &mut Option<TerminalViewing>) -> Option<TerminalEvent> {
    let Some(viewing) = viewing.as_mut() else { return std::future::pending().await };
    // **The exit is watched beside the stream.** The connection holds the
    // terminal, so the broadcast never closes while a viewer is attached; the
    // shell's own exit is what says the viewer is drawing a dead screen.
    let mut exit = viewing.entry.terminal.exit_stream();
    if !viewing.entry.terminal.is_alive() {
        return Some(TerminalEvent::Gone);
    }
    loop {
        let chunk = tokio::select! {
            chunk = viewing.output.recv() => chunk,
            _ = exit.changed() => return Some(TerminalEvent::Gone),
            changed = viewing.control.changed() => {
                if changed.is_ok() {
                    return Some(TerminalEvent::Control(*viewing.control.borrow()));
                }
                continue;
            }
        };
        match chunk {
            Ok(chunk) => {
                if viewing.paused {
                    viewing.last_seq = chunk.seq;
                    continue;
                }
                viewing.last_seq = chunk.seq;
                return Some(TerminalEvent::Chunk(chunk));
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(lost)) => {
                tracing::debug!(
                    event_name = "terminal_viewer_lagged",
                    id = viewing.id,
                    lost,
                    "a terminal viewer fell behind and is being resynced"
                );
                return Some(TerminalEvent::Resync);
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                return Some(TerminalEvent::Gone);
            }
        }
    }
}

/// What a viewer has to say to the loop.
enum ViewEvent {
    Frame(BrowserFrame),
    State(BrowserViewState),
    Nav(forge_primitives::browser::BrowserNavState),
    Failed(String),
    File(forge_primitives::browser::BrowserFileAsk),
    Download {
        download: forge_primitives::browser::BrowserDownload,
        /// The offer was dropped before a viewer read it, so its words name a
        /// loss rather than a save that failed.
        dropped: bool,
        /// How many offers the backlog dropped: the shell's title says one
        /// loss or many from it.
        lost: Option<u64>,
    },
    Audio(forge_primitives::browser::BrowserAudio),
}

/// **The drop notice says "four" in words**, and the backlog that decides it
/// lives in forge-primitives so every platform compiles the coupling: a
/// change there must change the words, and the mismatch is a compile error
/// rather than a notice that lies.
const _: () = assert!(
    forge_primitives::browser::DOWNLOAD_BACKLOG == 4,
    "the drop notice says 'four' finished downloads; change the words with the backlog"
);

/// The next thing this connection's viewer has for the loop.
///
/// **A connection with no viewer parks here**, so its branch is inert
/// rather than ending the loop - the same shape [`next_update`] uses. The
/// watch holds one value per source, so a viewer that falls behind is
/// served the newest frame rather than a queue.
async fn next_view_event(viewing: &mut Option<Viewing>) -> ViewEvent {
    let Some(viewing) = viewing.as_mut() else { return std::future::pending().await };
    loop {
        // **A sender that ends says which one it was.** The tab's own state
        // and history end with the tab; the profile's senders end with the
        // browser. One refusal for both told a viewer on a closed tab that
        // the whole browser had gone.
        let ready = tokio::select! {
            changed = viewing.frames.changed() => changed.map(|()| 0_u8).map_err(|_| 10_u8),
            changed = viewing.view.changed() => changed.map(|()| 1_u8).map_err(|_| 11_u8),
            changed = viewing.failures.changed() => changed.map(|()| 2_u8).map_err(|_| 12_u8),
            changed = viewing.nav.changed() => changed.map(|()| 3_u8).map_err(|_| 13_u8),
            changed = viewing.files.changed() => changed.map(|()| 4_u8).map_err(|_| 14_u8),
            download = viewing.downloads.recv() => match download {
                Ok(download) => {
                    return ViewEvent::Download { download, dropped: false, lost: None };
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(lost)) => {
                    tracing::warn!(
                        event_name = "browser_download_lagged",
                        profile = %viewing.key,
                        profile_id = viewing.id,
                        tab = viewing.tab,
                        lost,
                        "a viewer fell behind a finished download and lost it"
                    );
                    // **A loss the person can see, through the save door.**
                    // The shell has one user-facing channel for a download
                    // that will not arrive - the refusal the save door
                    // raises - and a second, non-modal surface for a corner
                    // case is machinery this cut does not add. `dropped`
                    // tells the shell to title it as a loss rather than as a
                    // save that failed.
                    //
                    // **The loss is the profile's, not the viewer's tab's**:
                    // the broadcast carries every tab's offers, so the words
                    // name the backlog and never a tab, and `tab: None` is
                    // what says so on the wire.
                    let why = if lost == 1 {
                        "a finished download was dropped before this viewer read it: the \
                         profile's backlog holds at most four finished downloads at a time"
                            .to_owned()
                    } else {
                        format!(
                            "{lost} finished downloads were dropped before this viewer read \
                             them: the profile's backlog holds at most four finished downloads \
                             at a time"
                        )
                    };
                    return ViewEvent::Download {
                        download: forge_primitives::browser::BrowserDownload {
                            tab: None,
                            name: "download".to_owned(),
                            bytes: Vec::new(),
                            error: Some(why),
                        },
                        dropped: true,
                        lost: Some(lost),
                    };
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    std::future::pending().await
                }
            },
            packet = viewing.audio.recv() => match packet {
                // **Only this viewer's tab is heard.** One profile's audio
                // broadcast carries every tab, and another page's sound is
                // not this viewer's to play.
                Ok(packet) if packet.tab == viewing.tab => return ViewEvent::Audio(packet),
                // Another tab's packet, or one a viewer fell behind: it
                // loses packets, not the stream, and the next it can take
                // resumes playback.
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    std::future::pending().await
                }
            },
        };
        match ready {
            Ok(0) => {
                let frame = viewing.frames.borrow_and_update().clone();
                // **The watch is this tab's own**, so a frame from another
                // tab cannot arrive here; the tab check is the wire's own
                // identity, kept against a frame that names another.
                if let Some(frame) = frame
                    && frame.tab == viewing.tab
                    && viewing.last_frame != Some(frame.seq)
                {
                    viewing.last_frame = Some(frame.seq);
                    return ViewEvent::Frame(frame);
                }
            }
            Ok(1) => return ViewEvent::State(*viewing.view.borrow_and_update()),
            Ok(2) => {
                if let Some(reason) = viewing.failures.borrow_and_update().clone() {
                    return ViewEvent::Failed(reason);
                }
            }
            Ok(3) => {
                if let Some(nav) = *viewing.nav.borrow_and_update() {
                    return ViewEvent::Nav(nav);
                }
            }
            Ok(4) => {
                if let Some(ask) = *viewing.files.borrow_and_update() {
                    return ViewEvent::File(ask);
                }
            }
            Ok(_) => {}
            // **The tab's own senders go when the tab does**, and the
            // refusal names it so the client lowers that surface and can pick
            // another. The profile's senders going is the browser's end.
            // **A host's death is the cause when it has one**: the failure
            // watch is published before the per-tab senders close, and a
            // viewer that woke on the close alone would read the tab as
            // closed and never hear why.
            Err(10 | 11 | 13) => {
                if let Some(reason) = viewing.failures.borrow().clone() {
                    return ViewEvent::Failed(reason);
                }
                return ViewEvent::Failed(format!("tab {} was closed", viewing.tab));
            }
            Err(_) => {
                if let Some(reason) = viewing.failures.borrow().clone() {
                    return ViewEvent::Failed(reason);
                }
                return ViewEvent::Failed("the browser was closed".to_owned());
            }
        }
    }
}

/// The next tab list this connection asked to follow, or a future that never
/// resolves while it follows none - the same shape [`next_view_event`] uses,
/// so a connection with no strip parks rather than ending the loop.
async fn next_tab_change(
    tabs: &mut Option<tokio::sync::watch::Receiver<BrowserTabList>>,
) -> Option<BrowserTabList> {
    let Some(tabs) = tabs.as_mut() else { return std::future::pending().await };
    match tabs.changed().await {
        Ok(()) => Some(tabs.borrow_and_update().clone()),
        // The profile's rows are gone with the service: nothing more will
        // change, and the branch stays out of the way.
        Err(_) => std::future::pending().await,
    }
}

/// The largest message a client may send.
///
/// **The cap is abuse's, not a prompt's.** A command carries a session's
/// whole prompt text, and 16 MiB is the bound the socket has always
/// allowed; the dictation payload's 16 KiB is a frame size, and applying it
/// to every inbound message tore the connection on a large prompt - with no
/// reply on a prompt, the loss was silent (measured on the dev stack).
const MAX_CLIENT_MESSAGE_BYTES: usize = 16 * 1024 * 1024 + 10;

/// Take the upgrade and give the connection its own task.
///
/// Both tungstenite limits are raised to the one inbound cap: the frame
/// limit (16 MiB by default here, exactly the cap) and the message limit
/// (64 MiB by default, lowered to the cap so one message cannot be several
/// frames past what a single frame may be). A frame the cap refuses never
/// reaches [`super::frame`]; anything under it does, and a dictation payload
/// a shade too big is refused there with its reason rather than tearing the
/// socket.
pub async fn upgrade(
    ws: WebSocketUpgrade,
    State(state): State<Arc<TransportState>>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Response {
    // A browser always sends one Origin; a second header, or one that is not
    // text, is nothing a client forge ships produces.
    let mut origin: Option<&str> = None;
    let mut malformed = false;
    for value in headers.get_all(header::ORIGIN) {
        match (value.to_str(), origin) {
            (Ok(text), None) => origin = Some(text),
            _ => malformed = true,
        }
    }
    if malformed || !origin_gate::allows(origin, &state.surface.server_config()) {
        // A malformed request is refused whatever its first value said, so
        // the line must not print an origin the gate would have allowed.
        let refused_origin =
            if malformed { "<malformed>" } else { origin.unwrap_or("<malformed>") };
        tracing::warn!(
            target: "forge_server::transport",
            event_name = "socket_origin_refused",
            origin = refused_origin,
            peer = %peer,
            "refused a socket upgrade from an origin forge does not serve",
        );
        return (StatusCode::FORBIDDEN, "origin refused").into_response();
    }
    // **The compression capability is declared at the dial, not claimed
    // mid-stream.** A `deflate=1` query on the socket URL is ignored by every
    // server that predates it, so a new client reaching an old one keeps the
    // text frames it knows, and a client that says nothing (every installed
    // build before this one) never receives a frame it cannot read.
    let deflate = uri.query().is_some_and(|query| query.split('&').any(|pair| pair == "deflate=1"));
    // The origin is owned from here on: the handshake's headers are gone by
    // the time the connection task runs, and the attach record names it.
    let origin = origin.map(str::to_owned);
    let limit = MAX_CLIENT_MESSAGE_BYTES;
    ws.max_frame_size(limit)
        .max_message_size(limit)
        .on_upgrade(move |socket| greet(socket, state, peer, deflate, origin))
}

/// The frame that tells a client it is speaking to a forge and carries the
/// `[client]` sets it draws with. Built when the connection opens, so a
/// reload applies to the next connection.
fn greeting_for(client: &forge_primitives::ClientConfig, state: &TransportState) -> ServerMessage {
    ServerMessage::Greeting {
        version: PROTOCOL_VERSION,
        forge_version: crate::FORGE_VERSION.to_owned(),
        forge_version_short: crate::FORGE_VERSION_SHORT.to_owned(),
        settings: ClientSettings::new(client, state.surface.dictate_axes()),
    }
}

/// This connection as the log names it: the number its takes are told apart
/// by, and the address it is attached from.
#[derive(Clone, Copy)]
struct Caller {
    id: u64,
    peer: std::net::SocketAddr,
}

/// A message on its way through the loop: who sent it, and when it reached
/// this connection. The instant is the arrival's rather than the handling's,
/// so an ask that queued behind an earlier read pays that wait in its open.
#[derive(Clone, Copy)]
struct Arrival {
    caller: Caller,
    at: Instant,
}

/// Greet, then serve the client until it goes.
///
/// The greeting is what tells a client it is speaking to a forge rather
/// than to whatever else holds the port, and it carries the settings the
/// client draws with - so the client is configured before it draws anything
/// rather than discovering a theme later.
async fn greet<S>(
    socket: S,
    state: Arc<TransportState>,
    peer: std::net::SocketAddr,
    deflate: bool,
    origin: Option<String>,
) where
    S: futures_util::Stream<Item = Result<Message, axum::Error>>
        + futures_util::Sink<Message, Error = axum::Error>
        + Unpin
        + Send
        + 'static,
{
    // **The watchdog's clock is made before the socket**, because the task
    // that stamps it is the writer's and is started with the split. Every
    // frame this connection writes stamps it, whichever path built the frame.
    let progress = Arc::new(Progress::new());
    let mut socket = ClientSocket::new(socket, deflate, Arc::clone(&progress));
    // **The connection's own number is minted once, where it starts**, so
    // every record about it - attached, stalled, wedged, ended - names the
    // same client and a reader can follow one connection through the log.
    let me = mint_connection_id();
    // **An attach names the client, so a stall has a log to ask for.** The
    // shell keeps its perf log on the host that dialed, a web page's log is
    // forge's own `forge-perf-web.log`, and a native client has neither.
    tracing::debug!(
        target: "forge_server::transport",
        event_name = "connection_attached",
        client = me,
        peer = %peer,
        origin = origin.as_deref().unwrap_or("<none>"),
        client_kind = origin_gate::kind(origin.as_deref()),
        "a client attached, and its kind names the client-side log it is read from",
    );
    let client = state.surface.client_config();
    let greeting = greeting_for(&client, &state);
    let Ok(text) = serde_json::to_string(&greeting) else {
        tracing::error!(
            target: "forge_server::transport",
            event_name = "greeting_unencodable",
            "the greeting could not be encoded, so this connection has nothing to say",
        );
        return;
    };
    // **The greeting queues and the connection carries on.** A write that
    // cannot complete ends the connection through the writer's own record in
    // `supervise`, not here: the enqueue cannot fail, and a peer that reads
    // nothing is the writer's bound to find.
    socket.write(Message::Text(text.into()));
    // The effective config follows the greeting in the same open: the
    // greeting names the sets a client draws with, and the document is what
    // the client's settings frame reads. It is already encoded once for every
    // connection.
    let settings = state.settings.subscribe();
    let sent_settings = state.settings.borrow().clone();
    if let Some(text) = &sent_settings {
        socket.write(frame_for(&socket, text));
    }
    if let Err(error) =
        supervise(&mut socket, &state, peer, me, settings, sent_settings, &progress).await
    {
        // **An ending names the client and the seat it had on screen**, so it
        // is read beside the stall and wedge records it shares a clock with
        // rather than as an anonymous error.
        let slot = shown_seat(progress.showing_seat().as_ref());
        tracing::debug!(
            target: "forge_server::transport",
            event_name = "connection_ended",
            client = me,
            peer = %peer,
            slot = %slot,
            %error,
            "the connection ended on an error rather than on the client closing",
        );
    }
}

/// What a connection leaves behind when it ends.
///
/// **Held by the supervisor rather than inside the connection future.** A
/// wedged connection is dropped, not returned from, and a teardown written
/// after the future's last await is teardown a reap never runs.
struct ConnectionLife {
    /// This connection's own number: the stamp that names which take is this
    /// connection's, on the commands that start and stop one and on the
    /// updates that come back.
    me: u64,
    watching: Watching,
    /// The seats this connection claimed takes for, and whether it is
    /// recording the read-aloud set. Here rather than inside the future
    /// because the teardown that closes every one of them runs after it. A
    /// refused start adds its seat too - the dispatch cannot tell a
    /// registration from a refusal, both answering through the stream - and
    /// only a take that ENDS takes it back out; a refusal leaves it, because
    /// the take it answers never ran.
    dictate: Streaming,
}

impl ConnectionLife {
    fn new(me: u64) -> Self {
        Self { me, watching: Watching::default(), dictate: Streaming::default() }
    }
}

/// Run one connection under the wedge watchdog.
///
/// **The keepalive cannot watch its own task**: its beat is a branch in the
/// connection's own `select!`, so a connection parked in an await never
/// reaches it. This watchdog sits outside the future, samples the connection's
/// completed writes (the stamp every frame flushes through), and ends it when
/// none lands within the bound - then runs the same teardown a clean end does,
/// because a reap that leaked the seat, the take or the browser viewer would
/// trade a silent hang for a silent leak.
async fn supervise<S>(
    socket: &mut ClientSocket<S>,
    state: &Arc<TransportState>,
    peer: std::net::SocketAddr,
    me: u64,
    settings: tokio::sync::watch::Receiver<Option<Arc<str>>>,
    sent_settings: Option<Arc<str>>,
    progress: &Progress,
) -> anyhow::Result<()>
where
    S: futures_util::Stream<Item = Result<Message, axum::Error>>
        + futures_util::Sink<Message, Error = axum::Error>
        + Unpin
        + Send,
{
    let mut life = ConnectionLife::new(me);
    // The future's borrow of `life` ends with this block, whether the
    // connection returned or the watchdog dropped it, which is what lets the
    // teardown below run on either path.
    let outcome = {
        let connection = drive(socket, state, peer, settings, sent_settings, &mut life);
        tokio::pin!(connection);
        let mut sample = tokio::time::interval(state.heartbeat.every);
        sample.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // The first tick is consumed because an interval fires at once.
        sample.tick().await;
        loop {
            tokio::select! {
                // **A connection that finished is never reported as wedged**:
                // the completion is polled first, so a beat that comes due in
                // the same pass cannot outrun the ending it would describe.
                biased;
                outcome = &mut connection => break outcome,
                _ = sample.tick() => {
                    let silent = progress.silent_for(tokio::time::Instant::now());
                    if silent < state.heartbeat.wedge {
                        continue;
                    }
                    // **A wedge is forge's own problem, so it is a warning**
                    // and it names the connection and the seat on screen: a
                    // reader can act on which page stopped, not on a number.
                    // `<none>` when the client had shown nothing, which reads
                    // as no seat rather than as an empty one.
                    let slot = shown_seat(progress.showing_seat().as_ref());
                    tracing::warn!(
                        target: "forge_server::transport",
                        event_name = "connection_wedged",
                        client = me,
                        peer = %peer,
                        slot = %slot,
                        silent_ms = silent.as_secs_f64() * 1000.0,
                        bound_seconds = state.heartbeat.wedge.as_secs(),
                        "no write completed on this connection past its bound, so it is ended: \
                         something it awaited never answered",
                    );
                    break Err(anyhow::Error::new(WedgeStalled {
                        bound: state.heartbeat.wedge,
                        silent,
                    }));
                }
            }
        }
    };
    if let Err(error) = &outcome
        && let Some(stalled) = error.downcast_ref::<WriteStalled>()
    {
        // **A stalled write names the seat and the peer**, so a slow open can
        // be tied to the page on screen and to the address that dialed: the
        // write's own record never lands, and this is the only record it gets.
        let slot = shown_seat(progress.showing_seat().as_ref());
        tracing::debug!(
            target: "forge_server::transport",
            event_name = "connection_write_stalled",
            client = me,
            peer = %peer,
            slot = %slot,
            bound_seconds = stalled.bound.as_secs(),
            waited_ms = stalled.waited.as_secs_f64() * 1000.0,
            "a frame write outlived its bound, so the connection is ended: the peer stopped \
             reading",
        );
    }
    finish(state, &mut life, &outcome).await;
    // **The writer never outlives the read half, and nothing waiting in its
    // queue is drained.** A client that closed has nobody to read the frames
    // left behind, and a writer waiting on a write that outlived its bound
    // would otherwise hold the socket half open past the connection's end.
    if let Some(error) = socket.stop_writer().await {
        // **A writer that unwound is forge's own problem, and the read half
        // is already gone**: this is the only record the panic gets, so it
        // carries the connection, the peer and the seat a reader acts on.
        let slot = shown_seat(progress.showing_seat().as_ref());
        tracing::warn!(
            target: "forge_server::transport",
            event_name = "connection_writer_lost",
            client = me,
            peer = %peer,
            slot = %slot,
            %error,
            "the connection's writer task ended on a panic after the read half was gone",
        );
    }
    outcome
}

/// The seat a connection was showing, as its records name it: the slot a
/// person can act on, or `<none>` when it had shown nothing. One spelling for
/// every record that carries it, so the wedged, stalled, ended and detach
/// records of one connection can be read against each other.
fn shown_seat(seat: Option<&SessionSlot>) -> String {
    seat.map_or_else(|| "<none>".to_owned(), SessionSlot::display)
}

/// Why a connection ended, for the teardown records that run after it: a
/// wedge and a clean close leave the same marks to release, and a reader
/// looking at one of them has to know which it was.
fn ending(outcome: &anyhow::Result<()>) -> &'static str {
    match outcome {
        Ok(()) => "closed",
        Err(error) if error.downcast_ref::<WedgeStalled>().is_some() => "wedged",
        Err(error) if error.downcast_ref::<PeerVanished>().is_some() => "vanished",
        Err(_) => "error",
    }
}

/// Read what a client sends, and hear what its subscriptions asked for.
///
/// Every client message that carries a question is answered: a client is
/// never left waiting on a message this server chose to drop, which is the
/// failure that reads as a hang rather than as an error. Five carry none and
/// are deliberately answered with nothing - `Showing`, `ClientPerf`,
/// `Unsubscribe`, `BrowserDetach` and `BrowserResize` are statements the
/// server books, not requests.
async fn drive<S>(
    socket: &mut ClientSocket<S>,
    state: &Arc<TransportState>,
    peer: std::net::SocketAddr,
    settings: tokio::sync::watch::Receiver<Option<Arc<str>>>,
    sent_settings: Option<Arc<str>>,
    life: &mut ConnectionLife,
) -> anyhow::Result<()>
where
    S: futures_util::Stream<Item = Result<Message, axum::Error>>
        + futures_util::Sink<Message, Error = axum::Error>
        + Unpin
        + Send,
{
    // Answers the read loop hands off rather than awaiting, so a slow handler
    // holds nothing behind it (#2445): a reply-carrying command's answer, or a
    // subscribe's record when that read ran off the loop.
    let lane = AnswerChannel::open();
    drive_with_replies(socket, state, peer, settings, sent_settings, life, lane).await
}

/// The answer lane's two ends, handed to a connection whole so a test can hold
/// the sending side and answer as a released read would.
struct AnswerChannel {
    reply: mpsc::UnboundedSender<Answer>,
    answers: mpsc::UnboundedReceiver<Answer>,
}

impl AnswerChannel {
    fn open() -> Self {
        let (reply, answers) = mpsc::unbounded_channel();
        Self { reply, answers }
    }
}

/// [`drive`] with its answer lane supplied, so a test can answer it by hand.
async fn drive_with_replies<S>(
    socket: &mut ClientSocket<S>,
    state: &Arc<TransportState>,
    peer: std::net::SocketAddr,
    settings: tokio::sync::watch::Receiver<Option<Arc<str>>>,
    sent_settings: Option<Arc<str>>,
    life: &mut ConnectionLife,
    lane: AnswerChannel,
) -> anyhow::Result<()>
where
    S: futures_util::Stream<Item = Result<Message, axum::Error>>
        + futures_util::Sink<Message, Error = axum::Error>
        + Unpin
        + Send,
{
    let AnswerChannel { reply, mut answers } = lane;
    // This connection's own number: the stamp that names which take is
    // this connection's, on the commands that start and stop one and on
    // the updates that come back. Minted where the connection starts, so the
    // teardown closes the take this connection started and no other, on the
    // reap path as well as this one.
    let me = life.me;
    let caller = Caller { id: me, peer };
    // The seats THIS connection is holding, which is not the same list as the
    // seats it watches: every session subscribe holds - a sessionless seat's
    // watch waits for its session (#1706) - and a release is counted per seat,
    // so giving back a hold this connection never took would spend one another
    // connection is still using.
    let mut holds = Holds::new(&state.surface);
    // None until the client's first SUBSCRIBE, which is what decides whether
    // this connection answers - not its first message, so a client whose first
    // word is a `more` or a command is not locked into observing. Registering
    // as answering before a client says so would count one that cannot show a
    // browser or terminal hand-off as able to answer it, and the card would be
    // handed to a page with nothing to draw it.
    let mut updates: Option<(mpsc::UnboundedReceiver<SeatUpdate>, bool)> = None;
    // The browser tab this connection is viewing (and the seat's tab rows it
    // follows) and the terminal it is attached to, each once the client asks.
    let mut viewers = Viewers::default();
    // The one subscribe read in flight off this loop, and the subscribes that
    // arrived behind it. **Every subscribe is served this way, not only a
    // review's**, and a subscribe is answered in the order it was asked,
    // because a client attributes a refusal to the oldest ask it still holds;
    // everything else - updates, commands, pings, a disconnect - keeps moving
    // while a read waits for its record.
    let mut reads = Reads {
        who: caller,
        one: None,
        waiting: std::collections::VecDeque::new(),
        reply,
        last_ask: 0,
        last_read: 0,
        in_flight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        tasks: Vec::new(),
    };

    run_connection(
        socket,
        state,
        &mut life.watching,
        &mut holds,
        &mut updates,
        &mut life.dictate,
        &mut viewers,
        AnswerLanes { reads: &mut reads, answers: &mut answers },
        SettingsPush { receiver: settings, sent: sent_settings },
        caller,
    )
    .await
}

/// Everything a connection leaves behind, undone on every way out of it: a
/// clean close, a failed read, and a connection the watchdog dropped.
///
/// **This runs outside the connection future on purpose.** A wedged
/// connection is dropped rather than returned from, and the straight-line
/// code after a future's last await is code a drop never reaches.
async fn finish(
    state: &Arc<TransportState>,
    life: &mut ConnectionLife,
    outcome: &anyhow::Result<()>,
) {
    let me = life.me;
    let ended = ending(outcome);
    let dictate = &mut life.dictate;
    let watching = &mut life.watching;
    // **A take still CAPTURING ends with its connection**: its audio feed
    // went away with the peer, so the take is DROPPED rather than submitted
    // and the seat is free for the next one. A SUBMITTED take is left alone:
    // its words are the seat's until they are sent, and the record re-hands
    // them to the page that comes back (#1360) - the close is a reload, a
    // phone that slept, a network blip, not a reader who left.
    for claim in &dictate.seats {
        if state.surface.dictate_close(&claim.seat, me) {
            tracing::debug!(
                target: "forge_server::transport",
                event_name = "dictate_capture_dropped",
                ending = ended,
                slot = %claim.seat.display(),
                "the connection that was streaming a take went away; the capture was dropped",
            );
        }
    }
    // And the seat's voice listener set: a client that drops without saying
    // goodbye is gone from it, or the count never falls and the last-listener
    // note never reaches the session.
    let released = state.surface.voice_release(me);
    if !released.is_empty() {
        tracing::debug!(
            target: "forge_server::transport",
            event_name = "voice_listener_released",
            ending = ended,
            seats = released.len(),
            "the connection that was listening went away; its seats drop it",
        );
    }
    // A recording this connection was feeding dies with it: dropping it is
    // the same answer as the page's cancel, and keeping it would leave a
    // recording no connection can stop.
    if dictate.read_aloud {
        let stopped = state
            .surface
            .dispatch(Command::DictateReadAloudStop { keep: false, initiator: Some(me) });
        tracing::debug!(
            target: "forge_server::transport",
            event_name = "read_aloud_recording_dropped",
            ending = ended,
            stopped = stopped.is_ok(),
            "the connection that was recording the read-aloud set went away",
        );
    }

    // Every way out of the loop runs this, a failed read included.
    // **A connection that goes away shows nothing, and the seats it was
    // merely subscribed to were never attached**: only the shown one is let
    // go here, or a subscriber's close would take a seat another connection
    // is still showing out of the set it watches.
    if watching.showing_attached
        && let Some(slot) = watching.showing.as_ref()
    {
        Live::lock(&state.live).detach(slot);
    }
    // **A viewer's count comes off however the connection ends.** A socket
    // error and a client closing both leave the profile's viewer set, and a
    // role the gone viewer held is released with it. **Last, and bounded**:
    // the host that wedged the connection is exactly the one that can wedge
    // its own detach, and it must not hold the seat's release behind it. A
    // detach that outlives the bound leaves a stale viewer on forge's own
    // profile, which is forge's problem, so it is a warning.
    if let Some(host) = state.browser_host.as_ref()
        && tokio::time::timeout(WRITE_BOUND, host.detach(me)).await.is_err()
    {
        // The seat is what a person would name: a stale viewer keeps a
        // profile warm, and the profile is the shown seat's.
        let slot = shown_seat(watching.showing.as_ref());
        tracing::warn!(
            target: "forge_server::transport",
            event_name = "browser_detach_stalled",
            client = me,
            ending = ended,
            slot = %slot,
            bound_seconds = WRITE_BOUND.as_secs(),
            "the host did not take the viewer's detach within the bound, so the profile keeps a \
             viewer that is gone",
        );
    }
    // Every hold this connection took goes back by the guard's own drop, one
    // release apiece - the same count the refusal and unsubscribe paths keep,
    // so a seat two viewers show is only let go once. It covers a panic on
    // the way here too, and it has already run by the time a reap reaches
    // this function: the guard lives in the connection future.
}

/// What this connection is streaming: the seats it has claimed takes for -
/// a start's seat is claimed as soon as its dispatch answers, so a refused
/// one keeps its entry, and a frame that follows a start always finds the
/// seat - and whether it is recording the read-aloud set. A dictation frame
/// carries no seat of its own - and the recording carries none at all - so
/// these are what address one.
#[derive(Default)]
struct Streaming {
    seats: Vec<Claim>,
    read_aloud: bool,
}

/// One seat's claim: the seat, and the generation of the take that holds it.
///
/// The generation is stamped by the take's own `DictateStarted` (the
/// dispatch answers before one can be known), and it is what tells THIS
/// take's end from an older one's - a stop leaves the take finishing while
/// the reader can start the next at once, so the stale end arrives after the
/// newer take has registered under the same seat (#1886).
struct Claim {
    seat: SessionSlot,
    generation: u64,
}

impl Streaming {
    /// Whether a frame from this connection has anything to land in.
    fn any(&self) -> bool {
        !self.seats.is_empty() || self.read_aloud
    }

    /// Claim a seat for a start that is on its way, generation unknown: the
    /// dispatch answers before one can be known, and the frame that follows
    /// the start must find the seat already here. **An existing claim is
    /// reset to unknown**: the newer take's `DictateStarted` has not arrived
    /// yet, and an end still in flight for the older one must not retire the
    /// claim the newer take is about to stamp.
    fn claim(&mut self, seat: &SessionSlot) {
        match self.seats.iter_mut().find(|claim| &claim.seat == seat) {
            Some(claim) => claim.generation = 0,
            None => self.seats.push(Claim { seat: seat.clone(), generation: 0 }),
        }
    }

    /// Stamp the claim with the generation its own `DictateStarted` carried.
    fn stamp(&mut self, seat: &SessionSlot, generation: u64) {
        if let Some(claim) = self.seats.iter_mut().find(|claim| &claim.seat == seat) {
            claim.generation = generation;
        }
    }

    /// Retire the claim an end names, and only that one: a refusal answers a
    /// start that never ran, and an older take's end must not strip the
    /// claim a newer take of the same seat registered under.
    fn retire(&mut self, seat: &SessionSlot, outcome: &DictateOutcome, generation: u64) {
        if matches!(outcome, DictateOutcome::Refused { .. }) {
            return;
        }
        self.seats.retain(|claim| &claim.seat != seat || claim.generation != generation);
    }
}

/// What a task off this loop asks it to send.
enum Answer {
    /// A reply-carrying command's answer, sent by the task that ran it.
    Reply(Box<ServerMessage>),
    /// The record, or the refusal, of a subscribe read served off the loop.
    Read(Box<ReadAnswer>),
    /// An answer to one of the client's id-less reads, held until every
    /// earlier such ask has been written.
    ///
    /// **The wire's order is the ask order** for everything a client asks
    /// without a reply id - a page, a diff, a file, a range, a call output's
    /// tail - because those answers carry no number to be matched by, and the
    /// protocol's own walk pins the delivery order (tests/protocol.rs). A
    /// read served from a task can finish in any order, so its answer parks
    /// in [`OrderedAnswers`] until every earlier ask's has crossed.
    Ordered { seq: u64, message: Box<ServerMessage> },
}

/// Answers to the client's id-less reads, released in ask order.
///
/// **The loop stays free while the order holds.** An answer that finished
/// early waits here, not on the connection's loop: the keepalive keeps
/// beating and the socket keeps being read, which is the whole point of
/// serving the reads from tasks.
struct OrderedAnswers {
    next: u64,
    held: std::collections::BTreeMap<u64, ServerMessage>,
    /// The measured size of each held answer that was measured.
    sizes: std::collections::BTreeMap<u64, usize>,
    /// The sum of [`OrderedAnswers::sizes`].
    bytes: usize,
    /// What those answers may weigh together; a test hands in a smaller
    /// budget than [`MAX_ORDERED_BYTES`].
    byte_cap: usize,
}

impl Default for OrderedAnswers {
    fn default() -> Self {
        Self {
            next: 0,
            held: std::collections::BTreeMap::new(),
            sizes: std::collections::BTreeMap::new(),
            bytes: 0,
            byte_cap: MAX_ORDERED_BYTES,
        }
    }
}

/// Which bound refused an answer the order queue could not hold.
#[derive(Clone, Copy)]
enum OrderedBound {
    /// [`MAX_ORDERED_ANSWERS`] answers are already waiting.
    Count,
    /// The held answers plus this one would pass the queue's byte budget
    /// ([`MAX_ORDERED_BYTES`] in production).
    Bytes,
}

/// The sentence fragment naming the bound that refused an ordered answer.
///
/// **The ending states its own cause**: a byte-budget refusal reported as the
/// count bound would send a reader after answers that were never held.
fn bound_sentence(bound: OrderedBound) -> String {
    match bound {
        OrderedBound::Count => format!("the {MAX_ORDERED_ANSWERS}-answer bound"),
        OrderedBound::Bytes => format!("the {MAX_ORDERED_BYTES}-byte bound"),
    }
}

impl OrderedAnswers {
    /// Hold one answer for its turn. `Err` when a bound refused it: the
    /// connection is ended rather than grown without bound, and the bound that
    /// ended it is named so the ending states its own cause.
    ///
    /// **The number the queue is waiting for is always taken**, even at the
    /// bound: it is the one that drains, and refusing it would end a
    /// connection that could have released everything behind it.
    ///
    /// **The depth is bounded twice**: by count, and by the encoded bytes
    /// every answer held behind the front weighs, so a missing front cannot
    /// park half a gigabyte of pages behind it. An in-order answer is taken
    /// at once and is not measured, so the extra encode happens exactly when
    /// answers are out of order - the case the budget exists for.
    fn push(&mut self, seq: u64, message: ServerMessage) -> Result<(), OrderedBound> {
        if seq != self.next && self.held.len() >= MAX_ORDERED_ANSWERS {
            return Err(OrderedBound::Count);
        }
        let measured = if seq == self.next {
            0
        } else {
            serde_json::to_vec(&message).map_or(usize::MAX, |bytes| bytes.len())
        };
        if seq != self.next && self.bytes.saturating_add(measured) > self.byte_cap {
            return Err(OrderedBound::Bytes);
        }
        if measured != 0 {
            self.bytes = self.bytes.saturating_add(measured);
            self.sizes.insert(seq, measured);
        }
        self.held.insert(seq, message);
        Ok(())
    }

    /// How many answers are held behind the front.
    fn held_len(&self) -> usize {
        self.held.len()
    }

    /// The next answer in ask order, when every ask before it has answered.
    fn take_ready(&mut self) -> Option<ServerMessage> {
        let message = self.held.remove(&self.next)?;
        if let Some(size) = self.sizes.remove(&self.next) {
            self.bytes = self.bytes.saturating_sub(size);
        }
        self.next += 1;
        Some(message)
    }
}

/// The connection's subscribe reads: the one in flight off the loop (every
/// subscribe, not only a review's), the asks that queued behind it, and the
/// channel its task answers on.
struct Reads {
    /// This connection as the log names it. A read that starts in its own
    /// task leaves a line naming the client and peer it belongs to, so a link
    /// that goes silent while the read is in flight is attributable from the
    /// live log rather than reconstructed from archives (row 16dc664b).
    who: Caller,
    one: Option<Reading>,
    /// The arrival instant rides with each queued ask, so the open it reports
    /// includes the wait it spent here.
    waiting: std::collections::VecDeque<Queued>,
    reply: mpsc::UnboundedSender<Answer>,
    /// The last id-less read this connection handed to a task. Minted on the
    /// loop, so it is the ask order [`OrderedAnswers`] releases by.
    last_ask: u64,
    /// The last subscribe read installed in [`Reads::one`]. **An answer names
    /// the read it belongs to**: a read the client released while its task had
    /// already answered leaves a stale answer in the lane, and applying that to
    /// whatever read is installed now would write the wrong subject's record
    /// and abort the real read.
    last_read: u64,
    /// The id-less reads in flight, shared with their tasks so the count comes
    /// back when one ends however it ends.
    in_flight: Arc<std::sync::atomic::AtomicUsize>,
    /// The tasks the id-less reads run in, kept so the connection's end
    /// aborts them: an answer nobody can receive is work left running for up
    /// to `READ_BOUND` after the socket is gone.
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Reads {
    fn drop(&mut self) {
        // **A connection's end ends its reads.** The order queue dies with
        // the loop, so a task still working could only send into a lane
        // nobody reads; its blocking work outlives the abort (a join future
        // is dropped, not its closure), but the task and its guard end here.
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Reads {
    /// The sequence number of one more id-less read, in ask order. The first
    /// ask is zero, so the order queue's own counter starts where it does.
    fn next_ask(&mut self) -> u64 {
        let ask = self.last_ask;
        self.last_ask += 1;
        ask
    }

    /// The identity of one more subscribe read, in the order they were
    /// installed.
    fn next_read(&mut self) -> u64 {
        let read = self.last_read;
        self.last_read += 1;
        read
    }
}

/// An ask waiting behind the connection's read.
///
/// **A withdrawn ask keeps its place in the queue.** The client pairs a
/// refusal with the oldest ask it still holds, so answering a withdrawn ask
/// the moment its subject is released would land that refusal on an older ask
/// that is still waiting - the seat the client is drawing.
enum Queued {
    Ask(Instant, ClientMessage),
    Withdrawn(Subject),
}

/// Frames held for a seat whose record is being read. The record is encoded
/// after them, so everything below its seq is discarded by the client and the
/// newest are the ones worth keeping; a read that never ends stays bounded.
const MAX_HELD_READ_FRAMES: usize = 1024;

/// Frames held behind one seat's in-flight settled-turn delta, bounded like
/// [`MAX_HELD_READ_FRAMES`]: the newest are the ones the client will not
/// discard by seq, so the oldest ringed updates are dropped when the queue
/// runs long, and the client repairs a gap from the seat's ring on its seq
/// check. **Unringed epoch frames are never dropped.**
const MAX_HELD_SETTLE_FRAMES: usize = MAX_HELD_READ_FRAMES;

/// The wire bytes one seat's pending queue may hold behind an in-flight
/// settled-turn delta before its oldest ringed updates are dropped.
///
/// The frame count alone bounds a queue of tiny updates, not a queue of large
/// `ChatAppended` rows; this adds the byte bound (8 MiB) while the frame count
/// stays [`MAX_HELD_SETTLE_FRAMES`]. An unringed epoch frame (a seal or a
/// release) is never chosen as a victim: losing one loses the client's epoch.
const MAX_HELD_SETTLE_BYTES: usize = 8 * 1024 * 1024;

/// Whether this update is unringed - a frame a client needs to keep its
/// epoch or wipe a seat - and so may never be evicted by a drop-oldest cap.
fn is_unringed_update(update: &SessionUpdate) -> bool {
    matches!(
        update,
        SessionUpdate::Connected { .. }
            | SessionUpdate::SessionReplaced { .. }
            | SessionUpdate::Releasing { .. }
    )
}

/// The variant's own name, for a drop record. The update's `Debug` prints
/// the discriminant first and its payloads do not, so the first token names
/// the variant without serialising a whole frame to read its `kind`.
fn update_variant(update: &SessionUpdate) -> String {
    let debug = format!("{update:?}");
    debug.split([' ', '{', '(']).next().unwrap_or("unknown").to_owned()
}

/// The JSON bytes an update would write, through a sink that keeps nothing.
fn update_json_bytes(update: &SessionUpdate) -> usize {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, update).map_or(0, |()| counter.0)
}

/// How long one settled-turn build may wait or run before its outcome is
/// abandoned.
///
/// The build's own waits are bounded (`CATCH_UP_WAIT` 250 ms plus `SEAL_WAIT`
/// 1 s), and the fold, serialisation and gzip run on the blocking pool, so
/// this leaves room for a loaded pool without letting a stuck build wedge the
/// seat's in-flight mark for the connection's life; the client keeps its
/// live frames and a later page or reconnect settles them.
const SETTLE_BUILD_BOUND: Duration = Duration::from_secs(10);

/// One subscribe read finished off the loop.
struct ReadAnswer {
    /// The read this answer belongs to: the one [`Reads::one`] installed.
    generation: u64,
    subject: Subject,
    seat: Option<SessionSlot>,
    peer: std::net::SocketAddr,
    /// When the subscribe that began this read was taken off the socket, and
    /// the slices between it and the read's start.
    open_at: Instant,
    /// The wait it spent queued behind an earlier read, if it was.
    queue_ms: f64,
    prelude_ms: f64,
    queued_ms: f64,
    hold_ms: f64,
    outcome: anyhow::Result<(serde_json::Value, OpenTimings)>,
}

/// One forwarded update as it crosses this connection, already transformed
/// for a client and stamped with the epoch of the seat's stream it came from.
struct PendingUpdate {
    seq: Option<u64>,
    update: Arc<SessionUpdate>,
    epoch: u64,
}

/// What an off-loop settled-turn build hands back to the connection loop.
struct SettleOutcome {
    seat: SessionSlot,
    seq: u64,
    epoch: u64,
    /// The encoded `SettledTurns` frame - the delta, or the explicit reread
    /// cue when the rows could not be built - built off the loop, or `None`
    /// when the turn end sends nothing.
    frame: Option<Message>,
}

/// The settled-turn deltas this connection is building or holding back.
struct Settles {
    /// This connection's caller id, so a deferred release can re-check which
    /// updates this connection still hears.
    me: u64,
    /// The newest stream epoch this connection has seen for each seat, read
    /// off the epoch stamped on the frames it forwarded. The fanout bumps it
    /// at a `Connected` or `SessionReplaced` seal's mint, so a frame carries
    /// its own epoch; the map is what lets a delta scheduled before an epoch
    /// change be refused when its outcome lands.
    epochs: Arc<std::sync::Mutex<HashMap<SessionSlot, u64>>>,
    /// Seats with a delta build in flight.
    in_flight: HashSet<SessionSlot>,
    /// Later forwarded updates for a seat, in arrival order, held until that
    /// seat's in-flight delta is on its way so they cannot overtake it. Bounded
    /// by [`MAX_HELD_SETTLE_FRAMES`] entries and [`MAX_HELD_SETTLE_BYTES`]
    /// wire bytes; unringed epoch frames are never dropped.
    pending: HashMap<SessionSlot, PendingUpdates>,
    /// Where the off-loop tasks answer.
    results: mpsc::UnboundedSender<SettleOutcome>,
}

/// Updates held behind one seat's in-flight settled-turn delta, bounded by
/// frame count and wire bytes.
#[derive(Default)]
struct PendingUpdates {
    frames: std::collections::VecDeque<(PendingUpdate, usize)>,
    bytes: usize,
    /// How many ringed frames were dropped to stay within the bounds; logged
    /// once when the queue drains or is released.
    capped: usize,
    /// The variant and seq of the newest frame dropped for the caps.
    capped_variant: Option<String>,
    capped_seq: Option<u64>,
}

impl PendingUpdates {
    /// Append one update, dropping the oldest ringed updates until both caps
    /// hold. Unringed epoch frames are never chosen as a victim.
    fn push(&mut self, item: PendingUpdate, bytes: usize) {
        self.frames.push_back((item, bytes));
        self.bytes = self.bytes.saturating_add(bytes);
        while self.frames.len() > MAX_HELD_SETTLE_FRAMES || self.bytes > MAX_HELD_SETTLE_BYTES {
            let Some(at) =
                self.frames.iter().position(|(held, _)| !is_unringed_update(&held.update))
            else {
                break;
            };
            let Some((dropped, dropped_bytes)) = self.frames.remove(at) else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(dropped_bytes);
            self.capped = self.capped.saturating_add(1);
            self.capped_variant = Some(update_variant(&dropped.update));
            self.capped_seq = dropped.seq.or(self.capped_seq);
        }
    }

    fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    fn len(&self) -> usize {
        self.frames.len()
    }

    /// Emit the one warning the queue's cap overflow earns when it drains or
    /// is released, naming the dropped count and the newest dropped frame.
    fn log_capped(&self, slot: &SessionSlot) {
        if self.capped == 0 {
            return;
        }
        let seq = self.capped_seq.unwrap_or_default();
        tracing::warn!(
            event_name = "settled_turns_pending_capped",
            slot = %slot.display(),
            dropped = self.capped,
            cap = MAX_HELD_SETTLE_FRAMES,
            byte_cap = MAX_HELD_SETTLE_BYTES,
            variant = %self.capped_variant.as_deref().unwrap_or("unknown"),
            seq,
            "updates held behind an in-flight settled-turn delta were dropped to keep the \
             pending queue's bounds; the client repairs the gap from the seat's ring",
        );
    }

    fn into_frames(self) -> std::collections::VecDeque<PendingUpdate> {
        self.frames.into_iter().map(|(item, _)| item).collect()
    }
}

impl Settles {
    fn new(results: mpsc::UnboundedSender<SettleOutcome>, me: u64) -> Self {
        Self {
            me,
            epochs: Arc::new(std::sync::Mutex::new(HashMap::new())),
            in_flight: HashSet::new(),
            pending: HashMap::new(),
            results,
        }
    }
}

/// The subscribe read this connection is waiting on, and what arrived for it
/// while it ran.
///
/// **A read off the loop cannot let its seat's updates overtake its record.**
/// The record is encoded while those frames are already in flight, so they are
/// held here and handed on after the snapshot: a frame is never drawn over a
/// page that has not arrived. The seq each carries is what tells the client
/// which the snapshot already covers.
struct Reading {
    /// The identity its answer will carry; only an answer naming this reading
    /// may seed it.
    generation: u64,
    subject: Subject,
    frames: Vec<PendingUpdate>,
    /// Deltas that finished while this session read was in flight, deferred so
    /// the snapshot crosses first. They cross after the snapshot and before
    /// the replayed `read.frames`: their trigger turn-end update crossed
    /// before the read began, while a turn end captured in `read.frames`
    /// starts its settle during the replay.
    deferred: Vec<SettleOutcome>,
    /// Held for its drop: dropping the reading aborts the task, which is what
    /// a release and the end of the connection both do.
    _task: AbortOnDrop,
}

/// Answers the loop if the read task ends without doing so. A panic in the
/// encode must not leave the connection waiting on a record nobody owes: no
/// answer leaves the read in flight for the connection's life, and every later
/// subscribe queues behind it in silence.
struct ReadAnswerGuard {
    reply: mpsc::UnboundedSender<Answer>,
    generation: u64,
    subject: Subject,
    seat: Option<SessionSlot>,
    peer: std::net::SocketAddr,
    open_at: Instant,
    queue_ms: f64,
    prelude_ms: f64,
    queued_ms: f64,
    hold_ms: f64,
    answered: bool,
}

impl ReadAnswerGuard {
    fn answer(&mut self, outcome: anyhow::Result<(serde_json::Value, OpenTimings)>) {
        self.answered = true;
        let _ = self.reply.send(Answer::Read(Box::new(ReadAnswer {
            generation: self.generation,
            subject: self.subject.clone(),
            seat: self.seat.clone(),
            peer: self.peer,
            open_at: self.open_at,
            queue_ms: self.queue_ms,
            prelude_ms: self.prelude_ms,
            queued_ms: self.queued_ms,
            hold_ms: self.hold_ms,
            outcome,
        })));
    }
}

impl Drop for ReadAnswerGuard {
    fn drop(&mut self) {
        // A cancellation is the release's own answer, or the connection's end:
        // only a panic needs one from here.
        if self.answered || !std::thread::panicking() {
            return;
        }
        self.answer(Err(anyhow::anyhow!("the read ended without an answer")));
    }
}

/// A task that is aborted when its handle drops, so a read nobody will answer
/// does not outlive the subscription or the socket that asked for it.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Spawn a subscribe read off the connection's loop, with its answer guard armed
/// INSIDE the task: an encode that panics must still answer the loop, or its
/// read stays in flight for the connection's life and every later subscribe
/// queues behind it in silence.
fn spawn_read(
    mut answer: ReadAnswerGuard,
    encode: impl std::future::Future<Output = anyhow::Result<(serde_json::Value, OpenTimings)>>
    + Send
    + 'static,
) -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async move {
        // **The lane has the same bound as an id-less read.** This cut is what
        // moved every subscribe here, and without a bound a read that never
        // returns would hold the lane and every subscribe behind it in
        // silence while the keepalive kept the wedge watchdog satisfied. The
        // refusal clears the read, gives its hold back and the drain serves
        // the queue (finish_read's Err arm).
        let subject = subject_label(&answer.subject);
        let outcome = if let Ok(outcome) = tokio::time::timeout(READ_BOUND, encode).await {
            outcome
        } else {
            tracing::warn!(
                target: "forge_server::transport",
                event_name = "record_read_unfinished",
                subject = %subject,
                family = "subscribe",
                bound_seconds = READ_BOUND.as_secs(),
                "a client's subscribe read did not finish inside its bound, so it is \
                 answered as a refusal",
            );
            Err(anyhow::anyhow!(
                "the record read did not finish inside its bound; asking again may serve it"
            ))
        };
        answer.answer(outcome);
    }))
}

/// The most id-less reads one connection may have in flight at once.
///
/// **A share of the connection's own reads, not a queue**: a page asks one at
/// a time, so a client past this has a bug or is retry-storming, and a
/// refusal in the ask's own words is an answer it can act on. The refusal
/// rides the ask's number, so the wire order still holds.
const MAX_IN_FLIGHT_READS: usize = 64;

/// The most subscribes one connection may queue behind the read in flight.
///
/// **A client this far behind is not making progress**: the read is bounded,
/// and a reconnect re-asks what the page still needs, where growing the queue
/// without bound would let a retry storm spend memory behind one slow read.
const MAX_WAITING_SUBSCRIBES: usize = 64;

/// The most id-less answers the wire order may hold while a missing number has
/// not answered.
///
/// **A client this far behind is not making progress**: its reconnect re-asks
/// what it still needs, where growing the map without bound would let one
/// stuck number spend memory on every poll for the connection's life.
const MAX_ORDERED_ANSWERS: usize = 1024;

/// How many bytes the answers waiting for a missing number may weigh.
///
/// **The count bound alone does not bound memory**: 1024 answers of a More
/// page's 512 KB cap is half a gigabyte. Every answer held behind the front
/// is measured against this budget; an in-order one is taken at once and is
/// not measured, so the common path never encodes an answer twice.
const MAX_ORDERED_BYTES: usize = 64 * 1024 * 1024;

/// The bound one id-less read may take before it answers as unfinished.
///
/// **The reconnect used to be the recovery.** A read awaited on the loop froze
/// its writes, and the wedge watchdog ended the connection at [`WEDGE_DEAD`],
/// which the client survives by dialling again. Served from a task, a read
/// that never returns would hold its place in the wire order for the
/// connection's life while the keepalive kept the watchdog satisfied; the
/// same bound answers it in the ask's own words instead. Far above the
/// slowest legitimate read measured (a cold open's catch-up waited 104 s
/// behind eviction on a loaded box).
const READ_BOUND: Duration = WEDGE_DEAD;

/// One id-less read counted while it runs, given back when it ends.
struct Counted(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Why an id-less read did not answer, as its family's own words state it.
///
/// **The two read differently on purpose**: a read the connection had no
/// room to start says so, where a read that ran and did not finish names the
/// wait - a client acts differently on each.
#[derive(Clone, Copy)]
enum ReadUnanswered {
    /// The connection already had its share of reads in flight; nothing ran.
    Busy,
    /// The read ran and did not finish inside its bound, or its task died.
    Unfinished,
}

/// The line a read leaves as it starts in its own task.
///
/// **The loop is the connection's liveness**, so a read that starts off-loop
/// names the connection, the seat and the family it belongs to: a link that
/// goes silent while one is in flight is then attributable from the live log
/// rather than reconstructed from archives (row 16dc664b). Debug, not info:
/// a read starting is information about one session's work, not a claim
/// about forge's health.
fn read_started(who: Caller, slot: Option<&SessionSlot>, family: &str) {
    let slot = slot.map_or_else(|| "<none>".to_owned(), SessionSlot::display);
    tracing::debug!(
        target: "forge_server::transport",
        event_name = "record_read_started",
        client = who.id,
        peer = %who.peer,
        slot = %slot,
        family,
        "a client's read started in a task, so the loop keeps reading the socket and answering \
         the keepalive",
    );
}

impl Reads {
    /// Serve one of the client's own id-less reads from a task, so the loop
    /// keeps reading the socket and beating its keepalive while the core
    /// works.
    ///
    /// **The loop is the connection's liveness.** It is the only code that
    /// enqueues the keepalive's ping and a probe's pong, so anything it awaits
    /// directly is silence on the wire: a core read that joins a blocking task
    /// (a tool call's output tail, a transcript page) measured 25.7 s on a
    /// loaded box on 2026-12-09, and the peer - whose own liveness is 15 s
    /// quiet plus a 10 s unanswered probe - reaped a healthy connection (row
    /// a40b8164). The answer rides [`Answer::Ordered`] under the ask's own
    /// number, so the wire's delivery order stays the ask order however the
    /// tasks interleave.
    ///
    /// **A read that cannot start, dies, or outlives its bound still
    /// answers**, in the answer its family builds for the cause: an
    /// unanswered number would hold every later answer in ask order behind
    /// it.
    fn serve(
        &mut self,
        seq: u64,
        seat: Option<SessionSlot>,
        family: &'static str,
        unanswered: impl Fn(ReadUnanswered) -> ServerMessage + Send + 'static,
        work: impl std::future::Future<Output = ServerMessage> + Send + 'static,
    ) {
        // **A finished read gives its handle back**: the list only holds what
        // can still run, so a connection open for days does not remember
        // every poll it ever served.
        self.tasks.retain(|task| !task.is_finished());
        let in_flight = self.in_flight.load(std::sync::atomic::Ordering::Relaxed);
        if in_flight >= MAX_IN_FLIGHT_READS {
            // **The refusal rides the ask's own number**, so the order holds,
            // and it says what happened: nothing ran. The line is debug - a
            // cap hit can be a client's own cadence rather than forge's
            // health - and it names the family a reader acts on.
            let slot = seat.as_ref().map_or_else(|| "<none>".to_owned(), SessionSlot::display);
            tracing::debug!(
                target: "forge_server::transport",
                event_name = "record_read_refused",
                slot = %slot,
                family,
                in_flight,
                cap = MAX_IN_FLIGHT_READS,
                "a client's read was refused because the connection already had its share in \
                 flight",
            );
            let message = unanswered(ReadUnanswered::Busy);
            let _ = self.reply.send(Answer::Ordered { seq, message: Box::new(message) });
            return;
        }
        self.in_flight.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // The read really starts here; a cap refusal above never reaches it.
        read_started(self.who, seat.as_ref(), family);
        let reply = self.reply.clone();
        let in_flight = Arc::clone(&self.in_flight);
        let task = tokio::spawn(async move {
            let _counted = Counted(in_flight);
            // **Armed inside the task**, so a read that panics still answers.
            let mut answer =
                AnswerOnce { reply, seq, unanswered: Some(Box::new(unanswered)), answered: false };
            if let Ok(message) = tokio::time::timeout(READ_BOUND, work).await {
                answer.send(message);
            } else {
                // **A read past its bound is forge's own problem**, and the
                // line names the seat and the family a reader acts on. The
                // answer itself is the family's, in its own words.
                let slot = seat.as_ref().map_or_else(|| "<none>".to_owned(), SessionSlot::display);
                tracing::warn!(
                    target: "forge_server::transport",
                    event_name = "record_read_unfinished",
                    slot = %slot,
                    family,
                    bound_seconds = READ_BOUND.as_secs(),
                    "a client's record read did not finish inside its bound, so it is answered \
                     as unfinished",
                );
                answer.unfinished();
            }
        });
        self.tasks.push(task);
    }
}

/// One id-less read's answer, answered exactly once however its task ends.
struct AnswerOnce {
    reply: mpsc::UnboundedSender<Answer>,
    seq: u64,
    /// The family's answer when the read cannot produce one: a shape that
    /// names the seat, key or path the ask named, in that family's words.
    unanswered: Option<Box<dyn FnOnce(ReadUnanswered) -> ServerMessage + Send>>,
    answered: bool,
}

impl AnswerOnce {
    fn send(&mut self, message: ServerMessage) {
        self.answered = true;
        // A send that fails is a connection that ended first; its own
        // teardown owns the ending, so there is nothing to say here.
        let _ = self.reply.send(Answer::Ordered { seq: self.seq, message: Box::new(message) });
    }

    /// The family's answer for a read that could not finish, once.
    fn unfinished(&mut self) {
        if let Some(unanswered) = self.unanswered.take() {
            self.send(unanswered(ReadUnanswered::Unfinished));
        }
    }
}

impl Drop for AnswerOnce {
    fn drop(&mut self) {
        // A cancellation is the connection's end, which drops the order
        // queue with it; only a panic needs an answer from here.
        if self.answered || !std::thread::panicking() {
            return;
        }
        // A panic is forge's own bug (the panic hook makes the record), not a
        // silence: the client is answered in its own ask's words so the
        // numbers behind it are not held behind one that will never come.
        self.unfinished();
    }
}

/// The connection's own loop, so that every way out of it runs the detach
/// above rather than only the clean one.
/// The connection's answer lanes, bundled so the loop's signature carries
/// them as one piece of state rather than two.
struct AnswerLanes<'a> {
    reads: &'a mut Reads,
    answers: &'a mut mpsc::UnboundedReceiver<Answer>,
}

/// The forwarding state a client message may touch while it is handled: the
/// held update batch, a seal's tracked flush, and the settled-turn deltas.
struct ForwardLane<'a> {
    held: &'a mut Batch,
    seal_pending: &'a mut Option<oneshot::Receiver<()>>,
    settles: &'a mut Settles,
}

/// The settings push this connection follows: the watch it hears and the
/// frame its greeting already wrote.
struct SettingsPush {
    receiver: tokio::sync::watch::Receiver<Option<Arc<str>>>,
    sent: Option<Arc<str>>,
}

async fn run_connection<S>(
    socket: &mut ClientSocket<S>,
    state: &Arc<TransportState>,
    watching: &mut Watching,
    holds: &mut Holds<'_>,
    updates: &mut Option<(mpsc::UnboundedReceiver<SeatUpdate>, bool)>,
    dictate: &mut Streaming,
    viewers: &mut Viewers,
    lanes: AnswerLanes<'_>,
    settings_push: SettingsPush,
    caller: Caller,
) -> anyhow::Result<()>
where
    S: futures_util::Stream<Item = Result<Message, axum::Error>>
        + futures_util::Sink<Message, Error = axum::Error>
        + Unpin
        + Send,
{
    let AnswerLanes { reads, answers } = lanes;
    let SettingsPush { receiver: settings, sent: sent_settings } = settings_push;
    let me = caller.id;
    let mut held = Batch::default();
    // The client's id-less answers, released in the order their asks were
    // read however the tasks serving them interleave.
    let mut ordered = OrderedAnswers::default();
    // The tracked flush that marks a seal's write, while it is still owed;
    // see the update branch for why a take waits on it.
    let mut seal_pending: Option<oneshot::Receiver<()>> = None;
    // The settled-turn deltas building off this loop and the updates held
    // behind them.
    let (settle_results, mut settle_outcomes) = mpsc::unbounded_channel::<SettleOutcome>();
    let mut settles = Settles::new(settle_results, me);
    let mut settings = settings;
    let mut settings_open = true;
    // The frame the greeting sent, so a watch version that has not moved
    // past it is not written twice.
    let mut last_settings = sent_settings;
    // The served-record bound every frame to a client takes (#2374), read once
    // rather than per frame.
    let cap = state.surface.tool_record_cap_bytes();
    // **The peer proves it is there by answering.** Without this a connection
    // whose peer went away without closing reads nothing for ever, and the
    // viewer it holds sits with it. The first tick is consumed because an
    // interval fires at once.
    let beat_every = state.heartbeat.every;
    let beat_dead = state.heartbeat.dead;
    let mut beat = tokio::time::interval(beat_every);
    beat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    beat.tick().await;
    let keepalive = Keepalive::default();
    // Set when the keepalive reaped the peer, so the ending says so rather
    // than reading as a clean close.
    let mut vanished = false;
    // Pings the read half has queued and is waiting on. A ping's deadline is
    // stamped when the writer reports it written, so the read half can keep
    // serving inbound frames while a bulk write holds the ping in the queue.
    let mut pings: FuturesUnordered<oneshot::Receiver<()>> = FuturesUnordered::new();
    // The generation the queued ping was queued under: a frame that lands
    // before its completion is the answer, and the completion must not stamp
    // a deadline over it.
    let mut ping_generation: Option<u64> = None;
    loop {
        let due = held.due();
        let patches_due = watching.patches_due;
        tokio::select! {
            // **A queued answer is read before the beat decides.** A pong can
            // sit unread while this task is busy in a write, and by the time
            // both branches are ready the outstanding ping may already look
            // expired; without the bias the tick could win that race and reap
            // a peer that answered. Reads first, always.
            biased;
            msg = socket.next() => {
                let Some(msg) = msg else { break };   // the client went away
                let msg = msg?;
                keepalive.heard();
                // What the core has already said goes out first: an answer is
                // composed after it, and a snapshot overtaking an update the
                // core emitted before it would land older news on newer.
                batch::flush(socket, held.take()).await?;
                let arrival = Arrival { caller, at: Instant::now() };
                handle_client(
                    socket,
                    state,
                    watching,
                    holds,
                    updates,
                    dictate,
                    viewers,
                    reads,
                    ForwardLane { held: &mut held, seal_pending: &mut seal_pending, settles: &mut settles },
                    arrival,
                    msg,
                )
                .await?;
                // **An ask that queued behind a read is served as soon as no
                // read holds the way.** A release ends its read here, and
                // without this drain the asks behind it would wait for a
                // record nobody owes.
                while reads.one.is_none() {
                    let Some(next) = reads.waiting.pop_front() else { break };
                    match next {
                        Queued::Ask(at, message) => {
                            handle_message(
                                socket,
                                state,
                                watching,
                                holds,
                                updates,
                                dictate,
                                viewers,
                                reads,
                                ForwardLane { held: &mut held, seal_pending: &mut seal_pending, settles: &mut settles },
                                Arrival { caller, at },
                                message,
                            )
                            .await?;
                        }
                        // Its turn at last: every ask ahead of it is answered,
                        // so this refusal lands on the ask it was made for.
                        Queued::Withdrawn(what) => {
                            send(socket, released_subscribe(&what))?;
                        }
                    }
                }
            }
            // **An answer sent by a task this loop did not wait for.** A
            // reply-carrying command's, or a subscribe's record when that read
            // ran off the loop; the core's news goes out first, as every send
            // here keeps.
            answer = answers.recv() => {
                let Some(answer) = answer else { break };
                batch::flush(socket, held.take()).await?;
                match answer {
                    Answer::Reply(message) => send(socket, *message)?,
                    // **An id-less answer waits its turn in ask order.** The
                    // task may have finished before an earlier ask's; the
                    // queue is what keeps the wire's delivery order the ask
                    // order, and it holds here rather than on the loop.
                    Answer::Ordered { seq, message } => {
                        if let Err(bound) = ordered.push(seq, *message) {
                            anyhow::bail!(
                                "the order queue refused an id-less answer ({}; {} held); the \
                                 connection is ended rather than grown without bound",
                                bound_sentence(bound),
                                ordered.held_len(),
                            );
                        }
                        while let Some(message) = ordered.take_ready() {
                            send(socket, message)?;
                        }
                    }
                    Answer::Read(read) => {
                        finish_read(
                            socket,
                            state,
                            watching,
                            holds,
                            &mut reads.one,
                            &mut held,
                            &mut seal_pending,
                            &mut settles,
                            *read,
                        )
                        .await?;
                        // **And the asks that queued behind it**, in the order
                        // they were asked: one may start the next read.
                        while reads.one.is_none() {
                            let Some(next) = reads.waiting.pop_front() else { break };
                            match next {
                                Queued::Ask(at, message) => {
                                    handle_message(
                                        socket,
                                        state,
                                        watching,
                                        holds,
                                        updates,
                                        dictate,
                                        viewers,
                                        reads,
                                        ForwardLane { held: &mut held, seal_pending: &mut seal_pending, settles: &mut settles },
                                        Arrival { caller, at },
                                        message,
                                    )
                                    .await?;
                                }
                                Queued::Withdrawn(what) => {
                                    send(socket, released_subscribe(&what))?;
                                }
                            }
                        }
                    }
                }
            }
            // **A settings push is server-wide.** The document is encoded
            // once and the same frame reaches every connection, so this
            // branch writes bytes rather than building the frame. It flushes
            // held frames first, like every out-of-band send here, so a
            // settings value cannot overtake the updates that preceded it.
            settings_changed = settings.changed(), if settings_open => {
                if settings_changed.is_err() {
                    settings_open = false;
                } else {
                    let current = settings.borrow_and_update().clone();
                    if current != last_settings {
                        batch::flush(socket, held.take()).await?;
                        if let Some(text) = &current {
                            send_text(socket, text)?;
                        }
                        last_settings = current;
                        // **A config reload moves records and announces no
                        // update.** The roster, the dictation switch and the
                        // plugin checks all come off the loaded document, and
                        // the core emits no `SessionUpdate` for a reload - so
                        // without this a project added in `forge.toml` would
                        // reach no subscriber until its next cold read, which
                        // no longer exists. The diff drops the ones the reload
                        // did not move.
                        let now = Instant::now();
                        for subject in [
                            Subject::Home,
                            Subject::DictateModels,
                            Subject::Extensions,
                        ] {
                            watching.mark_dirty(subject, now);
                        }
                        // **The board's subjects are per project**, so a
                        // reload cannot name one: every board this connection
                        // watches is re-diffed, because the roster and the
                        // project's identity come off the reloaded document.
                        // A first read still in flight is not in `subjects`
                        // yet, and only this mark can cover it.
                        let boards: Vec<Subject> = watching
                            .subjects
                            .iter()
                            .chain(watching.reading.iter())
                            .filter(|subject| matches!(subject, Subject::Board { .. }))
                            .cloned()
                            .collect();
                        for subject in boards {
                            watching.mark_dirty(subject, now);
                        }
                    }
                }
            }
            // Deliberately NOT `Some(update) = updates.recv()`. A pattern that stops matching
            // DISABLES its branch in `select!` rather than ending the loop, so a closed channel
            // would silently stop delivering while the socket stayed open.
            heard = next_update(updates) => {
                let Some(frame) = heard else { break };
                let frame_epoch = frame.epoch;
                let update = frame.update;
                // **A landing is written where its mark is taken.** The
                // composer is otherwise folded by `fold_the_stream` on its
                // own task, and a take frame is never numbered on the seat's
                // counter for the seat's watermark to order that write
                // against this mark: a lagging fold would spend the mark on
                // an empty diff and a reconnected page would never hear of
                // the words. The write is idempotent - the fold applies the
                // same landing again.
                //
                // **A send's spend is the fold's alone.** A connection that
                // wrote it here would decide with the fold's current
                // watermark rather than the frame's own position, and a
                // connection lagging behind the fold could spend a landing
                // newer than the send it is applying; the mark taken for the
                // send lets the coalesced re-read carry the clear once the
                // fold has applied it.
                if matches!(
                    &*update,
                    SessionUpdate::DictateEnded {
                        outcome: DictateOutcome::Landed { .. },
                        ..
                    }
                ) {
                    crate::live::Live::lock(&state.live).landed(&update);
                }
                // **Which watched records this frame can have moved**, marked
                // before the frame is consumed by the write path below. A
                // frame nothing watches marks nothing.
                mark_patches(&state.surface, watching, &update, Instant::now());
                // A take of this connection's that ends takes its seat back
                // out: with the take gone, the seat has no stream a frame
                // could belong to. Only the claim that take NAMES is retired
                // - a refusal answers a start that never ran, and a stale
                // end must not strip the seat a newer take registered under
                // (#1880, #1886); the generation comes from the take's own
                // `DictateStarted`, read just below. Read before the watch
                // gate, because the list is the connection's own bookkeeping
                // rather than something a subscriber hears.
                if let SessionUpdate::DictateStarted {
                    key,
                    generation,
                    initiator: Some(id),
                    ..
                } = &*update
                    && *id == me
                {
                    dictate.stamp(key, *generation);
                }
                if let SessionUpdate::DictateEnded {
                    key,
                    initiator: Some(id),
                    outcome,
                    generation,
                    ..
                } = &*update
                    && *id == me
                {
                    dictate.retire(key, outcome, *generation);
                }
                // **A seat whose record is being read off this loop has its
                // frames held, not lost.** The record is encoded while these
                // are already in flight; handing the seat's copy on after the
                // snapshot keeps a frame from drawing over a page that has not
                // arrived, and each carries the seq that says whether the
                // snapshot already covers it. **An update for a session read's
                // own seat does not also cross live**: it would otherwise
                // precede the snapshot it is already held behind, and a
                // re-subscribe would replay it twice. Frames covered by another
                // subscription (such as Home's fleet row) still reach it in
                // the replay behind the snapshot, while a read of a non-session
                // subject keeps the live path for the other subscriptions.
                // **A rotation reaches only a claim the store still holds.**
                // Re-checked at delivery: rotation is rare, so the store read
                // is off the hot path, and a revocation holds even when the
                // enrolment-change frame has not reached this loop.
                let epoch = note_update_epoch(&mut settles, &update, frame_epoch);
                let rotation_visible = !matches!(&*update, SessionUpdate::VaultRotated { .. })
                    || rotation_reaches(state, watching);
                let held_for_read = reads.one.as_ref().is_some_and(|read| {
                    vault_rotated_visible(&update, rotation_visible)
                        && ours_to_hear(&update, me)
                        && read.subject.covers(&update)
                });
                let reading_session = held_for_read
                    && reads
                        .one
                        .as_ref()
                        .is_some_and(|read| matches!(read.subject, Subject::Session(_)));
                let mut client_update: Option<Arc<SessionUpdate>> = None;
                if held_for_read
                    && let Some(read) = reads.one.as_mut()
                {
                    let client = Arc::new(for_a_client((*update).clone(), cap));
                    // The newest are the ones the client will not discard by
                    // seq, so the oldest ringed frames go first when a read
                    // runs long. **An unringed epoch frame is never evicted**:
                    // losing it loses the client's epoch.
                    if read.frames.len() >= MAX_HELD_READ_FRAMES
                        && let Some(at) = read
                            .frames
                            .iter()
                            .position(|held| !is_unringed_update(&held.update))
                    {
                        let dropped = read.frames.remove(at);
                        let subject = match &read.subject {
                            Subject::Session(slot) => slot.display().clone(),
                            other => format!("{other:?}"),
                        };
                        tracing::debug!(
                            event_name = "read_held_frame_dropped",
                            subject = %subject,
                            variant = %update_variant(&dropped.update),
                            seq = dropped.seq.unwrap_or_default(),
                            cap = MAX_HELD_READ_FRAMES,
                            "a frame held behind a subscribe read was dropped to keep the \
                             read's buffer bounded",
                        );
                    }
                    read.frames.push(PendingUpdate {
                        seq: frame.seq,
                        update: Arc::clone(&client),
                        epoch,
                    });
                    client_update = Some(client);
                }
                // The fold is the transport's, not this connection's: it runs
                // once for the whole socket in `transport::fold_the_stream`.
                // **A rotation this connection may not hear reaches nobody on
                // it.** The frame carries the token, so the drop is news at
                // debug: a device that never claimed, or whose claim the store
                // no longer holds, falls back to its password. **The line is
                // per connection**, so it says what THIS one did and names it.
                if matches!(&*update, SessionUpdate::VaultRotated { .. })
                    && !rotation_visible
                {
                    tracing::debug!(
                        event_name = "vault_rotation_unclaimed",
                        connection = me,
                        "this connection has not claimed"
                    );
                }
                if forwards(&update, &watching.subjects, me, rotation_visible)
                    && !reading_session
                {
                    let client = match client_update {
                        Some(client) => client,
                        None => Arc::new(for_a_client(Arc::unwrap_or_clone(update), cap)),
                    };
                    pump_update(
                        socket,
                        state,
                        watching,
                        &mut held,
                        &mut seal_pending,
                        &mut settles,
                        PendingUpdate { seq: frame.seq, update: client, epoch },
                    )
                    .await?;
                }
            }
            // **A turn-end delta built off the loop.** It crosses now, after
            // its turn-end update and before any later update for the same
            // seat. The update branch above has priority over this one in the
            // biased select, so a queued seal (a `SessionReplaced` or
            // `Connected` opening a new epoch) is processed before an old
            // epoch's outcome can be written. While a session read is in
            // flight for that same seat the outcome waits for the snapshot,
            // which crosses first; every other seat's delta lands as it
            // arrives.
            outcome = settle_outcomes.recv() => {
                let Some(outcome) = outcome else { continue };
                let deferred = reads.one.as_ref().is_some_and(|read| {
                    matches!(&read.subject, Subject::Session(seat) if seat == &outcome.seat)
                });
                if deferred {
                    if let Some(read) = reads.one.as_mut() {
                        tracing::debug!(
                            event_name = "settled_turns_deferred",
                            slot = %outcome.seat.display(),
                            seq = outcome.seq,
                            "a settled-turn delta finished while a session read was in flight; it \
                             waits for the snapshot",
                        );
                        read.deferred.push(outcome);
                    }
                } else {
                    deliver_settle_outcome(
                        socket,
                        state,
                        watching,
                        &mut held,
                        &mut seal_pending,
                        &mut settles,
                        outcome,
                    )
                    .await?;
                }
            }
            // **The viewed profile's frames and state, raced as one future**
            // because `select!` wants one borrow of the viewer.
            event = next_view_event(&mut viewers.browser.viewing) => {
                // What the core already said goes out first, the same rule
                // every send here keeps.
                batch::flush(socket, held.take()).await?;
                match event {
                    ViewEvent::Frame(frame) => {
                        // **The transport owns how a frame reaches the
                        // person**: the connection hands it over and never
                        // formats one itself.
                        let mut transport = super::frame::SocketFrames { socket: &mut *socket };
                        transport.deliver(&frame).await?;
                    }
                    ViewEvent::State(state) => {
                        let Some(viewing) = viewers.browser.viewing.as_ref() else { continue };
                        send(
                            socket,
                            ServerMessage::BrowserView {
                                id: viewing.id,
                                profile: viewing.key.clone(),
                                tab: viewing.tab,
                                controller: state.controller,
                                viewers: state.viewers,
                                viewer: me,
                                editable: state.editable,
                            },
                        )?;
                    }
                    // **The page navigated on its own**: a link click or a
                    // fragment moves the bar's arrows, and nobody asked.
                    ViewEvent::Nav(nav) => {
                        let Some(viewing) = viewers.browser.viewing.as_ref() else { continue };
                        send(
                            socket,
                            ServerMessage::BrowserNavState {
                                id: viewing.id,
                                tab: viewing.tab,
                                can_back: nav.can_back,
                                can_forward: nav.can_forward,
                            },
                        )?;
                    }
                    // **A page's file chooser goes to the person driving it.**
                    // The shell opens its picker and answers with the bytes;
                    // a watcher that is not the controller is not asked.
                    // **The ask is the profile's, so every viewer's
                    // connection sees it; only the controller answers it.**
                    // A watcher that answered with no files would cancel the
                    // very dialog the controller is showing - the picker
                    // opened for one client and died because another one was
                    // watching. A chooser with no controller at all is the
                    // one case that is cancelled here, once: nothing can
                    // answer it.
                    ViewEvent::File(ask) => {
                        let Some(viewing) = viewers.browser.viewing.as_ref() else { continue };
                        // **A chooser belongs to its tab's viewer.** A viewer
                        // watching another tab is never asked to pick for it.
                        if ask.tab != viewing.tab {
                            continue;
                        }
                        let controller = viewing.view.borrow().controller;
                        if controller.is_some_and(|holder| holder != me) {
                            continue;
                        }
                        if controller.is_none() {
                            // A slightly older ask may already have been
                            // cancelled by another viewer's connection; only
                            // the one still outstanding is cancelled.
                            if viewing.files.borrow().is_some()
                                && let Some(host) = state.browser_host.as_ref()
                                && let Err(why) = host
                                    .answer_files(&viewing.key, viewing.tab, ask.id, Vec::new())
                                    .await
                            {
                                tracing::warn!(
                                    "a file chooser could not be cancelled without a controller \
                                     (event_name browser_file_cancel_failed, profile {}, id {}): \
                                     {why}",
                                    viewing.key,
                                    ask.id,
                                );
                            }
                            continue;
                        }
                        send(
                            socket,
                            ServerMessage::BrowserFileDialog {
                                id: ask.id,
                                tab: ask.tab,
                                multiple: ask.multiple,
                            },
                        )?;
                    }
                    // **A finished download goes to the person driving.** A
                    // watcher's connection receives the broadcast and drops
                    // it; the save door is the controller's.
                    ViewEvent::Download { download, dropped, lost } => {
                        let Some(viewing) = viewers.browser.viewing.as_ref() else { continue };
                        // **A save is the tab's too**: a controller watching
                        // another tab is not offered this file. A notice
                        // that names no tab is the profile's, and it is this
                        // viewer's to read.
                        if download.tab.is_some_and(|tab| tab != viewing.tab) {
                            continue;
                        }
                        if viewing.view.borrow().controller != Some(me) {
                            continue;
                        }
                        let data = download.error.is_none().then(|| {
                            base64::engine::general_purpose::STANDARD.encode(&download.bytes)
                        });
                        send(
                            socket,
                            ServerMessage::BrowserDownload {
                                tab: download.tab,
                                name: download.name,
                                data,
                                error: download.error,
                                dropped,
                                lost,
                            },
                        )?;
                    }
                    // **The page's own sound goes to the person driving.**
                    // Only the controller hears; a watcher's connection drops
                    // the packet rather than playing another person's page.
                    ViewEvent::Audio(packet) => {
                        let Some(viewing) = viewers.browser.viewing.as_ref() else { continue };
                        if viewing.view.borrow().controller != Some(me) {
                            continue;
                        }
                        let mut transport = super::frame::SocketFrames { socket: &mut *socket };
                        transport.deliver_audio(&packet).await?;
                    }
                    // **A browser that stopped is said, not left as a frozen
                    // frame.** The viewer is dropped: nothing more arrives,
                    // and the client re-attaches when it opens the surface
                    // again.
                    ViewEvent::Failed(reason) => {
                        let Some(viewed) = viewers.browser.viewing.as_ref() else { continue };
                        let (id, tab) = (viewed.id, viewed.tab);
                        viewers.browser.viewing = None;
                        // **The gone viewer comes off the profile too.** The
                        // connection lives on, so without this the profile
                        // kept a phantom viewer and a role held by a surface
                        // that is not looking at it.
                        if let Some(host) = state.browser_host.as_ref() {
                            host.detach(me).await;
                        }
                        send(socket, ServerMessage::BrowserSurfaceFailed { id, tab, reason })?;
                    }
                }
            }
            // **The strip's rows, once it asked for them.** A tab that
            // opens, closes or changes hands is pushed as the whole list, so
            // the client never has to poll a read it already subscribed to.
            changed = next_tab_change(&mut viewers.browser.tabs) => {
                let Some(list) = changed else { continue };
                batch::flush(socket, held.take()).await?;
                send(
                    socket,
                    ServerMessage::BrowserTabs {
                        id: list.id,
                        profile: list.profile,
                        up: list.up,
                        connected: list.connected,
                        closing_at_ms: list.closing_at_ms,
                        rows: list.rows,
                    },
                )?;
            }
            // **The attached terminal's bytes, once a viewer asked.** The
            // frames are this terminal's own stream; a lag past the broadcast
            // resyncs with a fresh screen rather than a lossy read.
            event = next_terminal_event(&mut viewers.terminal.viewing) => {
                batch::flush(socket, held.take()).await?;
                let Some(event) = event else { continue };
                match event {
                    TerminalEvent::Chunk(chunk) => {
                        let Some(viewing) = viewers.terminal.viewing.as_ref() else { continue };
                        let mut transport = super::frame::SocketFrames { socket: &mut *socket };
                        transport.deliver_terminal(viewing.id, chunk.seq, &chunk.bytes).await?;
                    }
                    TerminalEvent::Control(controller) => {
                        let Some(viewing) = viewers.terminal.viewing.as_ref() else { continue };
                        // **The role follows the controller**: a steal or a
                        // hand-off's ending clears this connection's, so its
                        // socket ending releases only what it actually holds.
                        let held = controller == Some(viewing.viewer);
                        let entry = viewing.entry.clone();
                        viewers.terminal.role = if held { Some((entry, viewing.viewer)) } else { None };
                        send(
                            socket,
                            ServerMessage::TerminalControl {
                                seat: viewing.seat.clone(),
                                id: viewing.id,
                                controller,
                            },
                        )?;
                    }
                    TerminalEvent::Resync => {
                        if let Some(viewing) = viewers.terminal.viewing.as_mut() {
                            let (repaint, seq) = viewing.entry.terminal.repaint_and_seq();
                            viewing.last_seq = seq.saturating_sub(1);
                            send_terminal_view(socket, viewing, &repaint)?;
                        }
                    }
                    TerminalEvent::Gone => {
                        // The shell exited; the workspace's own `TerminalChanged`
                        // update is what tells the strip, so the viewer is just
                        // let go here.
                        viewers.terminal.viewing = None;
                    }
                }
            }
            // **The keepalive's beat.** A ping that went unanswered past the
            // bound is the evidence, never a quiet read: a busy connection
            // sends no ping at all while it works. A live peer answers the
            // ping itself, so this costs the app nothing.
            //
            // **This beat covers a peer that went away while the loop still
            // runs.** It cannot cover the loop itself parked in an await - a
            // branch never fires while another is being driven - so
            // [`supervise`] samples `progress` from outside this task for
            // that case.
            _ = beat.tick() => {
                match keepalive.beat(tokio::time::Instant::now(), beat_dead) {
                    // **A ping is queued, never awaited.** The completion's
                    // stamp is taken only once the writer reports the frame
                    // written, and the read half stays free to answer the
                    // peer while a bulk write holds the ping in the queue.
                    Beat::Ping if pings.is_empty() => {
                        let (done, written) = oneshot::channel();
                        ping_generation = Some(keepalive.generation());
                        socket.ping(done);
                        pings.push(written);
                    }
                    // A ping already queued owes the peer nothing yet, so the
                    // next beat waits for that one rather than piling another
                    // behind it.
                    Beat::Wait | Beat::Ping => {}
                    Beat::Reap => {
                        let waited =
                            keepalive.sent().map(|at| at.elapsed()).unwrap_or_default();
                        tracing::debug!(
                            target: "forge_server::transport",
                            event_name = "connection_reaped",
                            client = me,
                            waited_ms = waited.as_secs_f64() * 1000.0,
                            "the peer never answered the keepalive's ping, so its connection is ended",
                        );
                        // **A reap is its own ending**, not a clean close:
                        // every teardown record would otherwise say the peer
                        // left on purpose.
                        vanished = true;
                        break;
                    }
                }
            }
            // **A queued ping reached the wire.** The deadline starts here,
            // when the writer reports it written, not when the read half
            // queued it: a ping held behind a stalled frame owes the peer
            // nothing until it is on the wire. **Unless a frame has arrived
            // since it was queued**: the Pong and this completion can both be
            // ready on the same pass, and the biased select above reads the
            // Pong first - the generation captured at the queue is what
            // stops a deadline being armed for a ping the peer answered. A
            // completion that never arrives means the writer died first, and
            // the writer's own `done` carries that ending through
            // `socket.next()`.
            written = pings.next(), if !pings.is_empty() => {
                let generation = ping_generation.take();
                if matches!(written, Some(Ok(())))
                    && let Some(generation) = generation
                {
                    keepalive.stamp_if_unheard(generation, tokio::time::Instant::now());
                }
            }
            // The deadline is a value, not a condition: with nothing held the
            // branch is disabled and this instant is never waited on.
            () = tokio::time::sleep_until(due.unwrap_or_else(Instant::now).into()),
                if due.is_some() =>
            {
                batch::flush(socket, held.take()).await?;
            }
            // **A subject's moved fields, composed after the burst settles.**
            // The batch goes first, so a patch never overtakes the frame that
            // caused it. Same disabled-while-none shape as the batch's own
            // deadline: an idle connection waits on nothing and sends nothing.
            () = tokio::time::sleep_until(patches_due.unwrap_or_else(Instant::now).into()),
                if patches_due.is_some() =>
            {
                batch::flush(socket, held.take()).await?;
                emit_patches(socket, state, watching).await?;
            }
        }
    }
    if vanished {
        return Err(anyhow::Error::new(PeerVanished));
    }
    Ok(())
}

/// This connection's stream from the core, opened when the client first
/// subscribes and registered with the role that subscribe declares.
///
/// A later subscribe that declares answering REPLACES it - a client is not
/// held to a role it announced before it had decided - and the role only ever
/// goes one way while a connection lives: a stream is opened with the
/// strongest role the client has declared so far, so a later observing
/// subscribe leaves the answering one in place.
///
/// **Whatever the replaced stream had queued is handed back**, because the
/// queue is not only about the subject just asked for: it can hold news about
/// a seat this client is already watching, and dropping the receiver drops
/// that news silently.
///
/// Every caller gets a stream of its own, so a second client attaches beside
/// the first rather than stealing its events, and dropping the socket drops
/// this with it - which is what keeps a subscription from outliving its
/// connection.
///
/// Nothing is missed by waiting for a subscribe: a connection with no
/// subscribed subject forwards no update anyway.
fn open_stream(
    state: &TransportState,
    updates: &mut Option<(mpsc::UnboundedReceiver<SeatUpdate>, bool)>,
    answering: bool,
) -> Vec<SeatUpdate> {
    if updates.as_ref().is_some_and(|(_, held)| *held >= answering) {
        return Vec::new();
    }
    let queued = updates.take().map_or_else(Vec::new, |(mut receiver, _)| {
        let mut queued = Vec::new();
        while let Ok(frame) = receiver.try_recv() {
            queued.push(frame);
        }
        queued
    });
    *updates = Some((state.surface.subscribe_client(answering), answering));
    queued
}

/// The stream's next update, or a future that never resolves while there is
/// none - which is what keeps the branch out of the way until the client has
/// subscribed and the role is known.
async fn next_update(
    updates: &mut Option<(mpsc::UnboundedReceiver<SeatUpdate>, bool)>,
) -> Option<SeatUpdate> {
    match updates.as_mut() {
        Some((updates, _)) => updates.recv().await,
        None => std::future::pending().await,
    }
}

/// This connection's own stamp on the commands that carry one.
///
/// The take a start begins and the stop that ends it are this connection's
/// alone, and the stamp riding back on the take's updates is what routes them
/// home. A hand-off's answer carries the same stamp, so an ending names the
/// connection that sent it rather than only the seat it was addressed to. **A
/// client cannot claim another's**: a stamp the client put on the frame is
/// overwritten here, because the field never crosses the wire.
fn stamp(command: Command, me: u64) -> Command {
    match command {
        Command::DictateStream { key, options, surface, .. } => {
            Command::DictateStream { key, options, surface, initiator: Some(me) }
        }
        Command::DictateStop { key, submit, .. } => {
            Command::DictateStop { key, submit, initiator: Some(me) }
        }
        Command::DictateReadAloudStart { .. } => {
            Command::DictateReadAloudStart { initiator: Some(me) }
        }
        Command::DictateReadAloudStop { keep, .. } => {
            Command::DictateReadAloudStop { keep, initiator: Some(me) }
        }
        // The listener set is per connection, so the switch has to say which
        // one.
        Command::VoiceMode { key, on, explicit, .. } => {
            Command::VoiceMode { key, on, explicit, initiator: Some(me) }
        }
        Command::RespondBrowserHandOff { key, id, mut answer } => {
            answer.client = Some(me);
            Command::RespondBrowserHandOff { key, id, answer }
        }
        Command::RespondTerminalHandOff { key, id, mut answer } => {
            answer.client = Some(me);
            Command::RespondTerminalHandOff { key, id, answer }
        }
        other => other,
    }
}

/// One subscribe's open, as its write and its log state it.
struct OpenReport {
    seat: Option<SessionSlot>,
    peer: std::net::SocketAddr,
    /// When the subscribe was taken off the socket, and the slices between it
    /// and the read's start.
    open_at: Instant,
    /// The wait it spent queued behind an earlier read on this connection.
    queue_ms: f64,
    prelude_ms: f64,
    queued_ms: f64,
    hold_ms: f64,
    timings: OpenTimings,
}

/// Write a subscribe's snapshot, register the subject, log the open and spend
/// the showing marks the snapshot completes.
///
/// **One body for the loop's reads and the ones served off it**: what a
/// client hears and what the trace records must not depend on which side the
/// record was built.
fn write_snapshot<S>(
    socket: &mut ClientSocket<S>,
    state: &Arc<TransportState>,
    watching: &mut Watching,
    subject: Subject,
    data: serde_json::Value,
    report: Option<OpenReport>,
) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin,
{
    // Watched only once the subject is one this server can answer for: a
    // refused subscribe leaves nothing to hear, and the client's own re-ask is
    // what recovers it (`client/src/session/live.ts`).
    //
    // **A subscription is not a showing.** This connection hears the seat's
    // frames from here, and the marks are spent when it says the seat is on
    // screen (`Showing`), not when it starts listening.
    let seat = report.as_ref().and_then(|report| report.seat.clone());
    // **One entry per subscribe, duplicates included**: an unsubscribe gives
    // back one hold, and two subscriptions of one seat on this connection are
    // two holds. Forwarding asks `any`, so a duplicate adds no frame.
    watching.subjects.push(subject.clone());
    // **A whole read is the base the patches are diffed against**, so the
    // record and its number are seeded together: a patch carries the move
    // from exactly what this answer handed the client. A re-subscribe of the
    // same subject crosses as the next number, and the client adopts the
    // answer's version with the record it replaces. The base is the
    // projection a patch can carry. A mark taken while this read was in
    // flight is still in `dirty`, and `emit_patches` sends it against this
    // seed once `finish_read` has cleared the subject from `reading`.
    let version = watching.seed(&subject, &data);
    // **The label is taken before the subject moves into the frame**: the log
    // line names the subject, and the frame consumes it.
    let subject_name = subject_label(&subject);
    let write =
        send_frame_timed(socket, ServerMessage::Snapshot { subject, version, data }, &SystemClock)?;
    if let Some(report) = report {
        log_open(&report, &write, &subject_name);
    }
    // **The subscribe that completes a showing pair spends its marks here**,
    // after the seat's own record is on its way: the snapshot was encoded
    // before the death trace is spent, so its row still carries the death, and
    // the home patch that follows carries it cleared.
    if let Some(slot) = &seat
        && watching.showing.as_ref() == Some(slot)
        && !watching.showing_attached
    {
        spend_showing(state, watching, slot);
    }
    Ok(())
}

/// The open's two records: the snapshot's handoff, and the session's slices.
/// A subject's own name for a log line: a named subject by its word, a seat by
/// its slot.
fn subject_label(subject: &Subject) -> String {
    match subject {
        Subject::Session(slot) => slot.display(),
        Subject::Home => "home".to_owned(),
        Subject::Board { org, name } => format!("board:{org}/{name}"),
        Subject::Archived => "archived".to_owned(),
        Subject::Usage => "usage".to_owned(),
        Subject::DictateModels => "dictate_models".to_owned(),
        Subject::Extensions => "extensions".to_owned(),
        Subject::Dictate => "dictate".to_owned(),
    }
}

/// **`frame_write` is a subscribe handoff's record, and nothing else.** Only
/// this path emits it: a ping, a pong, a patch and a stream update cross the
/// socket with no line at all, and a REFUSED subscribe is an answer that
/// writes none either. So a log window holding no `frame_write` says a
/// connection served no new whole read; it never says the connection's writer
/// was idle. The 2026-12-09 investigation read the absence the other way and
/// spent an hour on a writer that was healthy the whole time, while the
/// actual park was the connection loop waiting on a core read (row a40b8164).
/// Read write liveness from the writer's own records - a stalled write and a
/// wedge both have one - never from this line's absence.
fn log_open(report: &OpenReport, write: &FrameWrite, subject: &str) {
    let Some(slot) = &report.seat else {
        // **A string subject's whole read is measured too.** The home and the
        // board are the client's two largest reads (#3063), and without this
        // line neither side could say what one cost: the seat-only record was
        // half the reason the poll-on-frame loop stayed invisible.
        tracing::debug!(
            event_name = "frame_write",
            subject = %subject,
            peer = %report.peer,
            bytes = write.bytes,
            prep_ms = write.prep_ms,
            write_ms = write.write_ms,
            waited = write.waited,
            "a named subject's snapshot handoff, measured the same way a \
             seat's is: prep is the record serialised and compressed into the \
             bytes the writer takes, write_ms is the handoff after that",
        );
        return;
    };
    // The snapshot's own write, its own record: the open below keeps the
    // slices, so the write's numbers are not repeated there (#2506).
    tracing::debug!(
        event_name = "frame_write",
        slot = %slot.display(),
        peer = %report.peer,
        bytes = write.bytes,
        prep_ms = write.prep_ms,
        write_ms = write.write_ms,
        waited = write.waited,
        "the snapshot's handoff: prep is the record serialised and \
         compressed into the bytes the writer takes, write_ms is the handoff \
         after that, and waited says another write was still to complete when \
         this one was handed over (a slow reader or a bulk frame ahead)",
    );
    // The session's open, in its own slices: the numbers a reader places a
    // slow switch with, beside the client's own marks and the client it
    // served. Debug, and for one session's work rather than a problem of
    // forge's - but a record a reader acts on, so it names what its remainder
    // is.
    let timings = &report.timings;
    // **Every millisecond the open spans is named here or on the
    // `frame_write` beside it (#2992).** What the waits, the slices and the
    // snapshot's own prep and handoff do not cover is `unattributed_ms`: the
    // subscribe path's glue, and any delay between its steps no slice could
    // place. Taken from the same clock reading this line states, so a slow
    // open always closes on its own record instead of leaving a reader to
    // subtract - the 22.3 s of 2026-12-06 that used to sit unnamed.
    let open_ms = report.open_at.elapsed().as_secs_f64() * 1000.0;
    let named_ms = report.queue_ms
        + report.prelude_ms
        + report.queued_ms
        + report.hold_ms
        + timings.prologue_ms
        + timings.header_ms
        + timings.catch_up_ms
        + timings.seed_ms
        + timings.conversation_ms
        + timings.page_ms
        + timings.page_wait_ms
        + timings.cards_ms
        + timings.work_ms
        + timings.base_ms
        + timings.rescan_ms
        + timings.content_ms
        + timings.reviews_ms
        + timings.tree_reviews_ms
        + timings.state_ms
        + timings.index_ms
        + timings.resume_ms
        + timings.tail_ms
        + timings.encode_ms
        + write.prep_ms
        + write.write_ms;
    // **The remainder is logged raw, negative allowed.** Every slice is a
    // subset of the open, so a real deficit means one is counted twice - the
    // exact bug this record exists to expose. A clamp would log that as a
    // clean zero while the fields summed past `open_ms`, which is a record
    // claiming to close on a number it overruns.
    let unattributed_ms = open_ms - named_ms;
    tracing::debug!(
        event_name = "session_open",
        slot = %slot.display(),
        peer = %report.peer,
        open_ms,
        queue_ms = report.queue_ms,
        prelude_ms = report.prelude_ms,
        queued_ms = report.queued_ms,
        hold_ms = report.hold_ms,
        prologue_ms = timings.prologue_ms,
        header_ms = timings.header_ms,
        catch_up_ms = timings.catch_up_ms,
        seed_ms = timings.seed_ms,
        conversation_ms = timings.conversation_ms,
        page_ms = timings.page_ms,
        page_wait_ms = timings.page_wait_ms,
        cards_ms = timings.cards_ms,
        work_ms = timings.work_ms,
        base_ms = timings.base_ms,
        rescan_ms = timings.rescan_ms,
        content_ms = timings.content_ms,
        reviews_ms = timings.reviews_ms,
        tree_reviews_ms = timings.tree_reviews_ms,
        state_ms = timings.state_ms,
        index_ms = timings.index_ms,
        resume_ms = timings.resume_ms,
        tail_ms = timings.tail_ms,
        encode_ms = timings.encode_ms,
        unattributed_ms,
        pr_age_s = timings.pr_age_s,
        "the subscribe's own work, in DISJOINT slices: queue is the wait it \
         spent behind an earlier read on this connection, prelude is what the \
         subscribe's own handling cost after it, queued the frames already \
         waiting for this subject, hold the seat's watch, prologue the \
         roster and its asks, header the seat's header, catch_up the \
         copy's wait, seed the transcript read a cold seat pays, \
         conversation the copy's arrival, page its cut and fold, page_wait \
         the page read's wait for a blocking thread and the join back, cards \
         the subagent cards, work the tree scan, base the review read's base \
         refresh, rescan the scan pinned to the sha it resolved, content the \
         diff's changed files, reviews and tree_reviews the review reads, state \
         the seat's own state, index the file walk, resume the `/resume` \
         list's read, tail the process read and the record's assembly, and \
         encode the record's value; unattributed is what the waits, the \
         slices and the write's two numbers do not cover - the subscribe \
         path's own glue, any delay between its steps, and a failed page \
         fold's window; a materially negative value means a slice is \
         counted twice; pr_age_s is \
         how old the PR attempt the record carries is, absent until one \
         has run; open_ms ends when the snapshot is handed to the writer, so \
         frame_write's prep_ms and write_ms are inside it, and the waits and \
         slices above, those two, and unattributed_ms close on open_ms. The \
         frame's transfer is the writer's and is not part of open_ms",
    );
}

/// Answer a subscribe read that ran off the loop: its record, its refusal, or
/// nothing when the client let the seat go while it ran.
async fn finish_read<S>(
    socket: &mut ClientSocket<S>,
    state: &Arc<TransportState>,
    watching: &mut Watching,
    holds: &mut Holds<'_>,
    reads: &mut Option<Reading>,
    held: &mut Batch,
    seal_pending: &mut Option<oneshot::Receiver<()>>,
    settles: &mut Settles,
    done: ReadAnswer,
) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin + Send,
{
    // **The answer belongs to the read it names.** A read the client released
    // while its task had already answered leaves a stale answer in the lane;
    // applying that to whatever read is installed now would write the
    // released subject's record and abort the live read, whose subscribe
    // would then never be answered. The stale answer is dropped whole: the
    // release already removed the subject's reading mark and gave its hold
    // back.
    if reads.as_ref().map(|read| read.generation) != Some(done.generation) {
        return Ok(());
    }
    let Some(read) = reads.take() else { return Ok(()) };
    // **The read is over whatever the outcome**, so the deferral ends with it:
    // an answer seeds the base (and any mark crosses next), and a refusal has
    // nothing left to wait for.
    watching.reading.remove(&done.subject);
    match done.outcome {
        Ok((data, timings)) => {
            write_snapshot(
                socket,
                state,
                watching,
                done.subject,
                data,
                Some(OpenReport {
                    seat: done.seat,
                    peer: done.peer,
                    open_at: done.open_at,
                    queue_ms: done.queue_ms,
                    prelude_ms: done.prelude_ms,
                    queued_ms: done.queued_ms,
                    hold_ms: done.hold_ms,
                    timings,
                }),
            )?;
            // **Deltas that finished while this snapshot was read cross only
            // now**, after the snapshot and before the replayed `read.frames`:
            // their trigger turn-end update crossed before the read began,
            // while a turn end captured in `read.frames` starts its settle
            // during the replay that follows.
            for outcome in read.deferred {
                deliver_settle_outcome(
                    socket,
                    state,
                    watching,
                    held,
                    seal_pending,
                    settles,
                    outcome,
                )
                .await?;
            }
            // **The frames held while the record was built go out behind it**,
            // through the normal forwarding path so a turn end carries its
            // delta and a later update still waits behind it.
            for frame in read.frames {
                pump_update(socket, state, watching, held, seal_pending, settles, frame).await?;
            }
            Ok(())
        }
        // A seat nobody has started is an ANSWER rather than a silence: the
        // client learns why, and never draws an empty snapshot as a broken
        // page.
        Err(refusal) => {
            // The hold every session subscribe takes goes back with the
            // refusal, or a view of a seat that does not exist would keep its
            // loop running behind nothing.
            if let Some(slot) = &done.seat {
                holds.give_back(slot);
            }
            send(
                socket,
                ServerMessage::Error {
                    what: "subscribe".to_owned(),
                    why: refusal.to_string(),
                    seat: done.seat.clone(),
                    dispatch_id: None,
                },
            )?;
            // A session read suppressed live forwarding while it ran; its
            // deferred deltas and captured frames still belong to any
            // subscription this connection already held (a re-subscribe
            // refused, or another watched subject such as Home). A fresh
            // refused subscribe has no watched subject and drops them.
            for outcome in read.deferred {
                deliver_settle_outcome(
                    socket,
                    state,
                    watching,
                    held,
                    seal_pending,
                    settles,
                    outcome,
                )
                .await?;
            }
            if matches!(done.subject, Subject::Session(_)) {
                for frame in read.frames {
                    if watching.subjects.iter().any(|what| what.covers(&frame.update)) {
                        pump_update(socket, state, watching, held, seal_pending, settles, frame)
                            .await?;
                    }
                }
            }
            Ok(())
        }
    }
}

/// The answer a call-output poll gives when its read could not produce one.
///
/// NoPath is this family's only "the tail is not here" shape, and the client
/// re-asks on its own poll; the cause stays in the log, not the frame.
fn call_output_unanswered(key: &SessionSlot, call_id: &str) -> ServerMessage {
    ServerMessage::Update {
        update: Box::new(SessionUpdate::CallOutput {
            key: key.clone(),
            call_id: call_id.to_owned(),
            output: forge_primitives::CallOutput::NoPath,
        }),
        seq: None,
        span: 1,
    }
}

/// A page read's refusal, in its family's own words.
///
/// **The two causes read differently on purpose**: a read the connection had
/// no room to start says so, where one that ran and did not finish names the
/// wait - a client acts differently on each.
fn more_unanswered(why: ReadUnanswered, seat: &SessionSlot) -> ServerMessage {
    ServerMessage::Error {
        what: "more".to_owned(),
        why: match why {
            ReadUnanswered::Busy => {
                "too many reads are in flight on this connection; ask again".to_owned()
            }
            ReadUnanswered::Unfinished => {
                "the page read did not finish; asking again may find it".to_owned()
            }
        },
        seat: Some(seat.clone()),
        dispatch_id: None,
    }
}

/// A range read's refusal is **an empty stretch for the epoch it asked
/// about**, never the family's error.
///
/// The `seat_range` error means one thing to its client: those numbers belong
/// to a run that has moved on, so the client drops the frames it held and
/// re-reads the whole seat. A busy or unfinished read has not learned that -
/// answering its error shape would reset a healthy stream over a transient
/// condition - so it answers nothing for the range instead: no frame claims
/// anything was delivered, and the client's repair gate renews its hold
/// deadline, the hole re-opening on that deadline or on the next live frame.
/// The real occupant change still arrives as the read's own Error (see
/// `seat_range`).
fn seat_range_unanswered(
    slot: &SessionSlot,
    epoch: Option<&forge_primitives::SessionId>,
) -> ServerMessage {
    ServerMessage::SeatFrames { slot: slot.clone(), epoch: epoch.cloned(), frames: Vec::new() }
}

/// A document read's refusal, in its family's own words.
fn document_read_unanswered(why: ReadUnanswered, session: &SessionSlot) -> ServerMessage {
    ServerMessage::Error {
        what: "document_read".to_owned(),
        why: match why {
            ReadUnanswered::Busy => {
                "too many reads are in flight on this connection; ask again".to_owned()
            }
            ReadUnanswered::Unfinished => {
                "the document read did not finish; asking again may find it".to_owned()
            }
        },
        seat: Some(session.clone()),
        dispatch_id: None,
    }
}

/// A commit scan's refusal is the scan's own failed layer, the same shape a
/// sha git cannot read takes; the canvas draws it as the failure it is.
fn commit_diff_unanswered(sha: &str) -> ServerMessage {
    ServerMessage::CommitDiff {
        sha: sha.to_owned(),
        files: forge_primitives::git_diff::LayerState::ScanFailed,
        truncated: false,
    }
}

/// A file read's refusal, in its family's own words.
fn file_content_unanswered(
    why: ReadUnanswered,
    session: &SessionSlot,
    path: &str,
    sha: Option<&str>,
) -> ServerMessage {
    ServerMessage::FileContent {
        session: session.clone(),
        path: path.to_owned(),
        sha: sha.map(str::to_owned),
        content: FileContentWire::Failed {
            why: match why {
                ReadUnanswered::Busy => {
                    "too many reads are in flight on this connection; ask again".to_owned()
                }
                ReadUnanswered::Unfinished => "the file read did not finish".to_owned(),
            },
        },
    }
}

/// Answer one client message.
async fn handle_client<S>(
    socket: &mut ClientSocket<S>,
    state: &Arc<TransportState>,
    watching: &mut Watching,
    holds: &mut Holds<'_>,
    updates: &mut Option<(mpsc::UnboundedReceiver<SeatUpdate>, bool)>,
    dictate: &mut Streaming,
    viewers: &mut Viewers,
    reads: &mut Reads,
    lane: ForwardLane<'_>,
    arrival: Arrival,
    msg: Message,
) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin + Send,
{
    let caller = arrival.caller;
    let me = caller.id;
    let text = match msg {
        Message::Text(text) => text,
        // **A client's binary frame is audio, or it is not a frame this
        // server takes.** Nothing binary comes from a client for the browser:
        // browser frames are the server's to send.
        Message::Binary(bytes) => {
            let route = frame_route(&bytes, dictate);
            // **A file chunk is written before the take routing**, on a
            // blocking thread: it is a disk write, and the connection's loop
            // must not carry it. The loop is sequential, so awaiting it here
            // also keeps the chunks of one upload in the order they arrived.
            if let FrameRoute::FileChunk { upload_id, file_index, offset, bytes } = route {
                write_file_chunk(state, me, upload_id, file_index, offset, bytes).await;
                return Ok(());
            }
            take_frame(&state.surface, dictate, &mut viewers.terminal, me, route);
            return Ok(());
        }
        _ => return Ok(()),
    };
    let Ok(client) = serde_json::from_str::<ClientMessage>(&text) else {
        // **A command this server cannot read is an answer somebody gave.**
        // A client older than the server sends its commands in the shape it
        // knows; the decode fails here, and a `client_message` refusal is one
        // a client reports only to its console - its dock has already stood
        // down, so the person believes the answer left while the park, and
        // the tool behind it, wait for ever. Tagging a command frame as a
        // dispatch refusal is what draws the reason where the answer came
        // from instead.
        let command = serde_json::from_str::<serde_json::Value>(&text).is_ok_and(|frame| {
            frame.get("kind").and_then(serde_json::Value::as_str) == Some("command")
        });
        let (what, why) = if command {
            (
                "dispatch",
                "this server could not read that command; if this client's build is older than \
                 the server's, restart the client so both speak the same protocol - the prompt \
                 it answered is still waiting",
            )
        } else {
            ("client_message", "that is not a message this server knows")
        };
        // **The refusal is forge's own problem: two halves of one install
        // disagree.** The client draws the sentence, but the page reports it
        // only to its console, so the log is what tells an operator which
        // build sent a frame this one cannot read - and which command.
        let tag = serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|frame| {
            frame
                .get("command")
                .and_then(serde_json::Value::as_object)
                .and_then(|held| held.keys().next().cloned())
        });
        tracing::warn!(
            target: "forge_server::transport",
            event_name = "command_unreadable",
            client = me,
            command = tag.as_deref().unwrap_or("<unreadable>"),
            "a client command frame did not decode; the refusal names the restart",
        );
        return send(
            socket,
            ServerMessage::Error {
                what: what.to_owned(),
                why: why.to_owned(),
                seat: None,
                dispatch_id: None,
            },
        );
    };
    handle_message(
        socket, state, watching, holds, updates, dictate, viewers, reads, lane, arrival, client,
    )
    .await
}

/// One viewer's attach: the same body for a tab number and for a hand-off's
/// page, because everything after the resolution is identical.
///
/// **The attach moves the viewer, it does not first drop it.** Un-attaching
/// here and re-attaching below read as a move even when the request is the
/// tab this connection is already on, and it took the controller role with
/// it: the person's second Open left their surface driving a tab whose every
/// gesture was refused. The move - old tab lets go, same tab keeps its role -
/// is `BrowserHost::attach`'s own decision, where the resolved profile and
/// tab are known.
async fn attach_view<S>(
    socket: &mut ClientSocket<S>,
    state: &Arc<TransportState>,
    viewing: &mut Option<Viewing>,
    me: u64,
    seat: forge_primitives::SessionSlot,
    reply_to: Option<u64>,
    tab: Option<u16>,
    page: Option<String>,
) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin + Send,
{
    let Some(host) = state.browser_host.as_ref() else {
        let why = "this server has no browser to view".to_owned();
        return refuse_attach(socket, reply_to, &why, seat);
    };
    // **A hand-off opens by page**, so a parked ask survives the host being
    // replaced under it; everything else is the tab it names.
    let attached = match page.as_deref() {
        Some(target) => host.attach_page(me, &seat, target).await,
        None => host.attach(me, &seat, tab).await,
    };
    match attached {
        Ok(attachment) => {
            let key = attachment.key.clone();
            let id = attachment.id;
            let tab = attachment.tab;
            // **The attach's own frames carry the state they hold**: the
            // receivers are read as seen, so the loop announces only what
            // moves after them rather than repeating the state the client
            // already drew.
            let mut fresh = Viewing::new(attachment);
            let now = *fresh.view.borrow_and_update();
            let read_nav = host.nav_state(&key, tab).await;
            // The watch also carries a page-driven move that landed while
            // the attach was in flight.
            let watched_nav = *fresh.nav.borrow_and_update();
            let nav = read_nav.or(watched_nav);
            // **The kept frame goes to the viewer that attaches.** The newest
            // frame is a value, not an event: a surface opening on a still
            // page would otherwise wait for the next paint. The watch carries
            // the whole profile's newest paint, so another tab's frame is not
            // this surface's.
            let kept = fresh.frames.borrow().clone().filter(|frame| frame.tab == tab);
            if let Some(frame) = kept.as_ref() {
                fresh.last_frame = Some(frame.seq);
            }
            *viewing = Some(fresh);
            send(
                socket,
                ServerMessage::BrowserView {
                    id,
                    profile: key.clone(),
                    tab,
                    controller: now.controller,
                    viewers: now.viewers,
                    viewer: me,
                    editable: now.editable,
                },
            )?;
            if let Some(frame) = kept {
                let mut transport = super::frame::SocketFrames { socket: &mut *socket };
                transport.deliver(&frame).await?;
            }
            if let Some(nav) = nav {
                send(
                    socket,
                    ServerMessage::BrowserNavState {
                        id,
                        tab,
                        can_back: nav.can_back,
                        can_forward: nav.can_forward,
                    },
                )?;
            }
            match reply_to {
                Some(ask) => {
                    // **The profile and tab the attach actually took**, so
                    // the page's Done lowers the browser that came up: a
                    // hand-off that named no tab was resolved to the asking
                    // seat's current one.
                    send(
                        socket,
                        ServerMessage::Reply {
                            reply_to: ask,
                            body: json!({ "ok": true, "profile": key, "tab": tab }),
                        },
                    )
                }
                None => Ok(()),
            }
        }
        Err(why) => {
            // **A refused attach is answered and recorded.** It is the
            // failure that also drops whatever this connection was viewing,
            // so "my surface fell to failed when I picked another tab" is
            // answered by one line: the tab or page asked for, the surface
            // it left, and why.
            tracing::debug!(
                event_name = "browser_attach_refused",
                viewer = me,
                requested_tab = tab,
                requested_page = page.as_deref(),
                was_profile = viewing.as_ref().map(|viewed| viewed.key.as_str()),
                was_tab = viewing.as_ref().map(|viewed| viewed.tab),
                dropped = viewing.is_some(),
                reason = %why,
                "an attach was refused",
            );
            // **A refused attach takes the viewer off what it was on.** The
            // surface that asked has failed, so the tab it was viewing keeps
            // neither a phantom viewer nor the role that viewer held.
            host.detach(me).await;
            *viewing = None;
            refuse_attach(socket, reply_to, &why, seat)
        }
    }
}

/// Attach this connection to a seat's terminal as a viewer.
///
/// **The answer is the screen as a VT stream**, so a page that opens a
/// terminal nobody has drawn yet has content immediately; frames follow.
async fn attach_terminal<S>(
    socket: &mut ClientSocket<S>,
    state: &Arc<TransportState>,
    terminal: &mut TerminalViewingState,
    me: u64,
    seat: forge_primitives::SessionSlot,
    id: Option<u16>,
    cols: Option<u16>,
    rows: Option<u16>,
    reply_to: Option<u64>,
) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin + Send,
{
    // A re-attach replaces what this connection was viewing; the old
    // attachment's drop takes its viewer count off, and the role is the
    // connection's own (`TerminalViewingState::role`), so a repaint never
    // hands back a keyboard the person is holding.
    terminal.viewing = None;
    match state.surface.terminal_attach_or_open(&seat, id).await {
        Ok(entry) => {
            // **The grid the client will draw on**, set before the repaint is
            // taken: a repaint laid out for another grid is one the client
            // cannot draw, and skipping it read as the screen flushing.
            if let (Some(cols), Some(rows)) = (cols, rows)
                && let Err(why) = entry.terminal.resize(cols, rows)
            {
                tracing::debug!(
                    event_name = "terminal_attach_resize_failed",
                    seat = %seat.display(),
                    reason = %why,
                    "an attach's grid was refused",
                );
            }
            let output = entry.terminal.subscribe();
            // **The repaint reflects every chunk below this sequence**, so a
            // chunk still queued from before it is ignored by the client
            // rather than drawn twice.
            let (repaint, seq) = entry.terminal.repaint_and_seq();
            let last_seq = seq.saturating_sub(1);
            // The attach may have opened the terminal, so the id is the
            // entry's own; the answer names what was attached.
            let id = entry.id;
            let control = entry.control_stream();
            let viewing = TerminalViewing {
                seat: seat.clone(),
                id,
                entry,
                output,
                control,
                viewer: me,
                paused: false,
                last_seq,
            };
            send_terminal_view(socket, &viewing, &repaint)?;
            terminal.viewing = Some(viewing);
            match reply_to {
                Some(ask) => send(
                    socket,
                    ServerMessage::Reply { reply_to: ask, body: json!({ "ok": true, "id": id }) },
                ),
                None => Ok(()),
            }
        }
        Err(why) => {
            tracing::debug!(
                event_name = "terminal_attach_refused",
                seat = %seat.display(),
                id,
                reason = %why,
                "a terminal attach was refused",
            );
            match reply_to {
                Some(ask) => send(
                    socket,
                    ServerMessage::Reply {
                        reply_to: ask,
                        body: json!({ "ok": false, "why": why }),
                    },
                ),
                None => send(
                    socket,
                    ServerMessage::Error {
                        what: "terminal_view".to_owned(),
                        why,
                        seat: Some(seat),
                        dispatch_id: None,
                    },
                ),
            }
        }
    }
}

/// [`handle_client`] with the message already read, so a subscribe that
/// queued behind a read off the loop takes the same path the socket's own did.
async fn handle_message<S>(
    socket: &mut ClientSocket<S>,
    state: &Arc<TransportState>,
    watching: &mut Watching,
    holds: &mut Holds<'_>,
    updates: &mut Option<(mpsc::UnboundedReceiver<SeatUpdate>, bool)>,
    dictate: &mut Streaming,
    viewers: &mut Viewers,
    reads: &mut Reads,
    lane: ForwardLane<'_>,
    arrival: Arrival,
    client: ClientMessage,
) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin + Send,
{
    let ForwardLane { held, seal_pending, settles } = lane;
    let caller = arrival.caller;
    let arrived_at = arrival.at;
    let Viewers { browser, terminal } = viewers;
    let viewing = &mut browser.viewing;
    let tabs = &mut browser.tabs;
    let me = caller.id;
    match client {
        ClientMessage::Subscribe { what, answering, review } => {
            // **The open path's own clock (#2374).** From this message being
            // read to the snapshot being written - the span a client's seat
            // switch waits on this half for, whatever subject it names; the
            // line below is emitted for a session, which is where the wait is.
            // The arrival is the read's, so an ask that queued behind an
            // earlier read pays that wait in the open it reports.
            let open_at = arrived_at;
            // What the wait behind an earlier read cost, for the record's own
            // slices: `open_ms` carries it too, and this names it apart.
            let wait_ms =
                Instant::now().saturating_duration_since(arrived_at).as_secs_f64() * 1000.0;
            // **Which attached client this subscribe is (#2506).** Several
            // clients attach from addresses the log otherwise never names, so
            // a slow open could not be placed on the one that asked for it.
            if let Subject::Session(slot) = &what {
                tracing::debug!(
                    event_name = "client_subscribed",
                    slot = %slot.display(),
                    peer = %caller.peer,
                    "a client subscribed a seat, from the address it is attached on",
                );
            }
            // **A subscribe that arrives while a read is in flight waits its
            // turn.** Answers keep the order the asks were made in, because a
            // client attributes a refusal to the oldest ask it still holds,
            // and the loop above answers these in that order; every other
            // message on this connection keeps moving.
            if reads.one.is_some() {
                if reads.waiting.len() >= MAX_WAITING_SUBSCRIBES {
                    // **The backlog is the client's own**, so the line is
                    // debug beside `connection_ended` - and named by its own
                    // event, because a bail repeated across reconnects is
                    // found by event rather than by reading the ending's
                    // prose.
                    tracing::debug!(
                        target: "forge_server::transport",
                        event_name = "subscribe_queue_overflow",
                        client = caller.id,
                        peer = %caller.peer,
                        queued = reads.waiting.len(),
                        cap = MAX_WAITING_SUBSCRIBES,
                        "a client queued more subscribes behind one read than the transport \
                         holds, so its connection is ended",
                    );
                    anyhow::bail!(
                        "more subscribes are queued behind a read than the transport holds \
                         ({MAX_WAITING_SUBSCRIBES}); the connection is ended rather than grown \
                         without bound"
                    );
                }
                reads.waiting.push_back(Queued::Ask(
                    arrived_at,
                    ClientMessage::Subscribe { what, answering, review },
                ));
                return Ok(());
            }
            // Forwarded before the snapshot: they were emitted before it was
            // taken, and the client reads them in the order it receives them.
            let queued_at = Instant::now();
            let queued = forward_queued(
                state,
                open_stream(state, updates, answering),
                &watching.subjects,
                caller.id,
                rotation_reaches(state, watching),
            );
            // **A seat is held BEFORE its snapshot is encoded.** The hold
            // starts the seat's watch, whose first pass reads the tree, the
            // processes and the file index and announces each; the encode
            // answers whatever the stores hold, and the updates fill the rest
            // in. The open no longer waits on those reads (#2506); a seat
            // nothing has ever read still takes the record's own fallback, so
            // its cost is the cold open's and nothing more.
            let mut hold_ms = 0.0;
            if let Subject::Session(slot) = &what {
                // **Every session subscribe holds the seat**, a sessionless
                // one included - its watch waits for the session (#1706) - and
                // every taken hold is remembered here so the two paths a
                // subscribe can end without one can give it back: the encode's
                // refusal below, and the unsubscribe.
                let at = Instant::now();
                state.surface.hold_seat(slot);
                holds.take(slot);
                hold_ms = at.elapsed().as_secs_f64() * 1000.0;
            }
            // **The frames the replaced stream was holding go out before the
            // snapshot**, through the normal forwarding path so a turn end
            // among them carries its settled delta in order.
            for frame in queued {
                let epoch = note_update_epoch(settles, &frame.update, frame.epoch);
                pump_update(
                    socket,
                    state,
                    watching,
                    held,
                    seal_pending,
                    settles,
                    PendingUpdate { seq: frame.seq, update: frame.update, epoch },
                )
                .await?;
            }
            batch::flush(socket, held.take()).await?;
            // The frames already queued for this subject, forwarded and
            // written before the snapshot is built: a seat that kept
            // streaming while nothing watched pays them on the next open.
            let queued_ms = queued_at.elapsed().as_secs_f64() * 1000.0 - hold_ms;
            // The subscribe's own opening, counted from after the queue wait:
            // `queue_ms` is that wait's own slice, and prelude starting at the
            // arrival would count it twice.
            let prelude_ms =
                queued_at.saturating_duration_since(open_at).as_secs_f64() * 1000.0 - wait_ms;
            // **Every read runs off this loop, not only the review one.**
            // A record read can wait: a seat with no session carries its own
            // base check, a review's pinned scan waits on the seat's gate, and
            // a cold or huge record is store work and serde. Awaiting it here
            // would stop this connection reading updates, commands, or even
            // the client going away - and the loop is also what enqueues the
            // keepalive, so the peer would be reaped while its record was
            // built. On 2026-12-09 a plain named-subject read parked the loop
            // for 25.9 s on a loaded box and the shell dropped the link
            // (row a40b8164). The record is built by a task and answered
            // through the same channel the reply-carrying commands use, and
            // the asks behind it wait in `waiting`.
            let seat = match &what {
                Subject::Session(slot) => Some(slot.clone()),
                _ => None,
            };
            read_started(caller, seat.as_ref(), "subscribe");
            // **The subject is in flight from here**, so any update that
            // lands before its answer is deferred behind the answer
            // (`mark_patches` walks this set) rather than patched against
            // the base the answer is about to replace.
            watching.reading.insert(what.clone());
            let generation = reads.next_read();
            let state = Arc::clone(state);
            let encode_subject = what.clone();
            let task = spawn_read(
                ReadAnswerGuard {
                    reply: reads.reply.clone(),
                    generation,
                    subject: what.clone(),
                    seat,
                    peer: caller.peer,
                    open_at,
                    queue_ms: wait_ms,
                    prelude_ms,
                    queued_ms,
                    hold_ms,
                    answered: false,
                },
                async move { encode_subject_timed(&state, &encode_subject, review).await },
            );
            reads.one = Some(Reading {
                generation,
                subject: what,
                frames: Vec::new(),
                deferred: Vec::new(),
                _task: task,
            });
            Ok(())
        }
        ClientMessage::Command { command, reply_to } => {
            let command = stamp(*command, me);
            // The seat a stream start names is this connection's to
            // remember: the dictation frames that follow carry no seat of
            // their own, and this is the one message that says which take
            // they belong to. A read-aloud recording is the same promise
            // with no seat at all.
            let streamed = match &command {
                Command::DictateStream { key, .. } => Some(key.clone()),
                _ => None,
            };
            let recording = match &command {
                Command::DictateReadAloudStart { .. } => Some(true),
                Command::DictateReadAloudStop { .. } => Some(false),
                _ => None,
            };
            // Where a command's answer goes, decided before anything acts.
            //
            // A command that reports through the reply has no update behind
            // it, so omitting `reply_to` on one of those is not a client
            // declining a reply - it is a client declining to learn whether
            // the work happened. Every other command is fire-and-forget: its
            // outcome rides the subscription, so it has no reply to set - and a
            // client that set one anyway is watching a channel nothing will
            // come down, which is refused rather than ignored.
            // Read before any arm moves the command: every refusal below
            // answers the dispatch the press named, so the press can
            // attribute the refusal to itself rather than to whatever was
            // pressed last.
            let dispatch_id = command.dispatch_id();
            match (reply_to, answers_through_a_reply(&command)) {
                (Some(to), true) => {
                    dispatched(me, &command);
                    // **The three file uploads answer here.** Their registry,
                    // their partials and their inbox write are the socket's
                    // own, and the chunks that feed them are binary frames
                    // this connection writes before the workspace could ever
                    // see a command.
                    if let Some(body) = upload_answer(state, &command, me).await {
                        return send(socket, ServerMessage::Reply { reply_to: to, body });
                    }
                    dispatch_answering(state, command, to, &reads.reply);
                    Ok(())
                }
                (None, true) => {
                    send(
                        socket,
                        ServerMessage::Error {
                            what: "reply_to".to_owned(),
                            why: "this command answers through `reply_to` and no update carries its outcome, so that field is required: without it a client cannot tell a refusal from success".to_owned(),
                            seat: None,
                            dispatch_id,
                        },
                    )
                }
                // Refused BEFORE dispatch, because a command that both acted
                // and answered nothing is the case a client cannot tell from
                // success.
                (Some(_), false) => {
                    send(
                        socket,
                        ServerMessage::Error {
                            what: "reply_to".to_owned(),
                            why: "this command's outcome rides the subscription rather than a reply, so it is sent without `reply_to`: there is no message a reply for it would carry".to_owned(),
                            seat: None,
                            dispatch_id,
                        },
                    )
                }
                (None, false) => {
                    dispatched(me, &command);
                    // **The transport answers this one from its own copy.**
                    // The frames that name a call's output file arrive as
                    // `ChatAppended` and are folded into the seat's held
                    // conversation, which is the copy a read needs; the
                    // session task keeps none of its own.
                    //
                    // **Off the loop**: the read joins a blocking task on the
                    // seat's conversation lock and tails a file, and the
                    // shipped client polls an open, running call every second
                    // (`LIVE_TAIL_MS` in client/src/chat/Call.svelte). On a
                    // loaded box that wait held the loop 25.7 s with no
                    // keepalive and no pong, and the shell reaped the link
                    // (row a40b8164). The in-flight read cap is what bounds
                    // the cost of the fast poll: a stalled fold fills the
                    // connection's 64 slots in about a minute, the rest are
                    // refused busy, and a NoPath poll re-asks on its next
                    // tick.
                    if let Command::ReadCallOutput { key, call_id } = &command {
                        let seq = reads.next_ask();
                        let state = Arc::clone(state);
                        let key = key.clone();
                        let call_id = call_id.clone();
                        // **A read that cannot answer says so in its own
                        // frame**: the poll's answer is a call-output update,
                        // and NoPath is its family's only "the tail is not
                        // here" shape - the client re-asks on its own poll.
                        let refused_key = key.clone();
                        let refused_call = call_id.clone();
                        reads.serve(
                            seq,
                            Some(key.clone()),
                            "call_output",
                            move |_| call_output_unanswered(&refused_key, &refused_call),
                            async move {
                                let output = call_output(&state, &key, &call_id).await;
                                ServerMessage::Update {
                                    update: Box::new(SessionUpdate::CallOutput {
                                        key,
                                        call_id,
                                        output,
                                    }),
                                    seq: None,
                                    span: 1,
                                }
                            },
                        );
                        return Ok(());
                    }
                    match state.surface.dispatch(command) {
                        Ok(()) => {
                            // Claimed as soon as the dispatch answers - Ok for a
                            // refusal too, whose reason rides the stream as its
                            // own `DictateEnded` - so the frame that follows a
                            // start finds the seat, which is what makes the claim
                            // run AFTER the dispatch rather than before it. The
                            // generation stays unknown until the take's own
                            // `DictateStarted` stamps it, and only an end naming
                            // that generation retires it.
                            if let Some(seat) = streamed {
                                dictate.claim(&seat);
                            }
                            if let Some(recording) = recording {
                                dictate.read_aloud = recording;
                            }
                            Ok(())
                        }
                        Err(refusal) => {
                            send(socket, dispatch_refusal(&refusal, dispatch_id))
                        }
                    }
                }
            }
        }
        ClientMessage::More { conversation, before, turns } => {
            // **Clamped, because the count is the client's.** A `turns` of a
            // hundred thousand would have the read hand over its whole cap and
            // the page encode every row of it; a `turns` of zero is a page
            // that opens nowhere, whose cursor names the message it was asked
            // with - a client asking for it forever.
            let turns = turns.clamp(1, crate::transport::wire::SUBSCRIBE_TURNS);
            // **Off the loop**: the walk joins a blocking fold, and below the
            // window's floor it reads the transcript's file, so it answers
            // through the lane like every other core read (row a40b8164).
            let seq = reads.next_ask();
            let state = Arc::clone(state);
            let seat = conversation.clone();
            let refused = conversation.clone();
            reads.serve(
                seq,
                Some(seat),
                "more",
                move |why| more_unanswered(why, &refused),
                async move { more_page(&state, conversation, before, turns).await },
            );
            Ok(())
        }
        // One stretch of a seat's own stream, for a client that read a gap in
        // the numbers.
        ClientMessage::SeatRange { slot, epoch, from, to } => {
            // **Off the loop**: a range the window shed is read from the
            // transcript's file, so it answers through the lane (a40b8164).
            let seq = reads.next_ask();
            let state = Arc::clone(state);
            let refused_slot = slot.clone();
            let refused_epoch = epoch.clone();
            reads.serve(
                seq,
                Some(slot.clone()),
                "seat_range",
                move |_| seat_range_unanswered(&refused_slot, refused_epoch.as_ref()),
                async move { seat_range(&state, slot, epoch, from, to).await },
            );
            Ok(())
        }
        ClientMessage::DocumentRead { session, path, reviewable } => {
            // A file off disk takes as long as it takes, so the read runs in
            // a blocking task - and the answer is awaited by a task of its
            // own rather than the loop: a hand-off's document loading must not
            // stop the connection's keepalive (row a40b8164).
            let seq = reads.next_ask();
            let state = Arc::clone(state);
            let refused = session.clone();
            reads.serve(
                seq,
                Some(session.clone()),
                "document_read",
                move |why| document_read_unanswered(why, &refused),
                async move { document_read(&state, session, path, reviewable).await },
            );
            Ok(())
        }
        ClientMessage::CommitDiff { session, sha } => {
            // A commit scan is git I/O on a whole tree; it answers off the
            // loop like every other core read (row a40b8164). **A scan that
            // could not run answers as the scan's own failure**, the layer the
            // canvas draws - the same shape a sha git cannot read takes.
            let seq = reads.next_ask();
            let state = Arc::clone(state);
            let refused_sha = sha.clone();
            reads.serve(
                seq,
                Some(session.clone()),
                "commit_diff",
                move |_| commit_diff_unanswered(&refused_sha),
                async move { commit_diff(&state, session, sha).await },
            );
            Ok(())
        }
        ClientMessage::FileContent { session, path, sha } => {
            // A file's content is a read out of the tree scope; it answers
            // off the loop like every other core read (row a40b8164).
            let seq = reads.next_ask();
            let state = Arc::clone(state);
            let refused_session = session.clone();
            let refused_path = path.clone();
            let refused_sha = sha.clone();
            reads.serve(
                seq,
                Some(session.clone()),
                "file_content",
                move |why| {
                    file_content_unanswered(
                        why,
                        &refused_session,
                        &refused_path,
                        refused_sha.as_deref(),
                    )
                },
                async move { file_content(&state, session, path, sha).await },
            );
            Ok(())
        }
        ClientMessage::BrowserView { seat, tab, reply_to } => {
            attach_view(socket, state, viewing, me, seat, reply_to, tab, None).await
        }
        ClientMessage::BrowserViewPage { seat, target, reply_to } => {
            attach_view(socket, state, viewing, me, seat, reply_to, None, Some(target)).await
        }
        ClientMessage::TerminalView { seat, id, cols, rows, reply_to } => {
            attach_terminal(socket, state, terminal, me, seat, id, cols, rows, reply_to).await
        }
        ClientMessage::TerminalDetach => {
            // **A lower is an implicit release.** Going back to chat gives the
            // keyboard up: the drop takes this viewer's count off the
            // terminal, and the role this connection held goes with it, so a
            // lowered terminal never keeps the agent out. A connection that
            // still holds one when the socket ends is released by the drop.
            if let Some((entry, viewer)) = terminal.role.take() {
                entry.release_control(viewer);
            }
            terminal.viewing = None;
            Ok(())
        }
        ClientMessage::TerminalResize { seat, id, cols, rows } => {
            match state.surface.terminal_resize(&seat, id, cols, rows) {
                Ok(()) => Ok(()),
                Err(why) => send(
                    socket,
                    ServerMessage::Error {
                        what: "terminal_resize".to_owned(),
                        why,
                        seat: Some(seat),
                        dispatch_id: None,
                    },
                ),
            }
        }
        ClientMessage::TerminalPause { paused } => {
            if let Some(viewing) = terminal.viewing.as_mut() {
                viewing.paused = paused;
                if !paused {
                    // **A resume is a fresh repaint**: the frames the pause
                    // dropped are not replayed, so the client is told where
                    // the screen is now and continues from there.
                    let (repaint, seq) = viewing.entry.terminal.repaint_and_seq();
                    viewing.last_seq = seq.saturating_sub(1);
                    send_terminal_view(socket, viewing, &repaint)?;
                }
            }
            Ok(())
        }
        ClientMessage::TerminalControl { seat, id, take } => {
            let attached = terminal
                .viewing
                .as_ref()
                .is_some_and(|viewing| viewing.seat == seat && viewing.id == id);
            if !attached {
                // **A take that does not land is answered.** The bar drew the
                // role as the person's, and a silent drop would leave it
                // claiming one the server never gave.
                return send(
                    socket,
                    ServerMessage::Error {
                        what: "terminal_control".to_owned(),
                        why: "this connection is not viewing that terminal".to_owned(),
                        seat: Some(seat),
                        dispatch_id: None,
                    },
                );
            }
            if take {
                // **A parked hand-off does not close the take.** A park opens
                // the surface as a viewer rather than handing out the
                // keyboard, so the person reads it, takes control and types.
                // The terminal is resolved by id here, so a shell replaced
                // under a stale viewing is refused instead of handing out a
                // role no push could reach.
                if let Err(why) = state.surface.take_terminal_control(&seat, id, me) {
                    return send(
                        socket,
                        ServerMessage::Error {
                            what: "terminal_control".to_owned(),
                            why,
                            seat: Some(seat),
                            dispatch_id: None,
                        },
                    );
                }
                // **The connection now owns the role**, so a socket that dies
                // without lowering gives the keyboard back.
                let held = terminal.viewing.as_ref().map(|viewing| viewing.entry.clone());
                if let Some(entry) = held {
                    terminal.role = Some((entry, me));
                }
            } else if let Some(viewing) = terminal.viewing.as_ref()
                && viewing.entry.release_control(me)
            {
                terminal.role = None;
            }
            Ok(())
        }
        ClientMessage::TerminalClose { seat, id } => {
            match state.surface.terminal_close(&seat, id) {
                Ok(()) => {
                    terminal.viewing = None;
                    Ok(())
                }
                Err(why) => send(
                    socket,
                    ServerMessage::Error {
                        what: "terminal_close".to_owned(),
                        why,
                        seat: Some(seat),
                        dispatch_id: None,
                    },
                ),
            }
        }
        ClientMessage::BrowserDetach => {
            // **Lowering is a detach.** It takes this viewer's count off the
            // profile it was on, so the idle clock can release it and no
            // phantom viewer keeps the profile warm.
            if let Some(host) = state.browser_host.as_ref() {
                host.detach(me).await;
            }
            *viewing = None;
            Ok(())
        }
        ClientMessage::BrowserInput { seq, event } => {
            let (Some(host), Some(viewing)) = (state.browser_host.as_ref(), viewing.as_ref())
            else {
                // **A gesture from a connection with no attach is answered.**
                // A surface can read as live over a page no gesture can
                // reach, and dropping these in silence was that state with no
                // trace anywhere.
                let why = "this connection has no browser attached";
                if !discrete_gesture(&event) {
                    return Ok(());
                }
                tracing::debug!(
                    event_name = "browser_input_unattached",
                    viewer = me,
                    has_browser = state.browser_host.is_some(),
                    reason = why,
                    gesture = gesture_kind(&event),
                    text_chars = text_chars(&event),
                    "a gesture arrived from a connection with no attached tab",
                );
                return send(
                    socket,
                    ServerMessage::Error {
                        what: "browser_input".to_owned(),
                        why: why.to_owned(),
                        seat: None,
                        dispatch_id: None,
                    },
                );
            };
            match host.input(&viewing.key, viewing.tab, me, seq, &event).await {
                Ok(()) => Ok(()),
                Err(why) => {
                    // **The fate of a gesture that never reached the page.**
                    // The client logs the send, and this is the line that
                    // says it was refused, and why, with the profile, tab and
                    // viewer it was refused for.
                    if discrete_gesture(&event) {
                        // **The kind, never the payload.** This browser signs
                        // people in, so a typed text is a password as often as
                        // not; the log says how many characters were refused
                        // and not which.
                        tracing::debug!(
                            event_name = "browser_input_refused",
                            profile = %viewing.key,
                            tab = viewing.tab,
                            viewer = me,
                            reason = %why,
                            gesture = gesture_kind(&event),
                            text_chars = text_chars(&event),
                            "a gesture was refused before it reached the page",
                        );
                    }
                    send(
                        socket,
                        ServerMessage::Error {
                            what: "browser_input".to_owned(),
                            why,
                            seat: None,
                            dispatch_id: None,
                        },
                    )
                }
            }
        }
        ClientMessage::BrowserFileAnswer { id, files } => {
            let (Some(host), Some(viewing)) = (state.browser_host.as_ref(), viewing.as_ref())
            else {
                return Ok(());
            };
            // **Only the controller answers the ask it was shown.** The id
            // must be the profile's outstanding one too: a stale answer -
            // from a superseded dialog, or from a surface that has since
            // been replaced - would otherwise write bytes and cancel a
            // chooser that belongs to someone else.
            let controlling = viewing.view.borrow().controller == Some(me);
            let outstanding = viewing.files.borrow().as_ref().map(|ask| ask.id) == Some(id);
            if !controlling || !outstanding {
                return send(
                    socket,
                    ServerMessage::Error {
                        what: "browser_file_answer".to_owned(),
                        why: "this viewer is not the file chooser's to answer".to_owned(),
                        seat: None,
                        dispatch_id: None,
                    },
                );
            }
            let files = files
                .into_iter()
                .map(|file| {
                    let name = file.name;
                    base64::engine::general_purpose::STANDARD
                        .decode(file.data)
                        .map(|bytes| forge_primitives::browser::BrowserUpload { name, bytes })
                })
                .collect::<Result<Vec<_>, _>>();
            let files = match files {
                Ok(files) => files,
                Err(why) => {
                    return send(
                        socket,
                        ServerMessage::Error {
                            what: "browser_file_answer".to_owned(),
                            why: format!("a file answer's bytes are not base64: {why}"),
                            seat: None,
                            dispatch_id: None,
                        },
                    );
                }
            };
            match host.answer_files(&viewing.key, viewing.tab, id, files).await {
                Ok(()) => Ok(()),
                Err(why) => send(
                    socket,
                    ServerMessage::Error {
                        what: "browser_file_answer".to_owned(),
                        why,
                        seat: None,
                        dispatch_id: None,
                    },
                ),
            }
        }
        ClientMessage::BrowserControl { take } => {
            let (Some(host), Some(viewing)) = (state.browser_host.as_ref(), viewing.as_ref())
            else {
                // **A take that does not land is answered.** The person asked
                // for the role and the page drew it as theirs; a silent drop
                // left the bar claiming a role the server never gave.
                let why = "this connection has no browser attached";
                tracing::debug!(
                    event_name = "browser_control_unattached",
                    viewer = me,
                    take,
                    has_browser = state.browser_host.is_some(),
                    reason = why,
                    "a controller change arrived from a connection with no attached tab",
                );
                return send(
                    socket,
                    ServerMessage::Error {
                        what: "browser_control".to_owned(),
                        why: why.to_owned(),
                        seat: None,
                        dispatch_id: None,
                    },
                );
            };
            let (key, tab) = (viewing.key.clone(), viewing.tab);
            let outcome = if take {
                host.take_control(&key, tab, me).await
            } else {
                host.release_control(&key, tab, me).await;
                Ok(())
            };
            match outcome {
                Ok(()) => {
                    // **A release is recorded by the service**, which knows
                    // whether it actually held the role; the connection says
                    // nothing about it, so a release that held nothing is
                    // never claimed as a role that moved.
                    if take {
                        tracing::debug!(
                            event_name = "browser_control",
                            profile = %key,
                            tab,
                            viewer = me,
                            landed = true,
                            "the controller role moved",
                        );
                    }
                    Ok(())
                }
                Err(why) => {
                    tracing::debug!(
                        event_name = "browser_control",
                        profile = %key,
                        tab,
                        viewer = me,
                        take,
                        landed = false,
                        reason = %why,
                        "a controller change was refused",
                    );
                    send(
                        socket,
                        ServerMessage::Error {
                            what: "browser_control".to_owned(),
                            why,
                            seat: None,
                            dispatch_id: None,
                        },
                    )
                }
            }
        }
        ClientMessage::BrowserNav { back } => {
            let (Some(host), Some(viewing)) = (state.browser_host.as_ref(), viewing.as_ref())
            else {
                return Ok(());
            };
            let (key, id, tab) = (viewing.key.clone(), viewing.id, viewing.tab);
            match host.nav(&key, tab, me, back).await {
                Ok(nav) => send(
                    socket,
                    ServerMessage::BrowserNavState {
                        id,
                        tab,
                        can_back: nav.can_back,
                        can_forward: nav.can_forward,
                    },
                ),
                Err(why) => send(
                    socket,
                    ServerMessage::Error {
                        what: "browser_nav".to_owned(),
                        why,
                        seat: None,
                        dispatch_id: None,
                    },
                ),
            }
        }
        ClientMessage::BrowserTabs { seat, reply_to } => {
            // **The ask is the subscription**: the answer names the rows as
            // they stand now, and the connection follows the same watch from
            // here on, so the strip costs one read rather than a poll.
            let Some(host) = state.browser_host.as_ref() else {
                let why = "this server has no browser to list".to_owned();
                return answer_ask(socket, reply_to, "browser_tabs", Err(why));
            };
            match host.tabs(&seat).await {
                Ok(list) => {
                    // The stream is subscribed before the answer goes out, so
                    // a change landing between the two is pushed rather than
                    // lost.
                    match host.tab_stream(&seat).await {
                        Ok(stream) => *tabs = Some(stream),
                        Err(why) => {
                            tracing::debug!(
                                event_name = "browser_tab_stream_failed",
                                seat = %seat.display(),
                                %why,
                                "a tab list was read but its stream could not be followed",
                            );
                        }
                    }
                    answer_ask(socket, reply_to, "browser_tabs", Ok(json!({ "tabs": list })))
                }
                Err(why) => answer_ask(socket, reply_to, "browser_tabs", Err(why)),
            }
        }
        ClientMessage::BrowserResize { width, height, scale } => {
            // **The role owns the page's layout, or the tab's longest watcher
            // while nobody holds it**, and the service is what knows whose it
            // is: another viewer's window is dropped rather than moving the
            // page under the one driving it.
            let (Some(host), Some(viewing)) = (state.browser_host.as_ref(), viewing.as_ref())
            else {
                return Ok(());
            };
            let (key, tab) = (viewing.key.clone(), viewing.tab);
            host.resize(&key, tab, me, width, height, scale).await;
            Ok(())
        }
        ClientMessage::ClientPerf { records } => {
            // **A page's own instrument, not forge's health**: a batch that
            // could not be written is one client's lost diagnostic, so it is
            // read at `debug` and names where it went. The batch goes to the
            // log's one writer, which bounds what a slow disk can queue and
            // keeps arrival order; the loop does not wait for it, because a
            // page flushes its records on its own clock and a disk that is
            // slow behind a loaded box must not stop this connection's
            // keepalive.
            let count = records.len();
            if count > crate::perf_log::MAX_PERF_BATCH_RECORDS {
                tracing::debug!(
                    event_name = "client_perf_write_dropped",
                    client = me,
                    records = count,
                    cap = crate::perf_log::MAX_PERF_BATCH_RECORDS,
                    "a client's perf batch was dropped: it carries more records than one batch \
                     holds",
                );
            } else if !crate::perf_log::enqueue(records) {
                tracing::debug!(
                    event_name = "client_perf_write_dropped",
                    client = me,
                    records = count,
                    "a client's perf batch was dropped: the log's writer is at its bound",
                );
            }
            Ok(())
        }
        ClientMessage::Unsubscribe { what } => {
            // No answer: the client asked to stop hearing, and there is
            // nothing to say back.
            //
            // ONE entry, because `subscribe` added one. `retain` would drop
            // every copy, so a client that subscribed twice and unsubscribed
            // once would leave a watch entry the client no longer counts,
            // and the seat's frames would keep arriving for nothing.
            //
            // **The showing is not the subscription's to end**: a client that
            // drops a seat still showing it sends `Showing { seat: null }` or
            // closes, and that is what detaches it.
            // **One release gives back one want, the oldest outstanding.**
            // The wire's unsubscribe names a subject, not a subscription, and
            // the client pairs answers oldest-first, so an in-flight read -
            // the oldest unanswered ask for the subject - is what a release
            // takes first: the read ends, its ask is answered, and exactly
            // its own hold comes back. A completed subscription of the same
            // subject stays watched (tests/transport.rs
            // `a_release_during_a_review_read_ends_it...` pins that a
            // matching read ends while an older completed copy is already
            // gone by then).
            if reads.one.as_ref().is_some_and(|read| read.subject == what) {
                let released_session = matches!(what, Subject::Session(_));
                let read = reads.one.take();
                watching.reading.remove(&what);
                if let Subject::Session(slot) = &what {
                    holds.give_back(slot);
                    if !watches_session(watching, slot)
                        && let Some(dropped) = settles.pending.remove(slot)
                        && !dropped.is_empty()
                    {
                        dropped.log_capped(slot);
                        tracing::debug!(
                            event_name = "settled_turns_pending_dropped",
                            slot = %slot.display(),
                            dropped = dropped.len(),
                            "updates held behind a settled-turn delta were dropped when the \
                             seat's read was released with no subscription left",
                        );
                    }
                }
                send(socket, released_subscribe(&what))?;
                // A delta whose outcome was deferred behind this read still
                // owns its seat's in-flight mark: clear it and release the
                // updates held behind it through the normal path, so no seat
                // stays buffered for a read that was released.
                if let Some(read) = read {
                    let Reading { frames, deferred, .. } = read;
                    for outcome in deferred {
                        deliver_settle_outcome(
                            socket,
                            state,
                            watching,
                            held,
                            seal_pending,
                            settles,
                            outcome,
                        )
                        .await?;
                    }
                    // **A released SESSION read's captured frames still go out
                    // when a remaining watched subject covers them**, the same
                    // rule the refusal path keeps. A non-session read (Home,
                    // Board) forwarded its frames live while the read ran, so
                    // replaying them here would duplicate every one.
                    if released_session {
                        for frame in frames {
                            if watching.subjects.iter().any(|held| held.covers(&frame.update)) {
                                pump_update(
                                    socket,
                                    state,
                                    watching,
                                    held,
                                    seal_pending,
                                    settles,
                                    frame,
                                )
                                .await?;
                            }
                        }
                    }
                }
                return Ok(());
            }
            if let Some(at) = watching.subjects.iter().position(|held| held == &what) {
                watching.subjects.remove(at);
                // **The patch base goes with the last hold.** A subject this
                // connection still watches somewhere keeps its record and any
                // pending mark; one it no longer watches a single copy of has
                // no store to patch, so its base goes - or a seat resumed
                // mid-coalesce could be re-encoded and sent a patch for a
                // subscription this connection released.
                if !watching.subjects.iter().any(|held| held == &what) {
                    watching.streams.remove(&what);
                    watching.reading.remove(&what);
                    if watching.dirty.remove(&what) && watching.dirty.is_empty() {
                        watching.patches_due = None;
                    }
                }
                if let Subject::Session(slot) = &what {
                    // Only a hold THIS connection took is given back here,
                    // for the same reason the clean-up gives back only those:
                    // a count decremented twice is another viewer's seat, and
                    // **one release gives back exactly one hold**.
                    holds.give_back(slot);
                    // **A seat with no remaining session subscription keeps
                    // no buffered updates**: the delta they waited behind will
                    // not be sent to a connection that stopped watching the
                    // seat. An in-flight build's outcome still lands and
                    // clears its mark.
                    if !subscribed_session(watching, slot)
                        && let Some(dropped) = settles.pending.remove(slot)
                        && !dropped.is_empty()
                    {
                        dropped.log_capped(slot);
                        tracing::debug!(
                            event_name = "settled_turns_pending_dropped",
                            slot = %slot.display(),
                            dropped = dropped.len(),
                            "updates held behind a settled-turn delta were dropped when the \
                             seat's last subscription was released",
                        );
                    }
                }
                return Ok(());
            }
            // **With nothing completed and no read, one queued ask is what
            // this release gives back** - the oldest, the first matching in
            // the deque - and it is answered in its turn by the drain: an ask
            // left answering nothing would strand the client's oldest-first
            // bookkeeping. **Later asks for the subject are other wants the
            // client still holds** and stay queued to be served. The
            // withdrawn ask keeps its place rather than answering here: the
            // asks ahead of it are still waiting, and the client would take
            // this refusal as theirs.
            let mut withdrawn = false;
            let mut kept = std::collections::VecDeque::with_capacity(reads.waiting.len());
            while let Some(entry) = reads.waiting.pop_front() {
                match entry {
                    Queued::Ask(_, ClientMessage::Subscribe { what: queued, .. })
                        if queued == what && !withdrawn =>
                    {
                        kept.push_back(Queued::Withdrawn(what.clone()));
                        withdrawn = true;
                    }
                    other => kept.push_back(other),
                }
            }
            reads.waiting = kept;
            Ok(())
        }
        ClientMessage::Showing { seat } => set_showing(socket, state, watching, seat),
        ClientMessage::VaultEnrolmentClaim { enrolment, purpose } => {
            // **A claim is checked against the store, never trusted as
            // stated.** A matched row marks the connection even when the
            // session is locked and holds no token: the next rotation reaches
            // it, and refusing a claim for a locked session would drop every
            // rotation for the common locked-then-unlocked start. A matched
            // claim that has a token is handed it now. A refused one is
            // silence: the client's next start falls back to the password.
            if let Some(claim) = state.surface.vault_enrolment_claim(&enrolment, &purpose) {
                // The workspace matched this id to its vault row; the id is
                // what each later rotation's re-check names.
                watching.vault_claimant = Some(enrolment.trim().to_owned());
                if let Some(refresh_token) = claim.refresh_token {
                    send(
                        socket,
                        ServerMessage::Update {
                            update: Box::new(SessionUpdate::VaultRotated {
                                refresh_token: refresh_token.to_string(),
                            }),
                            seq: None,
                            span: 1,
                        },
                    )?;
                }
            }
            Ok(())
        }
        // **The peer's own liveness probe, answered here rather than by the
        // core.** Any inbound frame is proof the peer is reading, so this
        // costs the workspace nothing; the reply is what lets a client with
        // no other traffic tell a live link from a half-open one.
        ClientMessage::Ping => send(socket, ServerMessage::Pong),
    }
}

/// The answer a subscribe owes when the subject it named was released before
/// any read for it could land.
fn released_subscribe(what: &Subject) -> ServerMessage {
    ServerMessage::Error {
        what: "subscribe".to_owned(),
        why: forge_primitives::wire::RELEASED_BEFORE_ANSWER.to_owned(),
        seat: match what {
            Subject::Session(slot) => Some(slot.clone()),
            _ => None,
        },
        dispatch_id: None,
    }
}

/// Move this connection's shown seat, spending exactly what that showing earns.
///
/// **Attach is what clears the diamond and the failure mark, so it follows the
/// screen rather than the subscription**: a client keeps every visited seat
/// subscribed, and spending on that would clear marks nobody looked at. The
/// answer is whether anything was spent, which is what the home it holds is
/// owed a re-encode for.
fn set_showing<S>(
    socket: &mut ClientSocket<S>,
    state: &Arc<TransportState>,
    watching: &mut Watching,
    seat: Option<SessionSlot>,
) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin,
{
    if watching.showing == seat {
        return Ok(());
    }
    if watching.showing_attached {
        if let Some(previous) = watching.showing.as_ref() {
            Live::lock(&state.live).detach(previous);
        }
        watching.showing_attached = false;
    }
    let Some(next) = seat else {
        watching.showing = None;
        socket.note_showing(None);
        return Ok(());
    };
    // **A showing spends nothing until the seat is actually watched.** A
    // frame naming a slot this connection never subscribed would otherwise
    // clear a diamond, a failure mark and a durable death trace with no read
    // of that seat served - and the pairing half may arrive first, so the
    // showing is remembered and the subscribe that completes it spends.
    let watched = watching
        .subjects
        .iter()
        .any(|held| matches!(held, Subject::Session(slot) if slot == &next));
    watching.showing = Some(next.clone());
    socket.note_showing(Some(&next));
    if watched {
        spend_showing(state, watching, &next);
    }
    Ok(())
}

/// Spend what showing `slot` earns: its diamond, its failure mark and its
/// death trace, and the home patch a spent mark owes.
///
/// **Called once per showing, from whichever half completes the pair.**
fn spend_showing(state: &Arc<TransportState>, watching: &mut Watching, slot: &SessionSlot) {
    let failed = state.surface.failed_turn(slot);
    // The seat's own snapshot was encoded before this, so the failure a death
    // left on its row is drawn by the read that spends it.
    let death = state.surface.seat_shown(slot);
    let spent = Live::lock(&state.live).attach(slot, failed) || death;
    watching.showing_attached = true;
    if spent {
        // **The cleared marks are a patch, not a re-sent home.** What moved is
        // the row's diamond and its failure mark, and the record diff carries
        // exactly those; a whole snapshot for two fields was the beat this
        // cut deletes.
        watching.mark_dirty(Subject::Home, Instant::now());
    }
}

/// The next number for a connection, unique for the process's life.
///
/// A take belongs to the connection it started on, so the number is what
/// both halves of that routing name: the transport stamps it on
/// `dictate_stream` and `dictate_stop`, the core echoes it on the take's
/// updates, and a connection forwards only what carries its own. Minted
/// process-wide rather than per transport so two servers in one process -
/// a test's, a scratch instance beside the real one - cannot hand the same
/// number to different connections.
fn mint_connection_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Whether one gesture is worth its own record: **a pointer move and a
/// wheel are streams**, so their refusal is the click's that follows and
/// logging every one would bury the answer in it.
fn discrete_gesture(event: &BrowserInputEvent) -> bool {
    !matches!(
        event,
        BrowserInputEvent::Mouse { action: MouseAction::Move, .. }
            | BrowserInputEvent::Wheel { .. }
    )
}

/// The gesture's kind, for a record that names what was refused without
/// carrying it. **A typed text is never logged**, only how long it was.
fn gesture_kind(event: &BrowserInputEvent) -> &'static str {
    match event {
        BrowserInputEvent::Mouse { action: MouseAction::Press, .. } => "mouse press",
        BrowserInputEvent::Mouse { action: MouseAction::Release, .. } => "mouse release",
        BrowserInputEvent::Mouse { action: MouseAction::Move, .. } => "mouse move",
        BrowserInputEvent::Wheel { .. } => "wheel",
        BrowserInputEvent::Key { down: true, .. } => "key down",
        BrowserInputEvent::Key { down: false, .. } => "key up",
        BrowserInputEvent::Text { .. } => "text",
    }
}

/// How many characters a refused text carried, and nothing of what they were.
fn text_chars(event: &BrowserInputEvent) -> Option<usize> {
    match event {
        BrowserInputEvent::Text { text } => Some(text.chars().count()),
        _ => None,
    }
}

/// The frames a range ask is answered with once the seat's own window has shed
/// them: the conversation's own rows, numbered to END at the range's end.
///
/// **What a frame was numbered is minted in memory and written down nowhere.**
/// So a range that reaches past the window takes the transcript's newest rows -
/// the stretch the client is reading, read back off the file - and numbers them
/// so the last one is the ask's own end: the client resumes exactly where it
/// was reading rather than asking again for a stretch that can never arrive,
/// and the numbers it holds stay the numbers of one sequence rather than
/// restarting at one.
async fn transcript_frames(
    state: &TransportState,
    slot: &SessionSlot,
    cwd: &Path,
    from: u64,
    to: u64,
) -> Vec<SeatFrameWire> {
    if to < from {
        return Vec::new();
    }
    let want = (to - from).saturating_add(1);
    let reads = Arc::clone(&state.conversation_reads);
    let seat = slot.clone();
    let cwd = cwd.to_owned();
    // A whole-file read, because the call is the cold path: the seat's window
    // is what answers a repair until it has shed the frames, and this is what
    // is left when it has. **One parse answers the burst**: a return asks
    // range after range and an unchanged transcript is served from the read
    // the first ask took (`ConversationReadCache::shared`), not from disk
    // again.
    let Ok(Some(read)) = tokio::task::spawn_blocking(move || reads.shared(&seat, &cwd)).await
    else {
        return Vec::new();
    };
    let rows = &read.messages;
    let kept = u64::try_from(rows.len()).unwrap_or(u64::MAX).min(want);
    let first = to.saturating_add(1).saturating_sub(kept);
    // A repaired frame is served like every other one (#2374): the transcript
    // keeps the record whole, and the client gets the same bound a page gets.
    let cap = state.surface.tool_record_cap_bytes();
    rows.iter()
        .skip(rows.len().saturating_sub(usize::try_from(kept).unwrap_or(usize::MAX)))
        .enumerate()
        .map(|(at, msg)| {
            let mut msg = msg.clone();
            cap_message_record(&mut msg, cap, slot);
            SeatFrameWire {
                seq: first.saturating_add(u64::try_from(at).unwrap_or(u64::MAX)),
                update: SessionUpdate::ChatAppended { key: slot.clone(), source: None, msg },
            }
        })
        .collect()
}

/// Whether this connection is one of an update's readers.
///
/// Every `Dictate*` update about a take belongs to the connection that
/// started it, so a connection hears its own take and no other's - and an
/// in-process take, whose updates carry no connection at all,
/// is nobody's on the socket. Every other update keeps the watch rule
/// alone.
fn ours_to_hear(update: &SessionUpdate, me: u64) -> bool {
    // **The take family is asked for, not matched again.** `take_initiator`
    // is the one list; a variant added there is routed and gated in the same
    // edit, which is what keeps another client's take off this connection.
    update.take_initiator().is_none_or(|initiator| initiator == Some(me))
}

/// Whether no seal is still waiting to be written.
///
/// Answers `true` when nothing is pending, and clears the receiver once it
/// reports the seal's flush reached the wire. A closed one is the writer
/// gone - the connection is ending, and there is no order left to keep.
fn seal_written(pending: &mut Option<oneshot::Receiver<()>>) -> bool {
    let Some(done) = pending else {
        return true;
    };
    match done.try_recv() {
        Ok(()) | Err(oneshot::error::TryRecvError::Closed) => {
            *pending = None;
            true
        }
        Err(oneshot::error::TryRecvError::Empty) => false,
    }
}

/// Whether this connection forwards one update.
///
/// **A take's own news reaches its connection through the dictate
/// subscription.** The reader may be on another seat while their recording
/// runs, and the fold that draws the take - and the end settling it - is
/// this connection's: without a subscription of its own the record would go
/// on drawing a recording that is over (#1880). That is why the client takes
/// the subscription eagerly at open, beside its seat subscriptions; once it
/// holds one, the ordinary watch rule carries the take, and a seat no longer
/// carries it at all.
fn forwards(update: &SessionUpdate, watched: &[Subject], me: u64, rotation_visible: bool) -> bool {
    vault_rotated_visible(update, rotation_visible)
        && ours_to_hear(update, me)
        && watched.iter().any(|what| what.covers(update))
}

/// **A rotation is only an enrolled client's news.** The frame carries the
/// refresh token, so a connection that has not proved it holds an enrolment
/// is never written one - whatever it subscribes to.
fn vault_rotated_visible(update: &SessionUpdate, rotation_visible: bool) -> bool {
    rotation_visible || !matches!(update, SessionUpdate::VaultRotated { .. })
}

/// Whether a rotation may be written to this connection now: it must have
/// claimed, and the store must still hold that enrolment's vault row.
///
/// **The claim is re-checked at delivery, not trusted from claim time.** A
/// revocation edits or drops the store row and tells the transport nothing,
/// so a claim captured once would keep writing the live token down the
/// revoked device's open connection until it reconnected.
fn rotation_reaches(state: &TransportState, watching: &Watching) -> bool {
    watching.vault_claimant.as_deref().is_some_and(|id| state.surface.vault_claim_holds(id))
}

#[cfg(test)]
mod vault_claim_tests {
    use super::*;

    /// **A rotation never reaches an unclaimed connection**, and every other
    /// vault frame crosses either way: a lock is every view's news.
    #[test]
    fn a_rotation_is_only_an_enrolled_connections_news() {
        let rotated = SessionUpdate::VaultRotated { refresh_token: "next".to_owned() };
        assert!(!vault_rotated_visible(&rotated, false), "an unclaimed connection hears nothing");
        assert!(vault_rotated_visible(&rotated, true), "a claimed one hears it");

        let lock = SessionUpdate::VaultLockChanged { locked: true };
        assert!(vault_rotated_visible(&lock, false), "a lock reaches every view");
    }
}

/// The update as it crosses to a client.
///
/// **A seat's transcript never rides an update to a client.** The two
/// variants that carry one are the session task's seed for the transport's
/// own copy, and a client answers them with a READ - the subscribe snapshot's
/// windowed `conversation` and `more` above it (the client's own `REPLACES`
/// list says so, `client/src/session/apply.ts`) - rather than drawing what
/// they carry. So the message list is emptied here, at the one place an
/// update becomes something a client hears; what stays is the seat's session
/// facts.
///
/// **The bound has to be the frame's, not the window's.** A window is bounded
/// by the ceilings a seat keeps it in (frames and bytes, the module beside
/// the task), and those are a seat's own business: what a live 2.5GiB seat's
/// resume did to a connection (#2150) was ride one `Connected` as a single
/// 2.46GiB frame, refused at the 256MiB one the client's socket carries
/// (`MAX_FRAME_BYTES`, client/src-tauri/socket.rs). What a client reads
/// instead is a page, and a page is bounded by turns on top of whatever the
/// window holds (twenty a subscribe, twenty a `more`), so its size leans on
/// that frame cap rather than sitting orders under it. A frame whose size
/// does not depend on the conversation's size is the only one that holds
/// whatever the seat weighs.
fn for_a_client(mut update: SessionUpdate, cap: usize) -> SessionUpdate {
    match &mut update {
        SessionUpdate::Connected { history, .. }
        | SessionUpdate::SessionReplaced { history, .. } => history.clear(),
        // **A live frame draws what a reload draws** (#2374): a record is
        // bounded on its way to a client wherever it comes from, or an
        // over-cap edit draws its hunks live and the marker after a switch.
        SessionUpdate::ChatAppended { msg, key, .. } => cap_message_record(msg, cap, key),
        _ => {}
    }
    update
}

/// The frames a subscribe read out of the stream it replaced: filtered for
/// this connection, and bounded like every other path to a client (#2374).
fn forward_queued(
    state: &TransportState,
    frames: Vec<SeatUpdate>,
    watched: &[Subject],
    me: u64,
    rotation_visible: bool,
) -> Vec<SeatUpdate> {
    let cap = state.surface.tool_record_cap_bytes();
    frames
        .into_iter()
        .filter(|frame| forwards(&frame.update, watched, me, rotation_visible))
        .map(|frame| SeatUpdate {
            seq: frame.seq,
            epoch: frame.epoch,
            update: Arc::new(for_a_client(Arc::unwrap_or_clone(frame.update), cap)),
        })
        .collect()
}

/// Whether a home subscriber hears this frame only to have it forwarded.
///
/// **Delivery and the dirty mark are different questions.** The vault
/// consumer reads these two frames on its own, so a home subscriber must
/// still hear them (`Subject::Home::covers`); but the enrolment list and the
/// lock state left the home read with the settings page's residue, so no
/// field of its answer moves with either and forwarding one must not buy a
/// whole home re-encode.
fn home_forwards_only(update: &SessionUpdate) -> bool {
    matches!(
        update,
        SessionUpdate::VaultLockChanged { .. } | SessionUpdate::BiometricEnrolmentsChanged { .. }
    )
}

/// Which of this connection's watched records the frame can have moved.
///
/// **A seat is dirtied only by what its own frames do not carry**: its
/// conversation, asks and working row reach the client as frames and are
/// applied there, and re-encoding the seat record per token append would be
/// the read this cut deletes. Its record's four slices have no frame at all
/// (`SEAT_PATCH_FIELDS`), so those are what [`seat_slices_moved`] watches.
/// **A take's own frames are its deltas and dirty nothing; its LANDING is
/// different** - the seat's composer notice is a record slice, and the
/// landing frame reaches only the connection that dictated - so a landed take
/// dirties its seat and crosses to the others as a patch.
fn mark_patches(
    surface: &ViewSurface,
    watching: &mut Watching,
    update: &SessionUpdate,
    at: Instant,
) {
    // **A read in flight counts as watched here.** The first subscribe of a
    // subject pushes it onto `subjects` only when its answer is written, so a
    // subject being read for the first time is invisible to a mark that only
    // walked that list - which is the window an update landing during the
    // read has to be caught in.
    let mut watching_now: Vec<Subject> = watching.subjects.clone();
    for held in &watching.reading {
        if !watching_now.contains(held) {
            watching_now.push(held.clone());
        }
    }
    for subject in watching_now {
        let dirty = match &subject {
            Subject::Dictate => false,
            Subject::Session(seat) => {
                let held = watching.streams.get_mut(&subject);
                seat_slices_moved(surface, seat, held, update)
            }
            Subject::Home if home_forwards_only(update) => false,
            subject => subject.covers(update),
        };
        if dirty {
            watching.mark_dirty(subject, at);
        }
    }
}

/// Whether `update` can have moved one of `seat`'s record slices that no
/// frame carries.
///
/// **The four slices have their own movers, and one of them is the seat's
/// own frame.** `diff` and the review placements ride `WorkChanged`; the
/// review rows ride a review turn's tally (`ReviewActivityNotice`) and a
/// review store write (`ReviewsChanged`); `/resume`'s list rides another
/// non-thread session's occupant and the boot catalog; `composer` rides
/// `MachineTurn`, the resolved machine the handoff and a compaction both
/// feed, a landed take's words, and the send that spends them. A variant
/// that carries none of them leaves the seat alone, which is what keeps a
/// token append from buying a seat encode.
fn seat_slices_moved(
    surface: &ViewSurface,
    seat: &SessionSlot,
    held: Option<&mut StreamRecord>,
    update: &SessionUpdate,
) -> bool {
    match update {
        // The seat's own resolved composer, which no frame states.
        SessionUpdate::MachineTurn { key, .. } if key == seat => true,
        // **A landing is the seat's unsent words moving.** The landing frame
        // reaches only the connection that dictated; the words themselves are
        // the seat's, and #1360 re-hands them to any page that reads it. A
        // page that reconnected before the landing heard nothing at all, and
        // the words waited for a whole read that might never come - the next
        // prompt sent on the seat discards them. Only a LANDING moves the
        // record: a cancel or a refusal writes no words.
        SessionUpdate::DictateEnded { key, outcome: DictateOutcome::Landed { .. }, .. }
            if key == seat =>
        {
            true
        }
        // **A send takes those words away, and the record copy is shared.**
        // The frame reaches every seat subscriber, but another page draws
        // the notice from the RECORD it holds, so a seat carrying one must
        // be patched when a prompt or a dock answer spends it. The fold is
        // the spend's only writer, and the coalesced re-read this mark buys
        // runs after it. A seat carrying no notice moves nothing.
        SessionUpdate::ChatAppended {
            key,
            source: Some(forge_workspace::PromptSource::You),
            ..
        } if key == seat => match held {
            Some(record) => notice_stands(&record.projection, None),
            None => true,
        },
        SessionUpdate::PendingInteractionResolved { key, answered_with: Some(words), .. }
            if key == seat =>
        {
            match held {
                Some(record) => notice_stands(&record.projection, Some(words)),
                None => true,
            }
        }
        // The review rows: a turn's tally lands on the seat that owns the
        // reviewed scope - its branch or its own tree - and the notice is
        // its only announcement.
        SessionUpdate::ReviewActivityNotice { key, .. } if key == seat => true,
        // **A client's own review write, which answers only its writer.**
        // The scope names the seats that draw it: a tree scope spells one
        // seat's tree outright, and a branch scope is every seat whose
        // record reads that branch's rows.
        SessionUpdate::ReviewsChanged { project, branch } => {
            if seat.project() != project {
                false
            } else if forge_primitives::review::is_tree_scope(branch) {
                forge_primitives::review::tree_scope_ref(seat) == *branch
            } else {
                match held {
                    // The record's review rows live under its branch, and a
                    // seat with no branch reads the empty scope - the same
                    // key its rows are written under.
                    Some(held) => held
                        .stamp
                        .as_ref()
                        .is_some_and(|stamp| stamp.branch.as_deref().unwrap_or("") == branch),
                    // A read in flight holds no stamp yet, and its answer was
                    // encoded before this write: the mark is kept and the
                    // patch diffs against the answer once it seeds.
                    None => true,
                }
            }
        }
        // **The branch layer and the uncommitted tree are what make the
        // diff and the tree placements stale, and no frame carries either as
        // the record states it.** A branch move, a landed base fetch, a
        // checkout and a file moving under an anchor all ride this frame, so
        // each one re-reads the seat; the PR row and the issues a PR closes
        // ride it too and are drawn from the frame, so they alone leave the
        // seat alone.
        SessionUpdate::WorkChanged { key, work, git, .. } if key == seat => {
            let moved_stamp = BranchStamp::of(work, git);
            // No base to compare against - the subject's first read is still
            // in flight - so the frame is treated as a move and the patch the
            // seed owes is diffed against the answer instead.
            let Some(held) = held else { return true };
            let moved = held.stamp.as_ref() != Some(&moved_stamp);
            held.stamp = Some(moved_stamp);
            moved
        }
        // **An orchestrator's `/resume` list is the project's catalog group.** The
        // mirror that fills it runs for a non-thread session's occupant
        // change, so another seat's connect moves this seat's list - and so
        // does the boot scan landing, which switches the list from a
        // directory scan to the catalog.
        SessionUpdate::CatalogLoaded => seat.is_orchestrator(),
        SessionUpdate::Connected { key, cwd, .. }
        | SessionUpdate::SessionReplaced { key, cwd, .. } => {
            key != seat
                && seat.is_orchestrator()
                && surface.threads().lookup(key).is_none()
                && surface.cwd_for_session(seat).is_some_and(|tree| tree == Path::new(cwd))
        }
        // **A fresh session becomes a jump at its first transcript, not at
        // its connect.** The catalog's row is filtered out until the file
        // exists, so the list gains a row when the other session first
        // writes a turn - the one frame a new occupant cannot supply, since
        // a connected-but-silent session is not resumable.
        SessionUpdate::TurnComplete { key, .. }
        | SessionUpdate::TurnCancelled { key }
        | SessionUpdate::TurnError { key, .. } => {
            key != seat
                && seat.is_orchestrator()
                && surface.threads().lookup(key).is_none()
                && surface.cwd_for_session(seat).is_some_and(|cwd| {
                    surface.cwd_for_session(key).as_deref() == Some(cwd.as_path())
                })
        }
        _ => false,
    }
}

/// Whether the held seat projection was carrying a composer notice - and,
/// when `words` is named, a notice carrying exactly those words. The send
/// can only move what is there; a seat whose projection predates the notice
/// is still marked, because the read-in-flight case has no base to compare.
fn notice_stands(projection: &serde_json::Value, words: Option<&str>) -> bool {
    let Some(notice) = projection.get("composer").and_then(|composer| composer.get("notice"))
    else {
        return false;
    };
    if notice.is_null() {
        return false;
    }
    words.is_none_or(|words| notice.get("text").and_then(serde_json::Value::as_str) == Some(words))
}

/// Re-read each dirty subject once, and send the fields that moved.
///
/// **Nothing is sent for a subject that did not move**, and its number does
/// not advance: an unchanged subject is silent, which is what the deleted
/// beats used to fill. A read that fails puts the base back and sends
/// nothing; the next frame tries again.
async fn emit_patches<S>(
    socket: &mut ClientSocket<S>,
    state: &Arc<TransportState>,
    watching: &mut Watching,
) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin,
{
    watching.patches_due = None;
    let dirty: Vec<Subject> = watching.dirty.drain().collect();
    let mut deferred = false;
    for subject in dirty {
        // **A subject with a read in flight waits for its base.** Sending now
        // would diff against the OLD base and the read's stale answer would
        // revert it; the mark is kept and crosses once the seed has landed.
        if watching.reading.contains(&subject) {
            watching.dirty.insert(subject);
            deferred = true;
            continue;
        }
        let Some(held) = watching.streams.remove(&subject) else { continue };
        let new = match encode_subject(state, &subject).await {
            Ok(new) => new,
            Err(error) => {
                tracing::debug!(
                    event_name = "subject_patch_read_failed",
                    subject = %subject_label(&subject),
                    %error,
                    "a dirty subject could not be re-read, so no patch was sent",
                );
                watching.streams.insert(subject, held);
                continue;
            }
        };
        // Both sides of the diff are projections: the base was stored as one,
        // and the fresh record is one too. A field outside the projection can
        // never be patched, so diffing it would only produce a frame the
        // client could not use.
        let mut projected = patch_projection(&subject, &new);
        // **The re-read did not check the base**, so it may not restate one:
        // the pair the connection already holds came from a read that did.
        carry_checked_base(&subject, &held.projection, &mut projected);
        let Some(patch) = patch_for_record(&subject, &held.projection, &projected) else {
            watching.streams.insert(subject, held);
            continue;
        };
        let version = StreamVersion(held.version.0.saturating_add(1));
        // **A seat's patch carries no number.** Its stream is numbered by its
        // own frames, and this is a whole-field replacement applied as it
        // arrives rather than a place in that sequence.
        let seat = matches!(subject, Subject::Session(_));
        // The stamp rides through: it is the frame's own statement about a
        // branch, which a record re-read may predate, and dropping it would
        // make the next `WorkChanged` read as a move it is not.
        let stamp = held.stamp;
        watching
            .streams
            .insert(subject.clone(), StreamRecord { version, projection: projected, stamp });
        send(
            socket,
            ServerMessage::Patch { subject, version: (!seat).then_some(version), data: patch },
        )?;
    }
    if deferred {
        // The read has not landed yet, so the deferred marks try again at the
        // next coalesce - and their diff then runs against the seeded base.
        watching.patches_due.get_or_insert(Instant::now() + PATCH_COALESCE);
    }
    Ok(())
}

/// Where one binary message went, decided without touching a take.
#[derive(Debug, PartialEq)]
enum FrameRoute {
    /// The samples of a dictation frame, for the seats this connection
    /// started.
    Audio(Vec<f32>),
    /// One client's terminal input, for the terminal this connection views.
    TerminalInput { id: u16, bytes: Vec<u8> },
    /// One chunk of a shared file, for the upload registry to write.
    FileChunk { upload_id: u64, file_index: u16, offset: u32, bytes: Vec<u8> },
    /// A binary message that is not a frame this server takes.
    Refused(super::frame::Refusal),
    /// A dictation frame, but this connection has not started a take to give
    /// it to.
    NoTake,
}

/// Decide one binary message's destination.
///
/// **The frame carries no seat of its own**: it belongs to whatever take the
/// connection that sent it started - or to the read-aloud recording it is
/// feeding - and its messages are ordered, so a frame can only arrive between
/// a start of its own and that take's end. It is offered to every seat the
/// connection has claimed - a refused start's seat stays among them, holding
/// nothing - and the push below keeps it only where the live take is THAT
/// connection's.
fn frame_route(bytes: &[u8], dictate: &Streaming) -> FrameRoute {
    let decoded = match super::frame::decode(bytes) {
        Ok(decoded) => decoded,
        Err(refusal) => return FrameRoute::Refused(refusal),
    };
    match decoded {
        super::frame::Frame::Audio(samples) => {
            if !dictate.any() {
                return FrameRoute::NoTake;
            }
            FrameRoute::Audio(samples)
        }
        super::frame::Frame::TerminalInput { id, bytes } => FrameRoute::TerminalInput { id, bytes },
        super::frame::Frame::FileChunk { upload_id, file_index, offset, bytes } => {
            FrameRoute::FileChunk { upload_id, file_index, offset, bytes }
        }
    }
}

/// Write one file chunk into its upload's partial, off the connection's loop.
///
/// **Nothing answers a chunk.** A binary frame has no reply channel, so a
/// refused chunk - an unknown upload, a gap, bytes past the declared size -
/// is a debug record and the upload's own end reply is what the client acts
/// on. Awaiting the write here is what keeps one upload's chunks in order.
async fn write_file_chunk(
    state: &TransportState,
    me: u64,
    upload_id: u64,
    file_index: u16,
    offset: u32,
    bytes: Vec<u8>,
) {
    let uploads = Arc::clone(&state.uploads);
    // **The seat is read after the panic, not before**: the writer that died
    // may have held the registry, and the record still has to name whose
    // upload it was for a reader to act on it.
    let named = Arc::clone(&uploads);
    let written = tokio::task::spawn_blocking(move || {
        uploads.chunk(me, upload_id, file_index, offset, &bytes)
    })
    .await;
    match written {
        Ok(Ok(())) => {}
        Ok(Err(why)) => tracing::debug!(
            event_name = "file_chunk_refused",
            upload_id,
            file_index,
            %why,
            "a file chunk was not written",
        ),
        Err(error) => {
            let seat = named.seat_of(upload_id).unwrap_or_else(|| "<unknown>".to_owned());
            tracing::warn!(
                event_name = "file_chunk_write_panicked",
                upload_id,
                file_index,
                seat = %seat,
                %error,
                "the blocking upload writer ended without answering",
            );
        }
    }
}

/// Push one dictation frame into this connection's takes or its read-aloud
/// recording, recording anything else.
///
/// Every refusal is a `debug` record rather than a warning: a client
/// streaming into a server that cannot take it is information about that
/// client, not a problem forge has, and the record is what makes it
/// legible either way.
fn take_frame(
    surface: &ViewSurface,
    dictate: &Streaming,
    terminal: &mut TerminalViewingState,
    me: u64,
    route: FrameRoute,
) {
    match route {
        // **A file chunk is the binary branch's own**: it is written before
        // this routing, because a disk write must not ride the take path.
        // The arm is here to keep the match total.
        FrameRoute::FileChunk { upload_id, .. } => tracing::debug!(
            event_name = "file_chunk_misrouted",
            upload_id,
            "a file chunk reached the take routing",
        ),
        FrameRoute::TerminalInput { id, bytes } => {
            // **Only the answering connection viewing the terminal may type
            // into it, and only while a hand-off is parked.** The keystrokes
            // go client to server to the PTY master and are not a command, an
            // update or a log line; the shell may echo them, so a read after
            // the hand-off resolves can carry what was typed.
            let Some(viewing) = terminal.viewing.as_ref() else {
                tracing::debug!(
                    event_name = "terminal_input_unattached",
                    id,
                    "a terminal input frame arrived on a connection viewing no terminal",
                );
                return;
            };
            if viewing.id != id {
                tracing::debug!(
                    event_name = "terminal_input_wrong_terminal",
                    id,
                    attached = viewing.id,
                    "a terminal input frame named a terminal this connection is not viewing",
                );
                return;
            }
            // **The keyboard is the controller's, and nobody is granted it
            // implicitly**: a hand-off raises the surface as a viewer, and the
            // person takes control from the bar to type. Outside that, the
            // surface is a viewer and the bytes are refused, so an observer's
            // keystrokes never join a command they did not ask for.
            if viewing.entry.controller() == Some(me) {
                if let Err(why) = surface.terminal_write(&viewing.seat, id, &bytes) {
                    tracing::debug!(
                        event_name = "terminal_input_failed",
                        id,
                        reason = %why,
                        "a terminal input frame could not be written",
                    );
                }
                return;
            }
            tracing::debug!(
                event_name = "terminal_input_not_controlling",
                id,
                "a terminal input frame arrived from a connection that does not hold the keyboard",
            );
        }
        FrameRoute::Audio(samples) => {
            // Offered to each seat this connection started, kept only where
            // the live take is THIS connection's - a seat's take can be
            // another connection's, and its audio is not this one's to feed.
            let kept = dictate
                .seats
                .iter()
                .any(|claim| surface.dictate_push(&claim.seat, &samples, Some(me)))
                || (dictate.read_aloud && surface.dictate_read_aloud_push(&samples, Some(me)));
            if !kept {
                tracing::debug!(
                    event_name = "dictate_frame_dropped",
                    "a dictation frame arrived for takes that have stopped or are another connection's",
                );
            }
        }
        FrameRoute::Refused(refusal) => tracing::debug!(
            event_name = "binary_frame_refused",
            reason = %refusal.reason(),
            "a binary message was not a frame this server takes",
        ),
        FrameRoute::NoTake => tracing::debug!(
            event_name = "dictate_frame_without_a_take",
            "a dictation frame arrived on a connection that has not started a take",
        ),
    }
}

/// The JSON bytes at which a frame crosses compressed, for a connection that
/// declared the capability.
///
/// **A frame under it is byte-identical to what the socket has always
/// carried.** The threshold is where the write stops being cheap: a 2 KB
/// frame gains nothing from a gzip header, and a multi-MB snapshot is the
/// case this exists for.
const COMPRESSED_MIN_BYTES: usize = 64 * 1024;

/// One write on its way to the socket's write half.
///
/// Every frame the read half builds is one of these, and the order they are
/// queued in is the order the socket writes them: the queue is what keeps the
/// wire order while the two halves run independently.
enum Write {
    /// A frame written and flushed as ONE bounded write: the whole-frame
    /// paths - an answer, a snapshot, a browser or terminal frame, the
    /// keepalive's ping. `written` is answered once the frame is on the
    /// wire, which is the keepalive's whole question: a ping the peer
    /// cannot see yet owes it nothing.
    Send(Message, Option<oneshot::Sender<()>>),
    /// One frame handed to the sink without a flush: the batching path's
    /// feeds, each bounded on its own, as `batch::feed` always was.
    Feed(Message),
    /// Flush what the feeds before it handed the sink. `flushed` is a
    /// test's own wait for a point in the queue, answered when it is
    /// reached.
    Flush(Option<oneshot::Sender<()>>),
}

/// The write half of a connection, owned by a task of its own.
///
/// The read half never touches the socket. Every write it makes is a message
/// on this queue, so a bulk write in flight cannot hold an inbound command's
/// answer. The writer stamps [`Progress`] on each completed flush, so the
/// watchdog measures the socket, not the read loop.
struct Writer {
    /// The control lane: a take's frames, written at the next frame
    /// boundary whatever bulk is queued. **Never a seal**: the connection
    /// holds a take back while a seal's write is owed, so nothing on this
    /// lane can jump the frame that wipes a seat.
    control: mpsc::UnboundedSender<Write>,
    /// Everything else, in the order it was handed over.
    tx: mpsc::UnboundedSender<Write>,
    /// Why the writer died, or `None` when its queue closed. The read half
    /// polls this beside its own stream, so a dead writer ends the connection
    /// with the error that killed it.
    done: Option<oneshot::Receiver<Option<anyhow::Error>>>,
    /// Writes handed over and not yet completed. A measured write reads it
    /// to say whether another frame was ahead of it.
    outstanding: Arc<std::sync::atomic::AtomicUsize>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Writer {
    /// Start the writer task over the socket's write half.
    fn new<S>(sink: S, progress: Arc<Progress>) -> Self
    where
        S: futures_util::Sink<Message, Error = axum::Error> + Unpin + Send + 'static,
    {
        let (control, mut control_rx) = mpsc::unbounded_channel();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (done_tx, done) = oneshot::channel();
        let outstanding = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pending = Arc::clone(&outstanding);
        let task = tokio::spawn(async move {
            let mut sink = sink;
            let mut failure = None;
            // **The control lane is drained first at every frame boundary.**
            // A write already in the sink runs to its bound; the next one
            // taken is the oldest control frame if there is one, and bulk
            // otherwise. Bulk's own queue keeps its order, and nothing is
            // dropped from either.
            loop {
                let write = tokio::select! {
                    biased;
                    Some(write) = control_rx.recv() => write,
                    Some(write) = rx.recv() => write,
                    else => break,
                };
                // **Each entry is its own bounded write.** A frame the sink's
                // buffer will not take, and a flush a stopped reader never
                // completes, both end the connection at the bound rather than
                // holding it. `flushed` separates the two, because only a
                // completed flush is a write the watchdog can call progress.
                let (result, flushed) = match write {
                    // **One whole send is one bound**, which is what the read
                    // half wrapped before the split: `sink.send` is the frame
                    // and its flush, so a peer is judged on the pair rather
                    // than on each half separately.
                    Write::Send(frame, written) => {
                        let result = write_within(WRITE_BOUND, async {
                            sink.send(frame).await.map_err(anyhow::Error::from)
                        })
                        .await;
                        if result.is_ok()
                            && let Some(written) = written
                        {
                            let _ = written.send(());
                        }
                        (result, true)
                    }
                    // A batch's feeds are bounded one at a time, as they
                    // always were: the batch's own flush below is the bound
                    // its deadline lands on.
                    Write::Feed(frame) => (
                        write_within(WRITE_BOUND, async {
                            sink.feed(frame).await.map_err(anyhow::Error::from)
                        })
                        .await,
                        false,
                    ),
                    Write::Flush(flushed) => {
                        let result = write_within(WRITE_BOUND, async {
                            sink.flush().await.map_err(anyhow::Error::from)
                        })
                        .await;
                        if result.is_ok()
                            && let Some(flushed) = flushed
                        {
                            let _ = flushed.send(());
                        }
                        (result, true)
                    }
                };
                pending.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                match result {
                    Ok(()) => {
                        if flushed {
                            progress.stamp();
                        }
                    }
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }
            let _ = done_tx.send(failure);
        });
        Self { control, tx, done: Some(done), outstanding, task: Some(task) }
    }

    /// Queue one bulk write. A queue whose writer is already gone drops it:
    /// the read half learns why from [`done`](Self::done) at its next poll.
    fn enqueue(&self, write: Write) {
        self.outstanding.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self.tx.send(write).is_err() {
            self.outstanding.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Queue one control write: a take's frame, which the writer serves
    /// ahead of every bulk frame not already mid-write.
    fn enqueue_control(&self, write: Write) {
        self.outstanding.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self.control.send(write).is_err() {
            self.outstanding.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Writes handed over and not yet completed.
    fn outstanding(&self) -> usize {
        self.outstanding.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Stop the writer without draining what it holds, and wait for its task
    /// to end.
    ///
    /// **A client that closed has nobody to read the frames left behind**,
    /// and a writer stuck on a write that outlived its bound must not hold
    /// the socket open past the connection's end - so the task is aborted
    /// rather than drained, which drops the socket half with it.
    async fn stop(&mut self) -> Option<tokio::task::JoinError> {
        let task = self.task.take()?;
        task.abort();
        // **A panic here is forge's bug, not a silence, and the writer cannot
        // say whose it is**: it knows neither the connection's number nor the
        // peer, so the caller records it. The abort is what was asked for and
        // answers as a cancellation; anything else is the task unwinding.
        match task.await {
            Ok(()) => None,
            Err(error) if error.is_cancelled() => None,
            Err(error) => Some(error),
        }
    }
}

/// This connection's read half and its writer.
///
/// The socket's `Stream` is split from its `Sink` at construction: the read
/// half owns the `SplitStream`, and the writer task owns the `SplitSink`.
/// **This type's `Sink` enqueues and returns**, so no write site ever awaits
/// the socket; the one encoder fact the write path needs from the upgrade
/// still rides the Sink: whether the client declared it can inflate a
/// compressed frame.
pub(crate) struct ClientSocket<S> {
    read: SplitStream<S>,
    writer: Writer,
    deflate: bool,
    /// The watchdog's clock, shared with the writer task.
    progress: Arc<Progress>,
}

impl<S> ClientSocket<S>
where
    S: futures_util::Stream<Item = Result<Message, axum::Error>>
        + futures_util::Sink<Message, Error = axum::Error>
        + Unpin
        + Send
        + 'static,
{
    /// Split the socket and start the task that writes its other half.
    fn new(inner: S, deflate: bool, progress: Arc<Progress>) -> Self {
        let (sink, read) = inner.split();
        Self { read, writer: Writer::new(sink, Arc::clone(&progress)), deflate, progress }
    }
}

impl<S> ClientSocket<S> {
    /// Record the seat this connection says it is showing, for a wedge's own
    /// record.
    fn note_showing(&self, seat: Option<&SessionSlot>) {
        self.progress.note_showing(seat);
    }

    /// Queue one whole frame - written and flushed under one bound. **Every
    /// answer path and every viewer frame comes through here**, so a frame's
    /// write is judged as the base judged it.
    pub(crate) fn write(&self, frame: Message) {
        self.writer.enqueue(Write::Send(frame, None));
    }

    /// Queue one whole control frame: a take's update, which the writer
    /// serves at the next frame boundary whatever seat bulk is queued.
    fn write_control(&self, frame: Message) {
        self.writer.enqueue_control(Write::Send(frame, None));
    }

    /// Queue a flush whose completion is reported, and answer the receiver.
    ///
    /// **A point in the bulk queue, not a wait.** The receiver resolves once
    /// every write handed over before it, this flush included, is on the
    /// wire - which is how a seal's write is known to be behind the control
    /// lane's reach.
    fn flush_tracked(&self) -> oneshot::Receiver<()> {
        let (done, settled) = oneshot::channel();
        self.writer.enqueue(Write::Flush(Some(done)));
        settled
    }

    /// Queue a keepalive ping and answer its completion when the writer
    /// reports it written. **The read half never waits for this send**: a ping
    /// behind a stalled frame must not hold the read loop, and the read half
    /// stamps the keepalive when the completion arrives.
    ///
    /// It rides bulk, so a take emitting faster than the writer drains can
    /// delay its write and with it the ping's deadline. The meter's rate
    /// bounds that, and the 60 s write bound ends a connection rather than
    /// hanging it.
    fn ping(&self, written: oneshot::Sender<()>) {
        self.writer.enqueue(Write::Send(
            Message::Ping(tokio_tungstenite::tungstenite::Bytes::new()),
            Some(written),
        ));
    }

    /// Stop the writer without draining what it holds, answering its panic
    /// when it ended on one.
    async fn stop_writer(&mut self) -> Option<tokio::task::JoinError> {
        self.writer.stop().await
    }
}

impl<S> futures_util::Stream for ClientSocket<S>
where
    S: futures_util::Stream<Item = Result<Message, axum::Error>> + Unpin,
{
    type Item = Result<Message, anyhow::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        // **A dead writer ends the read half too.** The writer's failure is
        // the connection's ending, and the read half polls it here so an
        // inbound frame cannot arrive after the socket that would answer it
        // is gone. This is the read half's only view of the writer's death,
        // and the error is the writer's own so the record names the reason.
        if let Some(mut done) = self.writer.done.take() {
            match std::pin::Pin::new(&mut done).poll(cx) {
                std::task::Poll::Ready(Ok(Some(error))) => {
                    return std::task::Poll::Ready(Some(Err(error)));
                }
                // **A record that went missing is not a clean close.** The
                // writer sends `Some` for a failure and `None` for a queue
                // that closed after the read half ended; a dropped sender
                // means the task panicked, which is forge's bug and must not
                // be reported as the client leaving.
                std::task::Poll::Ready(Ok(None)) => {
                    return std::task::Poll::Ready(None);
                }
                std::task::Poll::Ready(Err(_)) => {
                    return std::task::Poll::Ready(Some(Err(anyhow::Error::new(WriterLost))));
                }
                std::task::Poll::Pending => self.writer.done = Some(done),
            }
        }
        std::pin::Pin::new(&mut self.read)
            .poll_next(cx)
            .map(|item| item.map(|result| result.map_err(anyhow::Error::from)))
    }
}

impl<S> futures_util::Sink<Message> for ClientSocket<S>
where
    S: Unpin,
{
    type Error = axum::Error;

    fn poll_ready(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        // **The queue is unbounded, so a frame can always be accepted.** A
        // queue whose writer is gone drops the frame rather than failing it:
        // the writer's `done` is what ends the connection, and it carries the
        // reason the write died.
        std::task::Poll::Ready(Ok(()))
    }

    fn start_send(self: std::pin::Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
        // **The batching path's text frames cross the encoder here.** The
        // batched stream and a subscribe's queued backlog build Text frames
        // of their own, straight through `feed`, and the whole-frame sends
        // encode through `frame_for` before they reach the writer; a frame
        // already encoded - the Binary kind, a control frame - passes
        // through untouched.
        let this = self.get_mut();
        let deflate = this.deflate;
        let item = match item {
            // **A frame the encoder leaves alone keeps the bytes it already
            // owns.** The batched path and a subscribe's queued backlog write
            // text frames of their own, and rebuilding each of them here
            // would copy the hottest writes on the socket. Only a frame that
            // will actually compress is re-encoded.
            Message::Text(text) if deflate && text.len() >= COMPRESSED_MIN_BYTES => {
                frame_for_flag(deflate, text.as_str())
            }
            other => other,
        };
        this.writer.enqueue(Write::Feed(item));
        Ok(())
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        // **The flush is queued, never waited for.** The batching path feeds
        // its frames and then flushes once, and that flush is the writer's to
        // complete while the read half stays free to answer the peer.
        self.get_mut().writer.enqueue(Write::Flush(None));
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_close(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        // **Nothing closes this socket through the Sink.** A connection ends
        // by its read half stopping and the writer being aborted, which drops
        // the socket half; a close frame was never part of forge's wire, so
        // there is nothing to hand over here.
        std::task::Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
impl<S> ClientSocket<S> {
    /// Wait until everything handed to the writer before this call has been
    /// written, so a test can read what the socket actually received.
    async fn settle(&self) {
        let (done, settled) = oneshot::channel();
        self.writer.enqueue(Write::Flush(Some(done)));
        let _ = settled.await;
    }
}

/// The bytes a frame carries, which is what the write's own record reports.
fn frame_bytes(frame: &Message) -> usize {
    match frame {
        Message::Text(text) => text.len(),
        Message::Binary(bytes) => bytes.len(),
        _ => 0,
    }
}

/// One message as the frame this connection sends: text as it always was, or
/// a gzipped body behind [`COMPRESSED_JSON_TAG`] when the client declared the
/// capability and the body is over the threshold.
fn frame_for<S>(socket: &ClientSocket<S>, text: &str) -> Message {
    frame_for_flag(socket.deflate, text)
}

fn frame_for_flag(deflate: bool, text: &str) -> Message {
    if !deflate || text.len() < COMPRESSED_MIN_BYTES {
        return Message::Text(text.to_owned().into());
    }
    match gzipped(text.as_bytes()) {
        Ok(body) => {
            let mut frame = Vec::with_capacity(body.len() + 1);
            frame.push(COMPRESSED_JSON_TAG);
            frame.extend_from_slice(&body);
            Message::Binary(frame.into())
        }
        // A body that cannot be compressed still crosses as the text frame
        // the client knows; a failed gzip is no reason to drop an answer.
        Err(_) => Message::Text(text.to_owned().into()),
    }
}

fn gzipped(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    use std::io::Write as _;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(bytes)?;
    encoder.finish()
}

fn send<S>(socket: &mut ClientSocket<S>, message: impl serde::Serialize) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin,
{
    send_frame(socket, message).map(|_| ())
}

/// [`send`] on the control lane: a take's frame, served ahead of seat bulk.
fn send_control<S>(
    socket: &mut ClientSocket<S>,
    message: impl serde::Serialize,
) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin,
{
    let text = serde_json::to_string(&message)?;
    let frame = frame_for(socket, &text);
    socket.write_control(frame);
    Ok(())
}

/// Write an already-encoded frame. The settings document is encoded once per
/// reload and shared, so a connection writes its bytes rather than building
/// the frame again.
fn send_text<S>(socket: &mut ClientSocket<S>, text: &str) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin,
{
    let frame = frame_for(socket, text);
    socket.write(frame);
    Ok(())
}

/// Answer one strip ask: through the reply it carried, or as the error frame
/// when it carried none.
fn answer_ask<S>(
    socket: &mut ClientSocket<S>,
    reply_to: Option<u64>,
    what: &str,
    outcome: Result<serde_json::Value, String>,
) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin,
{
    match (reply_to, outcome) {
        (Some(id), Ok(mut body)) => {
            if let Some(map) = body.as_object_mut() {
                map.insert("ok".to_owned(), json!(true));
            }
            send(socket, ServerMessage::Reply { reply_to: id, body })
        }
        (Some(id), Err(why)) => send(
            socket,
            ServerMessage::Reply { reply_to: id, body: json!({ "ok": false, "why": why }) },
        ),
        (None, Ok(_)) => Ok(()),
        (None, Err(why)) => send(
            socket,
            ServerMessage::Error { what: what.to_owned(), why, seat: None, dispatch_id: None },
        ),
    }
}

/// Answer a refused attach: through the client's reply when it sent one, and
/// as the protocol's error frame otherwise.
fn refuse_attach<S>(
    socket: &mut ClientSocket<S>,
    reply_to: Option<u64>,
    why: &str,
    seat: SessionSlot,
) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin,
{
    match reply_to {
        Some(reply_to) => send(
            socket,
            ServerMessage::Reply { reply_to, body: json!({ "ok": false, "why": why }) },
        ),
        None => send(
            socket,
            ServerMessage::Error {
                what: "browser_view".to_owned(),
                why: why.to_owned(),
                seat: Some(seat),
                dispatch_id: None,
            },
        ),
    }
}

/// [`send`], answering how many bytes the frame carried.
///
/// **Only the open path reports a size** (#2374), and a return every other
/// caller would drop is noise in thirty of them - so the size is answered
/// here and the plain write wraps it.
fn send_frame<S>(
    socket: &mut ClientSocket<S>,
    message: impl serde::Serialize,
) -> anyhow::Result<usize>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin,
{
    let text = serde_json::to_string(&message)?;
    let frame = frame_for(socket, &text);
    let bytes = frame_bytes(&frame);
    socket.write(frame);
    Ok(bytes)
}

/// One frame's handoff, measured: its size, the time the read half spent
/// handing it over, and whether another write was still ahead of it.
struct FrameWrite {
    bytes: usize,
    /// The message's serialisation and compression into the bytes the socket
    /// takes, on the process's own clock.
    prep_ms: f64,
    /// The handoff to the writer, after the frame was built: **the socket's
    /// own share of the write is no longer the read half's to time**.
    write_ms: f64,
    /// Whether another write was still to complete when this one was handed
    /// over, which is what a slow peer looks like from the read half.
    waited: bool,
}

/// The clock a measured write reads.
///
/// **The start is handed the frame it measures**: the shipping clock ignores
/// it, and the test's fake records its length - which is what proves the read
/// happens after the message is serialised (#2506).
trait WriteClock {
    fn start(&self, frame: &Message) -> Instant;

    fn end(&self) -> Instant;
}

/// The shipping clock: the process's own monotonic one.
struct SystemClock;

impl WriteClock for SystemClock {
    fn start(&self, _frame: &Message) -> Instant {
        Instant::now()
    }

    fn end(&self) -> Instant {
        Instant::now()
    }
}

/// [`send_frame`], timing the handoff and saying what was already ahead.
///
/// **The open's own line still places its remainder** (#2506): `open_ms` ends
/// when this returns, so the serialisation and compression are inside it -
/// a multi-MB record is the read half's own cost. **The frame's transfer is
/// no longer the read half's to time**: `write_ms` is the handoff to the
/// writer, and the socket's share of the write is server-unattributed (its
/// own measurement is a later cut). `waited` is what a slow peer
/// leaves behind here: another write still ahead of this one.
fn send_frame_timed<S, C>(
    socket: &mut ClientSocket<S>,
    message: impl serde::Serialize,
    clock: &C,
) -> anyhow::Result<FrameWrite>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin,
    C: WriteClock,
{
    let prep_at = Instant::now();
    let text = serde_json::to_string(&message)?;
    // **The prep slice covers the compression too**, and `bytes` is what the
    // socket is actually handed: a compressed frame's win has to be readable
    // off the line that reports it.
    let frame = frame_for(socket, &text);
    let prep_ms = prep_at.elapsed().as_secs_f64() * 1000.0;
    let bytes = frame_bytes(&frame);
    let waited = socket.writer.outstanding() > 0;
    let at = clock.start(&frame);
    socket.write(frame);
    Ok(FrameWrite {
        bytes,
        prep_ms,
        write_ms: clock.end().saturating_duration_since(at).as_secs_f64() * 1000.0,
        waited,
    })
}

/// What a `more` asks for, out of the cursor it was sent.
#[derive(Debug)]
enum Ask {
    /// A cursor in the held window's own numbering: the page is cut there.
    Held,
    /// No cursor at all: the newest page, which the held window answers.
    Newest,
    /// The rows strictly older than a named row the file carries.
    Below(forge_primitives::TranscriptAnchor),
    /// A frame cursor at or below the window's floor: the rows below the
    /// window's own oldest row.
    BelowWindow,
}

/// **Two cursor forms, one walk.** The window's newest page hands back the
/// frame index its front sits at; every page below the floor hands back a row
/// cursor (`r:<byte>[:<id>]`) minted from the row it reached. A frame cursor
/// cannot be resolved to a row, because the frames the CLI streams and never
/// writes sit between the window's rows, so no arithmetic lines the two
/// numberings up. It is answered from the window's oldest row the file
/// resolves instead: overlap at worst, never a gap, and a walk from any
/// cursor converges on the same descending chain.
fn below_the_floor(before: Option<&str>, held: &crate::transport::conversation::Held) -> Ask {
    let Some(cursor) = before else {
        return Ask::Newest;
    };
    if let Some(anchor) = row_cursor(cursor) {
        return Ask::Below(anchor);
    }
    match cursor.parse::<usize>() {
        Ok(named) if named <= held.lock().dropped() => Ask::BelowWindow,
        _ => Ask::Held,
    }
}

/// The row a page below the floor is asked for, out of a cursor this server
/// minted: the byte the walk reached next, and the id that row carries where
/// it has one.
fn row_cursor(cursor: &str) -> Option<forge_primitives::TranscriptAnchor> {
    let rest = cursor.strip_prefix("r:")?;
    let (offset, row) = rest.split_once(':').unwrap_or((rest, ""));
    let offset = offset.parse::<u64>().ok()?;
    Some(forge_primitives::TranscriptAnchor { row: row.to_owned(), offset: Some(offset) })
}

/// A row as the cursor a page below the floor hands back.
fn row_cursor_of(offset: u64, row: &str) -> String {
    if row.is_empty() { format!("r:{offset}") } else { format!("r:{offset}:{row}") }
}

/// How many of a window's rows a below-floor page tries to start from.
///
/// The class that bites is a mid-turn queued prompt: the wire streams its
/// user frame with a uuid, and the file writes only an attachment naming that
/// uuid as its source, so the frame has no row and the next written row sits
/// right behind it. A few names ahead is what skips past one, and each name
/// the file refuses costs it one bounded search, so the count stays small.
const BOUNDARY_TRIES: usize = 8;

/// The rows a walk below the window may start from, the walk's own stop
/// first and the rest of the window behind it.
///
/// **Every candidate passes every rule that can be checked without the
/// file** - `has_a_row` for the forged, the dispatch check for sub-agents -
/// **and the file has the last word**: frames the CLI streams
/// and never writes pass every rule and still have no row, so a walk tries
/// these in turn rather than trusting the first (#2280). Answer one empty
/// and the client reads `cursor: null` as the end of the history.
///
/// **A stop never lands on a result without its call.** The page below a stop
/// serves rows strictly older than it, so the row just beneath the stop is
/// that page's newest: a result there whose call sits beneath it would reach
/// the fold without its call, drawn with its output nowhere - so the walk
/// steps past result rows to the first row that is not one. A window holding
/// nothing but results still names the last of them rather than nothing:
/// a stop on a result serves it whole, and an unnamed window answers as the
/// end of the history.
fn boundary_candidates(
    held: &crate::transport::conversation::Conversation,
) -> Vec<forge_primitives::TranscriptAnchor> {
    let rows: Vec<&forge_primitives::Message> = held
        .messages()
        .iter()
        .filter(|message| held.has_a_row(message) && row_id(message).is_some())
        .collect();
    let stops: Vec<&forge_primitives::Message> =
        match rows.iter().position(|m| !carries_a_result(m)) {
            Some(at) => rows[at..].iter().copied().filter(|m| !carries_a_result(m)).collect(),
            None => rows.last().copied().into_iter().collect(),
        };
    stops
        .into_iter()
        .filter_map(|message| {
            row_id(message).map(|row| forge_primitives::TranscriptAnchor { row, offset: None })
        })
        .take(BOUNDARY_TRIES)
        .collect()
}

/// Whether a frame is a user row carrying a tool result - the frame a stop may
/// not land on, because the call it answers sits just beneath it.
fn carries_a_result(message: &forge_primitives::Message) -> bool {
    let forge_primitives::Message::User { message, .. } = message else {
        return false;
    };
    message
        .content
        .iter()
        .any(|block| matches!(block, forge_primitives::ContentBlock::ToolResult { .. }))
}

/// The id a transcript row names a frame by, for the frames that carry one.
fn row_id(message: &forge_primitives::Message) -> Option<String> {
    match message {
        forge_primitives::Message::User { uuid, .. }
        | forge_primitives::Message::Assistant { uuid, .. } => uuid.clone(),
        forge_primitives::Message::StopHookSummary { uuid, .. }
        | forge_primitives::Message::CompactBoundary { uuid, .. } => Some(uuid.clone()),
        _ => None,
    }
}

/// What a paging read below the held window's floor resolves to.
enum BelowFloor {
    /// A page cut from a span of the session's transcript.
    Page(crate::transport::wire::Page),
    /// The transcript cannot answer this page, which the client draws as the
    /// end of the history: no session to place it, no file, or an anchor the
    /// file does not carry.
    Empty,
    /// The fold over the span did not finish, so the page is refused: an
    /// empty page here would make a seat that has history look like one that
    /// has none.
    Refused,
}

/// Answer a page below the held window's floor from the session's transcript.
///
/// **Rows, by their own bytes.** The read is handed the row the page above
/// stopped at and answers the rows strictly older than it, so the walk crosses
/// a window whose front is a cut inside a running turn - where the frame
/// numbering is unusable - exactly as it crosses one that ends on a turn. The
/// page is cut, rendered and cursor-written by the same [`page_within`] the held
/// window's pages are, and the cursor it hands back names its own oldest row,
/// so the page below it seeks.
///
/// Every case the transcript cannot answer - no file, an anchor the file does
/// not carry, an anchor further from the end than the cap reaches, a read that
/// failed - is [`BelowFloor::Empty`], the page the client already draws as the
/// end of the history rather than an error it cannot draw at all.
async fn rows_below_floor(
    state: &TransportState,
    seat: &SessionSlot,
    cwd: &std::path::Path,
    below: Option<forge_primitives::TranscriptAnchor>,
    turns: u32,
) -> BelowFloor {
    let surface = Arc::clone(&state.surface);
    let session = seat.clone();
    let cwd = cwd.to_path_buf();
    // The read's own row budget, from the page it is read for: a page is
    // twenty turns, and the heaviest twenty-turn run measured is 2,799 rows.
    let rows = (turns as usize)
        .saturating_mul(forge_workspace::userdata::catalog::scan::SPAN_ROWS_PER_TURN);
    let read = tokio::task::spawn_blocking(move || {
        surface.transcript_rows(&session, &cwd, below.as_ref(), rows)
    })
    .await;
    let Some(span) = read.ok().flatten() else {
        tracing::debug!(
            event_name = "transcript_page_unavailable",
            slot = %seat.display(),
            "the transcript has no rows for this anchor; the walk decides what the empty read \
             means",
        );
        return BelowFloor::Empty;
    };
    // The span is read from the file, but the SEAT may be mid-turn right
    // now - and a mid-call delivery inside this span has to be foldable the
    // same way the held window folds it (#2379), so the seat's own state
    // travels with the read.
    let cap = state.surface.tool_record_cap_bytes();
    let budget = state.surface.more_page_cap_bytes();
    let capped = seat.clone();
    let conversations = Arc::clone(&state.conversations);
    let live_seat = seat.clone();
    let folded = tokio::task::spawn_blocking(move || {
        // **The copy's lock waits on a fold's condvar**, so the liveness
        // check is taken here, on the blocking pool, with the rest of the
        // wait: a runtime worker parked here is the starvation this cut
        // exists to end, through a narrower door (row a40b8164).
        let live = conversations.live_of(&live_seat);
        let mut page = page_of_span(&span, turns, live, budget, Some((cap, &capped)));
        // A page cut to a byte budget was capped as it was measured; only an
        // uncut page still needs the pass, as the held window's does.
        if budget == usize::MAX {
            cap_tool_records(&mut page.turns, cap, &capped);
        }
        page
    })
    .await;
    if let Ok(page) = folded {
        BelowFloor::Page(page)
    } else {
        tracing::warn!(
            event_name = "transcript_page_fold_failed",
            slot = %seat.display(),
            "the fold over the transcript span did not finish; this page is refused rather than \
             answered empty",
        );
        BelowFloor::Refused
    }
}

/// The page a span of transcript rows answers with, cursors and all.
///
/// **The same [`page_within`] the held window is cut by**, so a page below the seam
/// is the same kind of page as one above it: whole turns where the span holds
/// them, and within a running turn the run itself. **The cursor is the byte of
/// the page's own oldest row**, so the page below it seeks rather than
/// searching; only a page that reached the file's own first row carries none,
/// which is the one answer a client stops on.
fn page_of_span(
    span: &forge_primitives::TranscriptSpan,
    turns: u32,
    live: bool,
    budget: usize,
    cap: Option<(usize, &SessionSlot)>,
) -> crate::transport::wire::Page {
    let rendered = crate::transcript::render(&span.messages, live);
    let mut page =
        page_within(&span.messages, &rendered, 0, 0, None, turns, budget, "more_page_cap_kb", cap);
    // The page's oldest row, out of the frames it served: the first one whose
    // id names a row of the span. A frame with no id - a forged ending, an
    // attachment's hoist - is stepped over, which errs toward serving a row
    // twice rather than toward skipping one.
    let anchor = page.turns.iter().flat_map(|turn| turn.messages.iter()).find_map(|frame| {
        let uuid = frame["uuid"].as_str().filter(|uuid| !uuid.is_empty())?;
        let at =
            span.messages.iter().position(|message| row_id(message).as_deref() == Some(uuid))?;
        Some((at, uuid))
    });
    page.cursor = match anchor {
        Some((at, uuid)) if !(at == 0 && span.exhausted) => {
            Some(row_cursor_of(span.offsets[at], uuid))
        }
        _ => None,
    };
    page
}

/// Dispatch one reply-carrying command and hand its answer to the connection.
///
/// **The caller does not wait for the answer.** The dispatch stays here, where
/// its order against the commands around it is unchanged; the wait and the
/// reply move to a task of their own and come back through `reply_tx`. A
/// despawn's reply arrives only when its detached cleanup finishes (seconds to
/// minutes), and a read loop awaiting it reads nothing behind it (#2445).
fn dispatch_answering(
    state: &TransportState,
    command: Command,
    to: u64,
    reply_tx: &mpsc::UnboundedSender<Answer>,
) {
    // A view acts through the same facade it reads through, and a refusal is
    // the core's own sentence rather than this layer's opinion of it.
    //
    // A reply-carrying command takes a sender the wire deliberately does not
    // carry, and each carries its OWN reply type - a spawned thread answers
    // with a `ThreadSpawnReply`, a despawn with a `DespawnResult`, the review
    // writes with a `bool` and a `ReviewSet`, and a biometric release with the
    // blob. So the channel is built per arm and handed to the shared helper
    // with its own receiver: one channel cannot carry several answers. **A
    // variant missing here hangs its caller**:
    // it falls to the fire-and-forget arm below with no sender, the
    // workspace answers nobody, and the client waits for ever (measured live
    // on the delete, 2026-10-17).
    match command {
        Command::SpawnThread {
            project_key,
            label,
            charter,
            spawned_by,
            resume_existing,
            kick,
            resume_kick,
            interactive,
            mcp_families,
            cwd,
            engine,
            from_boot_respawn,
            ..
        } => {
            let (tx, rx) = oneshot::channel();
            let command = Command::SpawnThread {
                project_key,
                label,
                charter,
                spawned_by,
                resume_existing,
                kick,
                resume_kick,
                interactive,
                mcp_families,
                cwd,
                engine,
                from_boot_respawn,
                return_to: Some(tx),
            };
            answered(state, command, to, rx, reply_tx);
        }
        Command::DespawnThread { project_key, label, force, .. } => {
            let (tx, rx) = oneshot::channel();
            let command = Command::DespawnThread { project_key, label, force, respond: Some(tx) };
            answered(state, command, to, rx, reply_tx);
        }
        Command::UpsertReviewThread { project, branch, thread, origin, sent_words, .. } => {
            let (tx, rx) = oneshot::channel();
            let command = Command::UpsertReviewThread {
                project,
                branch,
                thread,
                origin,
                sent_words,
                respond: Some(tx),
            };
            answered(state, command, to, rx, reply_tx);
        }
        Command::DeleteReviewThread { project, branch, thread_id, .. } => {
            let (tx, rx) = oneshot::channel();
            let command =
                Command::DeleteReviewThread { project, branch, thread_id, respond: Some(tx) };
            answered(state, command, to, rx, reply_tx);
        }
        Command::SubmitReview { project, branch, summary, thread_ids, origin, .. } => {
            let (tx, rx) = oneshot::channel();
            let command = Command::SubmitReview {
                project,
                branch,
                summary,
                thread_ids,
                origin,
                respond: Some(tx),
            };
            answered(state, command, to, rx, reply_tx);
        }
        Command::BiometricRelease { enrolment, purpose, .. } => {
            let (tx, rx) = oneshot::channel();
            let command = Command::BiometricRelease { enrolment, purpose, respond: Some(tx) };
            answered(state, command, to, rx, reply_tx);
        }
        Command::BiometricRewrite { enrolment, purpose, blob, .. } => {
            let (tx, rx) = oneshot::channel();
            let command = Command::BiometricRewrite { enrolment, purpose, blob, respond: Some(tx) };
            answered(state, command, to, rx, reply_tx);
        }
        // Every other command is fire-and-forget: success sends nothing
        // extra, because the update arrives through the subscription the
        // client already has.
        other => {
            // A reply-carrying variant added without an arm lands here: a
            // refusal is answered below, a success is not, so its caller
            // hangs (a despawn-shaped one has no client bound at all). Caught
            // in debug rather than allowed to pass.
            debug_assert!(
                !answers_through_a_reply(&other),
                "a reply-carrying command reached the fire-and-forget arm",
            );
            if let Err(refusal) = state.surface.dispatch(other) {
                let body = serde_json::Value::String(refusal.to_string());
                let _ = reply_tx
                    .send(Answer::Reply(Box::new(ServerMessage::Reply { reply_to: to, body })));
            }
        }
    }
}

/// One document read's outcome, as the asking client reads it: the answer
/// with the document's bytes base64, or the refusal under the seat that
/// asked - the seat is what lets a client holding several seats drain only
/// its own.
fn document_answer(
    surface: &ViewSurface,
    seat: &SessionSlot,
    outcome: Result<DocumentRead, String>,
) -> ServerMessage {
    let read = match outcome {
        Ok(read) => read,
        Err(why) => {
            return ServerMessage::Error {
                what: "document_read".to_owned(),
                why,
                seat: Some(seat.clone()),
                dispatch_id: None,
            };
        }
    };
    // The document's own review: the scope key IS the document, so this is
    // the whole of its comments - a store that cannot answer refuses the
    // read rather than drawing an uncommented document.
    let scope = forge_primitives::review::doc_scope_ref(&read.path.to_string_lossy());
    let held = surface.reviews(seat.project(), &scope);
    let (threads, reviews) = match (held.threads, held.reviews) {
        (Ok(threads), Ok(reviews)) => (threads, reviews),
        (threads, reviews) => {
            let why = threads.err().or(reviews.err()).unwrap_or_default();
            return ServerMessage::Error {
                what: "document_read".to_owned(),
                why: format!("the document's review could not be read: {why}"),
                seat: Some(seat.clone()),
                dispatch_id: None,
            };
        }
    };
    // **Each thread is placed against this document as it reads now**, the
    // code review's re-anchoring over the whole file: a revision that moved
    // a thread's line carries the new line with it, and one whose line is
    // gone carries an outdated landing rather than no landing at all. A
    // read whose bytes are not text has no lines to place against, and its
    // threads ride unplaced.
    let lines: Option<Vec<String>> = if threads.is_empty() {
        None
    } else {
        std::str::from_utf8(&read.bytes).ok().map(|text| {
            // A client's TextDecoder drops exactly one leading UTF-8 BOM;
            // strip the same one so its first captured line is this side's.
            // An empty text has one empty line, as the client's split does.
            let text = text.strip_prefix('\u{feff}').unwrap_or(text);
            if text.is_empty() {
                vec![String::new()]
            } else {
                text.lines().map(str::to_owned).collect()
            }
        })
    };
    let threads: Vec<ReviewedThreadWire> = surface
        .place_document_threads(threads, lines.as_deref())
        .into_iter()
        .map(|held| ReviewedThreadWire {
            thread: held.thread,
            resolution: held.placement.map(placement_wire),
        })
        .collect();
    ServerMessage::DocumentRead {
        session: seat.clone(),
        path: read.path.to_string_lossy().into_owned(),
        document_kind: read.kind,
        bytes: base64::engine::general_purpose::STANDARD.encode(&read.bytes),
        reviewable: read.reviewable,
        content_hash: read.content_hash.to_string(),
        threads,
        reviews,
    }
}

/// The operation a dispatch refusal names, which a client routes by.
///
/// `dispatch` alone does not say which of a client's commands was refused,
/// and an answer to a draft the core no longer holds is drawn where that
/// draft's dock stood - the dock itself is gone by then. Every arm that
/// refuses a dispatch builds the tag here, so the two cannot drift.
fn refusal_tag(refusal: &DispatchError) -> &'static str {
    match refusal {
        // The draft is gone: the card stands down and the reason is drawn
        // where it stood.
        DispatchError::NoDraftWaiting { .. } => "respond_slack_post",
        // The draft is still waiting, so the card must come back: its own
        // tag, because one tag cannot route two opposite outcomes.
        DispatchError::EmptySlackFeedback { .. } => "empty_slack_feedback",
        DispatchError::NoBrowserHandOffWaiting { .. } => "respond_browser_hand_off",
        DispatchError::NoTerminalHandOffWaiting { .. } => "respond_terminal_hand_off",
        DispatchError::NoSettingsWriteWaiting { .. } => "respond_settings_write",
        DispatchError::NoVaultAskWaiting { .. } => "respond_vault_ask",
        DispatchError::NoDocumentHandOffWaiting { .. } => "respond_document_hand_off",
        _ => "dispatch",
    }
}

/// The words a review write sends, the seat they were the reader's in, and
/// what the write's own reply says when it landed.
///
/// The composer's own fold sees prompt rows and answers; a review or document
/// comment mints neither, so this is the one place the seat's landed take
/// learns the words left (#2283). **The words are the press's own**, as an
/// ask's `answered_with` states its: the thread carries every turn it ever
/// had, so scanning them would spend a take on an old comment saying the same
/// thing (#2283).
struct SentWords {
    seat: SessionSlot,
    words: String,
    /// Whether the command's reply says the store took the write.
    landed: fn(&serde_json::Value) -> bool,
}

/// Whether an upsert's reply says the store took the write.
fn upsert_landed(body: &serde_json::Value) -> bool {
    body.as_bool() == Some(true)
}

/// Whether a submit's reply carries a sealed round, which `null` does not.
fn submit_landed(body: &serde_json::Value) -> bool {
    !body.is_null()
}

fn words_sent(command: &Command) -> Option<SentWords> {
    match command {
        Command::UpsertReviewThread { origin: Some(seat), sent_words: Some(words), .. } => {
            Some(SentWords { seat: seat.clone(), words: words.clone(), landed: upsert_landed })
        }
        Command::SubmitReview { origin, summary: Some(words), .. } => {
            Some(SentWords { seat: origin.clone(), words: words.clone(), landed: submit_landed })
        }
        _ => None,
    }
}

/// One refused dispatch, as the frame the asking client reads: the operation
/// the refusal names, the core's own words, and the dispatch id the press
/// that made it minted - echoed so a press can attribute this refusal to
/// itself rather than to whatever was pressed last.
fn dispatch_refusal(refusal: &DispatchError, dispatch_id: Option<u64>) -> ServerMessage {
    ServerMessage::Error {
        what: refusal_tag(refusal).to_owned(),
        why: refusal.to_string(),
        seat: None,
        dispatch_id,
    }
}

/// **Which hand sent what** (issue #2372: a parked hand-off's answer arrived
/// over the socket and could not be attributed - no dispatch named its
/// connection). Logged where a command is actually dispatched: a refusal
/// never was.
fn dispatched(me: u64, command: &Command) {
    tracing::debug!(
        target: "forge_server::transport",
        event_name = "command_dispatched",
        client = me,
        command = ?command,
        "a client command reached the dispatch",
    );
}

/// Whether a command reports its outcome through the reply rather than
/// through an update on the subscription.
///
/// These are the ones with nothing behind them on the wire: a client that
/// omits `reply_to` for one of them has no second way to learn what happened.
/// A biometric release's reply is the blob itself, so it is one of them by
/// construction.
fn answers_through_a_reply(command: &Command) -> bool {
    matches!(
        command,
        Command::SpawnThread { .. }
            | Command::DespawnThread { .. }
            | Command::UpsertReviewThread { .. }
            | Command::DeleteReviewThread { .. }
            | Command::SubmitReview { .. }
            | Command::BiometricRelease { .. }
            | Command::BiometricRewrite { .. }
            // The file uploads are the transport's own, answered from the
            // inbox registry before the workspace sees them.
            | Command::FileUploadBegin { .. }
            | Command::FileUploadResume { .. }
            | Command::FileUploadEnd { .. }
    )
}

/// Run one blocking inbox operation off the connection's loop.
///
/// A `JoinError` is the blocking pool losing the task, not the operation
/// refusing: it is said in its own words so a client does not read a
/// crash as a full disk.
async fn blocking<T, F>(work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| format!("the upload writer ended without answering: {error}"))?
}

/// One value as a reply body.
fn encode<T: serde::Serialize>(value: T) -> Result<serde_json::Value, String> {
    serde_json::to_value(value).map_err(|error| format!("the answer could not be encoded: {error}"))
}

/// Answer one of the file-upload commands from the transport's own inbox.
///
/// **The workspace has no part in an upload**: the registry, the partials
/// and the inbox write are the socket's, because the chunks that follow are
/// binary frames it alone sees. `None` is a command this is not about.
async fn upload_answer(
    state: &TransportState,
    command: &Command,
    me: u64,
) -> Option<serde_json::Value> {
    let uploads = Arc::clone(&state.uploads);
    let answer = match command {
        Command::FileUploadBegin { key, files } => {
            let key = key.clone();
            let files = files.clone();
            blocking(move || uploads.begin(&key, &files, me).and_then(encode)).await
        }
        Command::FileUploadResume { key, upload_id } => {
            let key = key.clone();
            let upload_id = *upload_id;
            blocking(move || uploads.resume(&key, upload_id, me).and_then(encode)).await
        }
        Command::FileUploadEnd { key, upload_id } => {
            let key = key.clone();
            let upload_id = *upload_id;
            blocking(move || uploads.end(&key, me, upload_id).and_then(encode)).await
        }
        _ => return None,
    };
    Some(match answer {
        Ok(body) => body,
        // **A refusal rides the reply**, as every reply-carrying command's
        // does: a client that awaited it learns why in the core's words.
        Err(why) => serde_json::Value::String(why),
    })
}

/// One stretch of a seat's own stream, read off the connection loop.
async fn seat_range(
    state: &Arc<TransportState>,
    slot: SessionSlot,
    epoch: Option<forge_primitives::SessionId>,
    from: u64,
    to: u64,
) -> ServerMessage {
    #[cfg(any(test, feature = "testing"))]
    state.conversations.pass_the_read_hold().await;
    let cap = state.surface.tool_record_cap_bytes();
    let Some(cwd) = state.surface.roster().cwd_for(&slot) else {
        return ServerMessage::Error {
            what: "seat_range".to_owned(),
            why: format!("forge holds no session for {}", slot.display()),
            seat: Some(slot),
            dispatch_id: None,
        };
    };
    // **The numbers belong to an occupant.** A seat whose occupant has
    // changed started counting again from one, so a repair across the two
    // would splice one conversation onto another: the client is told to read
    // the seat again rather than handed frames that look like an answer.
    if state.surface.header(&slot).session_id != epoch {
        return ServerMessage::Error {
            what: "seat_range".to_owned(),
            why: "the seat's occupant has changed since those numbers were minted".to_owned(),
            seat: Some(slot),
            dispatch_id: None,
        };
    }
    let frames = match state.surface.seat_oldest_kept_seq(&slot) {
        // The window still holds the range's front, so it holds all of it:
        // the frames cross as they were emitted.
        Some(oldest) if oldest <= from => state
            .surface
            .seat_frames_between(&slot, from, to)
            .into_iter()
            .filter_map(|frame| {
                // **The same stripper every other path to a client goes
                // through.** The ring holds what the fanout emitted, and a
                // frame that carries the history an epoch hands over must not
                // ride a client frame (#2157) - nor lean on the socket's size
                // bound. The transcript branch builds only `ChatAppended`, so
                // this is the branch that can hold one.
                Some(SeatFrameWire {
                    seq: frame.seq?,
                    update: for_a_client(Arc::unwrap_or_clone(frame.update), cap),
                })
            })
            .collect(),
        // The window has shed it, so the transcript answers.
        _ => transcript_frames(state, &slot, &cwd, from, to).await,
    };
    ServerMessage::SeatFrames { slot, epoch, frames }
}

/// One document read, served off the connection loop.
async fn document_read(
    state: &Arc<TransportState>,
    session: SessionSlot,
    path: String,
    reviewable: bool,
) -> ServerMessage {
    #[cfg(any(test, feature = "testing"))]
    state.conversations.pass_the_read_hold().await;
    let surface = Arc::clone(&state.surface);
    let seat = session.clone();
    let outcome =
        tokio::task::spawn_blocking(move || surface.read_document(&seat, &path, reviewable))
            .await
            .unwrap_or_else(|join| Err(join.to_string()));
    document_answer(&state.surface, &session, outcome)
}

/// One commit's diff scan, served off the connection loop.
async fn commit_diff(
    state: &Arc<TransportState>,
    session: SessionSlot,
    sha: String,
) -> ServerMessage {
    #[cfg(any(test, feature = "testing"))]
    state.conversations.pass_the_read_hold().await;
    // The same seat resolution the session record takes, so a commit scope
    // reads the tree the record's own content read.
    let Some(cwd) = state.surface.roster().cwd_for(&session) else {
        return ServerMessage::Error {
            what: "commit_diff".to_owned(),
            why: format!("forge holds no session for {}", session.display()),
            seat: Some(session),
            dispatch_id: None,
        };
    };
    // A `sha` git cannot read answers the scan's own `scan_failed` layer, not
    // an error: a read that could not run is not a read that answered empty,
    // and the client draws each as itself.
    let content = forge_workspace::env::git_diff::content::scan_commit(&cwd, &sha).await;
    ServerMessage::CommitDiff { sha, files: content.files, truncated: content.truncated }
}

/// One file's content at a scope, served off the connection loop.
async fn file_content(
    state: &Arc<TransportState>,
    session: SessionSlot,
    path: String,
    sha: Option<String>,
) -> ServerMessage {
    #[cfg(any(test, feature = "testing"))]
    state.conversations.pass_the_read_hold().await;
    // The seat resolution the document read takes, so a file reads out of the
    // tree the record's own content read describes. A read that could not run
    // answers as itself rather than as an error - the refusal's own sentence
    // rides the `failed` arm, and a page draws that arm as the absence of a
    // control rather than as a broken file.
    let content = match state.surface.file_content(&session, &path, sha.as_deref()).await {
        Ok(read) => FileContentWire::Read { lines: read.lines, truncated: read.truncated },
        Err(why) => FileContentWire::Failed { why },
    };
    ServerMessage::FileContent { session, path, sha, content }
}

/// The epoch `seat`'s stream is on, as this connection last observed it.
fn epoch_of(epochs: &std::sync::Mutex<HashMap<SessionSlot, u64>>, seat: &SessionSlot) -> u64 {
    epochs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(seat).copied().unwrap_or(0)
}

/// Record the stream epoch a seat's arriving frame was minted in and answer
/// the epoch that frame carries.
///
/// The epoch is stamped at the fanout's seal mint, so it does not depend on
/// which seals this connection happened to observe; a slotless or take frame
/// carries `0`. The map keeps the newest epoch seen so an outcome built before
/// an epoch change is refused when it lands.
fn note_update_epoch(settles: &mut Settles, update: &SessionUpdate, epoch: u64) -> u64 {
    if let Some(seat) = update.slot() {
        let mut epochs = settles.epochs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let held = epochs.entry(seat.clone()).or_insert(0);
        if epoch > *held {
            *held = epoch;
        }
    }
    epoch
}

/// Whether this connection watches `seat` as a session subject, including a
/// read still in flight for it.
fn watches_session(watching: &Watching, seat: &SessionSlot) -> bool {
    watching
        .subjects
        .iter()
        .chain(watching.reading.iter())
        .any(|what| matches!(what, Subject::Session(watched) if watched == seat))
}

/// Whether this connection holds a completed session subscription for `seat`.
fn subscribed_session(watching: &Watching, seat: &SessionSlot) -> bool {
    watching
        .subjects
        .iter()
        .any(|what| matches!(what, Subject::Session(watched) if watched == seat))
}

/// Forward one update through this connection's write path.
///
/// **A seat with a delta in flight has its later updates buffered**, in
/// arrival order, so they can never overtake the delta the turn end owed.
/// Other seats' updates and every other connection branch keep moving; the
/// buffer is released when the delta's outcome lands.
async fn pump_update<S>(
    socket: &mut ClientSocket<S>,
    state: &Arc<TransportState>,
    watching: &Watching,
    held: &mut Batch,
    seal_pending: &mut Option<oneshot::Receiver<()>>,
    settles: &mut Settles,
    item: PendingUpdate,
) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin + Send,
{
    let PendingUpdate { seq, update, epoch } = item;
    if let Some(seat) = update.slot()
        && settles.in_flight.contains(seat)
    {
        let bytes = update_json_bytes(&update);
        settles
            .pending
            .entry(seat.clone())
            .or_default()
            .push(PendingUpdate { seq, update, epoch }, bytes);
        return Ok(());
    }
    let turn_end = match &*update {
        SessionUpdate::TurnComplete { key, .. } | SessionUpdate::TurnCancelled { key } => {
            Some(key.clone())
        }
        _ => None,
    };
    if is_seal(&update) {
        batch::flush(socket, held.take()).await?;
        let seal = SeatUpdate { seq, epoch, update };
        batch::flush(socket, vec![seal]).await?;
        *seal_pending = Some(socket.flush_tracked());
    } else if is_dictate(&update) && seal_written(seal_pending) {
        send_control(
            socket,
            ServerMessage::Update { update: Box::new(Arc::unwrap_or_clone(update)), seq, span: 1 },
        )?;
    } else {
        held.push(Instant::now(), SeatUpdate { seq, epoch, update });
        // **The turn end goes out with its settled rows** (rule 32): flush
        // the batch through this frame, then let the off-loop build push the
        // turns the fold settled, before any later update for this seat.
        if let Some(seat) = turn_end
            && watches_session(watching, &seat)
        {
            if let Some(seq) = seq {
                batch::flush(socket, held.take()).await?;
                start_settle(socket, state, settles, &seat, seq, epoch);
            } else {
                tracing::debug!(
                    event_name = "settled_turns_no_seq",
                    slot = %seat.display(),
                    "the turn-end update carried no seat sequence number, so no settled-turn \
                     delta follows; the live frames stand",
                );
            }
        }
    }
    Ok(())
}

/// Delivers a settled-turn outcome however its build ends, including a panic
/// in the spawned task: a build that panicked would otherwise leave its seat
/// in flight for the connection's life and hold every later update for it.
struct SettleOutcomeGuard {
    seat: SessionSlot,
    seq: u64,
    epoch: u64,
    deflate: bool,
    results: mpsc::UnboundedSender<SettleOutcome>,
    delivered: bool,
}

impl SettleOutcomeGuard {
    fn deliver(mut self, outcome: SettleOutcome) {
        self.delivered = true;
        let _ = self.results.send(outcome);
    }
}

impl Drop for SettleOutcomeGuard {
    fn drop(&mut self) {
        if self.delivered || !std::thread::panicking() {
            return;
        }
        tracing::error!(
            event_name = "settled_turns_task_panicked",
            slot = %self.seat.display(),
            seq = self.seq,
            epoch = self.epoch,
            "the settled-turn delta task panicked; the seat's in-flight mark is released with \
             a reread cue",
        );
        let _ = self.results.send(SettleOutcome {
            seat: self.seat.clone(),
            seq: self.seq,
            epoch: self.epoch,
            frame: reread_frame_now(self.deflate, &self.seat, self.seq),
        });
    }
}

/// Start one turn-end delta's off-loop build and mark the seat in flight so
/// later updates for it wait behind the delta.
fn start_settle<S>(
    socket: &ClientSocket<S>,
    state: &Arc<TransportState>,
    settles: &mut Settles,
    seat: &SessionSlot,
    seq: u64,
    epoch: u64,
) {
    if !settles.in_flight.insert(seat.clone()) {
        // Unreachable today: `pump_update` buffers every later update for a
        // seat while it is in flight and `start_settle` is called only from
        // there. Kept as a guard so a future caller cannot start two builds
        // for one seat and lose the first outcome's mark.
        return;
    }
    let state = Arc::clone(state);
    let epochs = Arc::clone(&settles.epochs);
    let results = settles.results.clone();
    let seat = seat.clone();
    let deflate = socket.deflate;
    tokio::spawn(async move {
        let guard = SettleOutcomeGuard {
            seat: seat.clone(),
            seq,
            epoch,
            deflate,
            results: results.clone(),
            delivered: false,
        };
        let built = tokio::time::timeout(
            SETTLE_BUILD_BOUND,
            build_settle_outcome(&state, epochs, &seat, seq, epoch, deflate),
        )
        .await;
        let outcome = if let Ok(outcome) = built {
            outcome
        } else {
            tracing::warn!(
                event_name = "settled_turns_build_timed_out",
                slot = %seat.display(),
                seq,
                epoch,
                timeout_ms = u64::try_from(SETTLE_BUILD_BOUND.as_millis()).unwrap_or(u64::MAX),
                "the settled-turn delta build exceeded its bound; a reread cue follows",
            );
            reread_outcome(&seat, seq, epoch, deflate, &state).await
        };
        guard.deliver(outcome);
    });
}

/// Encode one built `SettledTurns` body as the frame a client received,
/// compressing on the blocking pool so a large delta's fast-gzip never runs
/// on a runtime worker.
///
/// **A body under the compression threshold, or a connection that did not
/// declare deflate, is a cheap copy** and skips the blocking pool. **A
/// compression that panics falls back to the plain text frame**, the same as
/// a gzip `Err` in `frame_for_flag`, so the delta still crosses; a cancelled
/// compression (runtime shutdown) sends nothing.
async fn compress_frame(
    deflate: bool,
    text: Arc<str>,
    slot: &SessionSlot,
    seq: u64,
    state: &Arc<TransportState>,
) -> Option<Message> {
    if !deflate || text.len() < COMPRESSED_MIN_BYTES {
        return Some(frame_for_flag(deflate, &text));
    }
    let body = Arc::clone(&text);
    #[cfg(any(test, feature = "testing"))]
    let state_for_compress = Arc::clone(state);
    #[cfg(not(any(test, feature = "testing")))]
    let _ = state;
    match tokio::task::spawn_blocking(move || {
        #[cfg(any(test, feature = "testing"))]
        state_for_compress.conversations.maybe_panic_settled_compress();
        frame_for_flag(deflate, &body)
    })
    .await
    {
        Ok(frame) => Some(frame),
        Err(error) if error.is_panic() => {
            tracing::error!(
                event_name = "settled_turns_compress_panicked",
                slot = %slot.display(),
                seq,
                error = %error,
                "the settled-turn delta's compression panicked; an uncompressed text frame \
                 follows",
            );
            Some(Message::Text(text.as_ref().to_owned().into()))
        }
        Err(error) => {
            tracing::debug!(
                event_name = "settled_turns_compress_cancelled",
                slot = %slot.display(),
                seq,
                error = %error,
                "the settled-turn delta's compression was cancelled, as at runtime shutdown; no \
                 frame follows",
            );
            None
        }
    }
}

/// The explicit re-read cue frame, encoded synchronously for a panic guard
/// that cannot await. The frame is tiny, so no blocking pool is needed.
fn reread_frame_now(deflate: bool, seat: &SessionSlot, seq: u64) -> Option<Message> {
    let message =
        ServerMessage::SettledTurns { slot: seat.clone(), turns: Vec::new(), seq, reread: true };
    serde_json::to_string(&message).ok().map(|text| frame_for_flag(deflate, &text))
}

/// Build the explicit re-read cue frame off the connection loop.
async fn reread_frame(
    deflate: bool,
    seat: &SessionSlot,
    seq: u64,
    state: &Arc<TransportState>,
) -> Option<Message> {
    let message =
        ServerMessage::SettledTurns { slot: seat.clone(), turns: Vec::new(), seq, reread: true };
    match serde_json::to_string(&message) {
        Ok(text) => compress_frame(deflate, Arc::from(text), seat, seq, state).await,
        Err(error) => {
            tracing::error!(
                event_name = "settled_turns_reread_encode_failed",
                slot = %seat.display(),
                seq,
                error = %error,
                "the settled-turn reread cue could not be encoded; no cue follows",
            );
            None
        }
    }
}

/// A reread-cue outcome for a subscribed seat whose turn end's rows could
/// not be built.
async fn reread_outcome(
    seat: &SessionSlot,
    seq: u64,
    epoch: u64,
    deflate: bool,
    state: &Arc<TransportState>,
) -> SettleOutcome {
    SettleOutcome {
        seat: seat.clone(),
        seq,
        epoch,
        frame: reread_frame(deflate, seat, seq, state).await,
    }
}

/// The encoded frame for one cached settled delta in this connection's wire
/// form: the shared clone when a connection already encoded it, otherwise
/// `compress_frame` and remembered for the next subscriber.
async fn settled_frame(
    frames: &Arc<SettledFrames>,
    deflate: bool,
    seat: &SessionSlot,
    seq: u64,
    state: &Arc<TransportState>,
) -> Option<Message> {
    if let Some(frame) = frames.cached(deflate) {
        return Some(frame);
    }
    let frame = compress_frame(deflate, frames.text(), seat, seq, state).await?;
    frames.remember(deflate, frame.clone());
    Some(frame)
}

/// What one off-loop build produced.
enum SettleBuild {
    /// The seat's stream moved to a new epoch before the span was read.
    StaleEpoch,
    /// The copy no longer holds the turn-end span.
    MissingSpan,
    /// The span settled no rows, under the copy generation it was read at.
    Empty(u64),
    /// The serialised `SettledTurns` frame and the copy generation it was
    /// built under.
    Delta(String, u64),
    /// The frame could not be encoded.
    EncodeFailed(String),
}

/// Build, cache and encode one turn end's `SettledTurns` frame off the
/// connection's loop.
///
/// **The delta is a pure function of the seat, seq, epoch, occupant, budget
/// and cap**, so the first subscriber to build it shares the serialised frame
/// with the next through the conversations cache, and a second asking for the
/// same key while the first builds waits for it (single flight). The reading
/// guard keeps the budget off the seat from catch-up through the build's
/// snapshot.
async fn build_settle_outcome(
    state: &Arc<TransportState>,
    epochs: Arc<std::sync::Mutex<HashMap<SessionSlot, u64>>>,
    seat: &SessionSlot,
    seq: u64,
    scheduled_epoch: u64,
    deflate: bool,
) -> SettleOutcome {
    let none = || SettleOutcome { seat: seat.clone(), seq, epoch: scheduled_epoch, frame: None };
    let stale_epoch = |state: &Arc<TransportState>, reason: &'static str| -> SettleOutcome {
        let current = epoch_of(&epochs, seat);
        let copy_epoch = state.conversations.stream_epoch(seat);
        tracing::debug!(
            event_name = "settled_turns_stale_epoch",
            slot = %seat.display(),
            seq,
            scheduled_epoch,
            current_epoch = current,
            copy_epoch,
            reason,
            "the seat's stream or held copy moved to a new epoch; the stale delta is skipped",
        );
        state.conversations.drop_stale_settled_deltas(seat);
        none()
    };
    let current = epoch_of(&epochs, seat);
    if current > scheduled_epoch {
        return stale_epoch(state, "before the turn-end delta was built");
    }
    // **A frame minted in one epoch must not read a copy reseeded for another**:
    // a copy past the scheduled epoch is stale and a replacement is coming. A
    // copy behind it is the fold lagging across a seal, waited on bounded for
    // the copy to reach the scheduled epoch before any catch-up reads it.
    match copy_epoch_state(state, seat, scheduled_epoch).await {
        CopyEpoch::Ahead => {
            return stale_epoch(state, "the held copy moved to a new epoch before catch-up");
        }
        CopyEpoch::Current | CopyEpoch::Behind => {}
    }
    // **The budget stays off the seat while the delta is caught up and read**,
    // so an eviction cannot drop the copy between the catch-up and the build.
    let _reading = state.conversations.reading(seat);
    let occupant = state.surface.header(seat).session_id;
    let budget = state.surface.more_page_cap_bytes();
    let cap = state.surface.tool_record_cap_bytes();
    let key = SettledDeltaKey::new(seat, seq, scheduled_epoch, occupant.as_ref(), budget, cap);
    // **One build per key.** A cache hit reuses the frame; a second connection
    // that misses while another build is in flight waits for that build and
    // looks the cache up again rather than building the same frame twice.
    let started = Instant::now();
    let _guard = loop {
        match state.conversations.begin_settled_delta(&key) {
            SettledDeltaClaim::Cached(SettledDeltaLookup::Frame(frames)) => {
                let frame = settled_frame(&frames, deflate, seat, seq, state).await;
                return SettleOutcome { seat: seat.clone(), seq, epoch: scheduled_epoch, frame };
            }
            SettledDeltaClaim::Cached(SettledDeltaLookup::Nothing | SettledDeltaLookup::Miss) => {
                return none();
            }
            SettledDeltaClaim::Owner(guard) => break guard,
            SettledDeltaClaim::Wait(flight) => {
                let remaining = SETTLE_BUILD_BOUND.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    tracing::warn!(
                        event_name = "settled_turns_wait_timed_out",
                        slot = %seat.display(),
                        seq,
                        epoch = scheduled_epoch,
                        "the settled-turn delta build waited past its bound for another build; a \
                         reread cue follows",
                    );
                    return reread_outcome(seat, seq, scheduled_epoch, deflate, state).await;
                }
                flight.wait(remaining).await;
            }
        }
    };
    #[cfg(any(test, feature = "testing"))]
    state.conversations.note_settled_build();
    // A test's hold parks here, after the build is claimed and before any
    // copy is read, so an epoch change can be put into the window on purpose.
    #[cfg(any(test, feature = "testing"))]
    state.conversations.pass_the_settled_hold().await;
    #[cfg(any(test, feature = "testing"))]
    state.conversations.maybe_panic_settled();
    let current = epoch_of(&epochs, seat);
    if current > scheduled_epoch {
        return stale_epoch(state, "the seat's stream opened a new epoch while this delta waited");
    }
    if copy_epoch_state(state, seat, scheduled_epoch).await == CopyEpoch::Ahead {
        return stale_epoch(state, "the held copy moved to a new epoch while this delta waited");
    }
    let occupant_now = state.surface.header(seat).session_id;
    if occupant_now.as_ref() != occupant.as_ref() {
        tracing::debug!(
            event_name = "settled_turns_occupant_mismatch",
            slot = %seat.display(),
            seq,
            "the seat's occupant moved while the turn-end delta waited; a reread cue follows",
        );
        state.conversations.drop_stale_settled_deltas(seat);
        return reread_outcome(seat, seq, scheduled_epoch, deflate, state).await;
    }
    if let Err(reason) = catch_up(state, seat, seq, Some(scheduled_epoch)).await {
        // **A stale build is silent, not a copy-behind failure**: re-check the
        // connection epoch, the copy's epoch and the occupant before blaming
        // the catch-up. Only a genuine failure logs copy-behind and sends the
        // reread cue.
        let current = epoch_of(&epochs, seat);
        let copy_epoch = state.conversations.stream_epoch(seat);
        let copy_own = state.conversations.copy_stream_epoch(seat);
        let occupant_now = state.surface.header(seat).session_id;
        if current > scheduled_epoch
            || copy_epoch > scheduled_epoch
            || copy_own.is_some_and(|epoch| epoch > scheduled_epoch)
            || occupant_now.as_ref() != occupant.as_ref()
        {
            return stale_epoch(
                state,
                "the seat's stream, copy or occupant moved before catch-up completed",
            );
        }
        match reason {
            NotReady::Missing => tracing::warn!(
                event_name = "settled_turns_copy_behind",
                slot = %seat.display(),
                seq,
                reason = "missing",
                "the subscribed seat holds no conversation copy for its turn-end delta; a reread \
                 cue follows",
            ),
            NotReady::Behind => tracing::debug!(
                event_name = "settled_turns_copy_behind",
                slot = %seat.display(),
                seq,
                reason = "behind",
                "the seat's copy could not be brought to the turn-end frame because its window \
                 no longer reaches it; a reread cue follows",
            ),
            NotReady::AwaitsSeal => tracing::debug!(
                event_name = "settled_turns_copy_behind",
                slot = %seat.display(),
                seq,
                reason = "awaits_seal",
                "the seat's copy awaits its epoch seal, so a reread cue follows",
            ),
            NotReady::Failed => tracing::debug!(
                event_name = "settled_turns_copy_behind",
                slot = %seat.display(),
                seq,
                reason = "fill_failed",
                "the seat's fill did not run to completion, so a reread cue follows",
            ),
            NotReady::Stale => tracing::debug!(
                event_name = "settled_turns_copy_behind",
                slot = %seat.display(),
                seq,
                reason = "epoch_lag",
                "the seat's copy did not reach the turn-end epoch, so a reread cue follows",
            ),
        }
        return reread_outcome(seat, seq, scheduled_epoch, deflate, state).await;
    }
    let current = epoch_of(&epochs, seat);
    if current > scheduled_epoch {
        return stale_epoch(
            state,
            "the seat's stream opened a new epoch while this delta caught up",
        );
    }
    if copy_epoch_state(state, seat, scheduled_epoch).await == CopyEpoch::Ahead {
        return stale_epoch(state, "the held copy moved to a new epoch while this delta caught up");
    }
    let occupant_now = state.surface.header(seat).session_id;
    if occupant_now.as_ref() != occupant.as_ref() {
        tracing::debug!(
            event_name = "settled_turns_occupant_mismatch",
            slot = %seat.display(),
            seq,
            "the seat's occupant moved while the turn-end delta was caught up; a reread cue \
             follows",
        );
        state.conversations.drop_stale_settled_deltas(seat);
        return reread_outcome(seat, seq, scheduled_epoch, deflate, state).await;
    }
    let Some(held) = state.conversations.get(seat) else {
        tracing::warn!(
            event_name = "settled_turns_copy_missing",
            slot = %seat.display(),
            seq,
            "the subscribed seat's held conversation disappeared before its turn-end delta \
             could be built; a reread cue follows",
        );
        return reread_outcome(seat, seq, scheduled_epoch, deflate, state).await;
    };
    if !held.holds_occupant(occupant_now.as_ref()) {
        tracing::debug!(
            event_name = "settled_turns_occupant_mismatch",
            slot = %seat.display(),
            seq,
            "the held copy belongs to another occupant than the seat's header; a reread cue \
             follows",
        );
        state.conversations.drop_stale_settled_deltas(seat);
        return reread_outcome(seat, seq, scheduled_epoch, deflate, state).await;
    }
    let seat_for_build = seat.clone();
    #[cfg(any(test, feature = "testing"))]
    let state_for_build = Arc::clone(state);
    let built = tokio::task::spawn_blocking(move || {
        #[cfg(any(test, feature = "testing"))]
        state_for_build.conversations.maybe_panic_settled_fold();
        #[cfg(any(test, feature = "testing"))]
        state_for_build.conversations.pass_the_settled_snapshot_hold();
        // **The snapshot is copied under the copy's lock and the fold and
        // serialisation run outside it**, so a delta build never blocks the
        // stream fold on this seat's lock. The copy's own epoch is checked
        // under that lock, before the span is read, so a superseded frame
        // never reads a reseeded copy's rows.
        let (snapshot, generation) = match held
            .read(|conversation| SettledSnapshot::of(conversation, seq, scheduled_epoch))
        {
            SettledRead::StaleEpoch => return SettleBuild::StaleEpoch,
            SettledRead::MissingSpan => return SettleBuild::MissingSpan,
            SettledRead::Ready(snapshot, generation) => (snapshot, generation),
        };
        let turns = snapshot.build(budget, Some((cap, &seat_for_build)));
        if turns.is_empty() {
            return SettleBuild::Empty(generation);
        }
        #[cfg(any(test, feature = "testing"))]
        if state_for_build.conversations.maybe_fail_settled_encode() {
            return SettleBuild::EncodeFailed("test: encode failed on purpose".to_owned());
        }
        let message =
            ServerMessage::SettledTurns { slot: seat_for_build.clone(), turns, seq, reread: false };
        match serde_json::to_string(&message) {
            Ok(text) => SettleBuild::Delta(text, generation),
            Err(error) => SettleBuild::EncodeFailed(error.to_string()),
        }
    })
    .await;
    // A test's hold parks here, after the snapshot and fold and before the
    // cache write, so a reseed can be put into that window on purpose.
    #[cfg(any(test, feature = "testing"))]
    state.conversations.pass_the_settled_write_hold().await;
    match built {
        Ok(SettleBuild::StaleEpoch) => {
            stale_epoch(state, "the copy moved to a new epoch before the turn-end span was read")
        }
        Ok(SettleBuild::Empty(generation)) => {
            if epoch_of(&epochs, seat) == scheduled_epoch
                && state.conversations.stream_epoch(seat) == scheduled_epoch
                && state.surface.header(seat).session_id.as_ref() == occupant.as_ref()
            {
                let _ = state.conversations.cache_settled_delta(&key, generation, None);
            }
            none()
        }
        Ok(SettleBuild::Delta(text, generation)) => {
            let current = epoch_of(&epochs, seat);
            if current > scheduled_epoch {
                return stale_epoch(
                    state,
                    "the seat's stream opened a new epoch while this delta was built",
                );
            }
            if copy_epoch_state(state, seat, scheduled_epoch).await == CopyEpoch::Ahead {
                return stale_epoch(
                    state,
                    "the held copy moved to a new epoch while this delta was built",
                );
            }
            if state.surface.header(seat).session_id.as_ref() != occupant.as_ref() {
                tracing::debug!(
                    event_name = "settled_turns_occupant_mismatch",
                    slot = %seat.display(),
                    seq,
                    "the seat's occupant moved while the turn-end delta was built; a reread cue \
                     follows",
                );
                state.conversations.drop_stale_settled_deltas(seat);
                return reread_outcome(seat, seq, scheduled_epoch, deflate, state).await;
            }
            let frames = Arc::new(SettledFrames::new(Arc::from(text)));
            if !state.conversations.cache_settled_delta(&key, generation, Some(Arc::clone(&frames)))
            {
                // **A superseded epoch is silent; a generation-only move is
                // not.** Same-epoch generation bumps (a `replace` rebuild or a
                // discard) can lose the copy with no replacement rows, so the
                // client still owes a reread cue.
                let current = epoch_of(&epochs, seat);
                if current > scheduled_epoch
                    || copy_epoch_state(state, seat, scheduled_epoch).await == CopyEpoch::Ahead
                {
                    return stale_epoch(
                        state,
                        "the seat's stream or copy moved to a new epoch before the delta's \
                         cache write",
                    );
                }
                tracing::debug!(
                    event_name = "settled_turns_stale_generation",
                    slot = %seat.display(),
                    seq,
                    epoch = scheduled_epoch,
                    generation,
                    "the copy generation moved while the epoch stayed current before this \
                     delta's cache write; the stale delta is dropped and a reread cue follows",
                );
                state.conversations.drop_stale_settled_deltas(seat);
                return reread_outcome(seat, seq, scheduled_epoch, deflate, state).await;
            }
            let frame = settled_frame(&frames, deflate, seat, seq, state).await;
            SettleOutcome { seat: seat.clone(), seq, epoch: scheduled_epoch, frame }
        }
        Ok(SettleBuild::MissingSpan) => {
            let current = epoch_of(&epochs, seat);
            if current > scheduled_epoch
                || copy_epoch_state(state, seat, scheduled_epoch).await == CopyEpoch::Ahead
            {
                return stale_epoch(
                    state,
                    "the copy or stream moved to a new epoch before the missing span was classified",
                );
            }
            if state.surface.header(seat).session_id.as_ref() != occupant.as_ref() {
                tracing::debug!(
                    event_name = "settled_turns_occupant_mismatch",
                    slot = %seat.display(),
                    seq,
                    "the seat's occupant moved before the missing turn-end span was classified; \
                     a reread cue follows",
                );
                state.conversations.drop_stale_settled_deltas(seat);
                return reread_outcome(seat, seq, scheduled_epoch, deflate, state).await;
            }
            tracing::debug!(
                event_name = "settled_turns_span_missing",
                slot = %seat.display(),
                seq,
                "the held copy no longer carries a turn-end span for this seq (its mark was \
                 evicted); a reread cue follows",
            );
            reread_outcome(seat, seq, scheduled_epoch, deflate, state).await
        }
        Ok(SettleBuild::EncodeFailed(error)) => {
            tracing::warn!(
                event_name = "settled_turns_encode_failed",
                slot = %seat.display(),
                seq,
                error = %error,
                "the settled-turn delta could not be encoded; a reread cue follows",
            );
            reread_outcome(seat, seq, scheduled_epoch, deflate, state).await
        }
        Err(error) => {
            if error.is_panic() {
                tracing::error!(
                    event_name = "settled_turns_fold_failed",
                    slot = %seat.display(),
                    seq,
                    error = %error,
                    "the settled-turn delta's blocking build panicked; a reread cue follows",
                );
                reread_outcome(seat, seq, scheduled_epoch, deflate, state).await
            } else {
                tracing::debug!(
                    event_name = "settled_turns_fold_cancelled",
                    slot = %seat.display(),
                    seq,
                    error = %error,
                    "the settled-turn delta's blocking build was cancelled, as at runtime \
                     shutdown; no delta follows",
                );
                none()
            }
        }
    }
}

/// Write one finished delta or reread cue (if any), then release the seat's
/// buffered updates through the normal forwarding path in order.
async fn deliver_settle_outcome<S>(
    socket: &mut ClientSocket<S>,
    state: &Arc<TransportState>,
    watching: &Watching,
    held: &mut Batch,
    seal_pending: &mut Option<oneshot::Receiver<()>>,
    settles: &mut Settles,
    outcome: SettleOutcome,
) -> anyhow::Result<()>
where
    S: futures_util::Sink<Message, Error = axum::Error> + Unpin + Send,
{
    let me = settles.me;
    let SettleOutcome { seat, seq, epoch, frame } = outcome;
    settles.in_flight.remove(&seat);
    let current = epoch_of(&settles.epochs, &seat);
    let copy_epoch = state.conversations.stream_epoch(&seat);
    let frame = if frame.is_some() {
        if current > epoch || copy_epoch > epoch {
            tracing::debug!(
                event_name = "settled_turns_stale_epoch",
                slot = %seat.display(),
                seq,
                scheduled_epoch = epoch,
                current_epoch = current,
                copy_epoch,
                "the seat's stream or copy moved to a new epoch before this delta could be sent; \
                 the stale delta is dropped",
            );
            state.conversations.drop_stale_settled_deltas(&seat);
            None
        } else if subscribed_session(watching, &seat) {
            frame
        } else {
            tracing::debug!(
                event_name = "settled_turns_unsubscribed",
                slot = %seat.display(),
                seq,
                "a settled-turn delta finished for a seat this connection no longer subscribes \
                 to; it is dropped",
            );
            None
        }
    } else {
        None
    };
    let pending = if watches_session(watching, &seat) {
        let queue = settles.pending.remove(&seat).unwrap_or_default();
        queue.log_capped(&seat);
        queue.into_frames()
    } else {
        let dropped = settles.pending.remove(&seat).unwrap_or_default();
        if !dropped.is_empty() {
            dropped.log_capped(&seat);
            tracing::debug!(
                event_name = "settled_turns_pending_dropped",
                slot = %seat.display(),
                dropped = dropped.len(),
                "updates held behind a settled-turn delta were dropped because the seat is no \
                 longer watched",
            );
        }
        std::collections::VecDeque::new()
    };
    if frame.is_some() || !pending.is_empty() {
        batch::flush(socket, held.take()).await?;
    }
    if let Some(frame) = frame {
        socket.write(frame);
    }
    let rotation_visible = rotation_reaches(state, watching);
    for item in pending {
        // Re-check the subscription at delivery: a subject may have been
        // released while the delta was in flight.
        if !forwards(&item.update, &watching.subjects, me, rotation_visible) {
            continue;
        }
        pump_update(socket, state, watching, held, seal_pending, settles, item).await?;
    }
    Ok(())
}

/// One `More` page, read off the connection loop so the loop keeps beating.
///
/// Paging walks nothing: the walk belongs to the seat's hold and its loop
/// now, so a page reads the store the way every other read does - and a seat
/// nobody held is a seat nothing walks. The window slices the boundaries the
/// fold reported, so a page cuts on turns - and inside one only where a turn
/// alone is over the byte budget, each piece opening exactly where the page
/// above ended. Slicing on a count of messages instead is what would hand a
/// client a piece with no handle to the rest of it.
async fn more_page(
    state: &Arc<TransportState>,
    conversation: SessionSlot,
    before: Option<String>,
    turns: u32,
) -> ServerMessage {
    #[cfg(any(test, feature = "testing"))]
    state.conversations.pass_the_read_hold().await;
    let cap = state.surface.tool_record_cap_bytes();
    let roster = state.surface.roster();
    // A seat forge holds no session for is an ANSWER rather than an empty
    // page: a client drawing nothing would read the second as a broken
    // conversation rather than as a seat nobody has started.
    let Some(cwd) = roster.cwd_for(&conversation) else {
        return ServerMessage::Error {
            what: "more".to_owned(),
            why: format!("forge holds no session for {}", conversation.display()),
            // **Named, so a client holding several seats' asks drains only
            // its own**: the connection is shared and an error carries no
            // other seat.
            seat: Some(conversation),
            dispatch_id: None,
        };
    };
    // The fold runs in a blocking task and NOT under the lock: the socket
    // folds the core's stream in one task for every seat, so a fold holding
    // a seat's lock would stall update delivery for every client on every
    // seat rather than for a second reader of this one. A page is not the
    // open path, so the timings a subscribing read reports are not this
    // one's to gather: the throwaway goes with the call.
    // **A seed says how far the seat's stream stood when it was read**, so a
    // seat the budget evicted seeds with the number its answer would carry
    // and a later fill does not re-apply the same rows. **No read guard
    // here**: this path holds the `Arc` it is handed, and an eviction can
    // drop the map entry without touching the copy the page is built from.
    let cover = state.surface.seat_next_seq(&conversation).saturating_sub(1);
    let Some(held) =
        conversation_for(state, &conversation, &mut OpenTimings::default(), cover).await
    else {
        // **A question that cannot be answered is REFUSED rather than
        // answered with a value that looks like one.** An empty page carries
        // `cursor: null`, and a client reads that as "nothing above" and
        // stops asking - so a copy that did not become current would make
        // the seat's history unreachable rather than merely late, and a
        // plausible `compaction_count: 0` would ride along with it.
        return ServerMessage::Error {
            what: "more".to_owned(),
            why: format!(
                "the conversation for {} is not held yet, so this page cannot be answered; \
                 asking again may find it",
                conversation.display()
            ),
            seat: Some(conversation),
            dispatch_id: None,
        };
    };
    let seat = conversation.clone();
    // **A cursor at or below the window's floor is a page the transcript
    // answers.** The held conversation stops at its oldest frame, and a
    // client walking back past it asks for rows this seat no longer keeps:
    // the workspace reads a bounded page of the session's file off this
    // thread, by the file's own bytes - the only numbering that survives a
    // window whose front is a cut inside a running turn.
    // **The copy's lock waits on a fold's condvar**, so every wait for it is
    // taken on the blocking pool: a runtime worker parked here is the
    // starvation this cut exists to end, through a narrower door (row
    // a40b8164).
    let ask = {
        let held = Arc::clone(&held);
        let before = before.clone();
        tokio::task::spawn_blocking(move || below_the_floor(before.as_deref(), &held)).await
    };
    // **A probe that did not finish is refused, not answered as the newest.**
    // `Ask::Newest` would read a cursor below the floor as the end of the
    // history; the sibling fold failure refuses in this same shape.
    let ask = match ask {
        Ok(ask) => ask,
        Err(join) => {
            tracing::warn!(
                event_name = "more_floor_probe_failed",
                slot = %conversation.display(),
                error = %join,
                "the page boundary probe did not finish; this page is refused rather than \
                 answered as the newest",
            );
            return ServerMessage::Error {
                what: "more".to_owned(),
                why: format!(
                    "the page boundary for {} could not be read, so this page cannot be \
                     answered; asking again may find it",
                    conversation.display()
                ),
                seat: Some(conversation),
                dispatch_id: None,
            };
        }
    };
    if matches!(ask, Ask::Below(_) | Ask::BelowWindow) {
        // **A page is tried from each boundary the window names, in turn**
        // (#2280): a front frame the file never wrote passes every rule and
        // still has no row to resolve, and answering the whole page empty
        // for it reads as the end of the history. A window holding no
        // namable row names nothing, and the read answers with the file's
        // own newest rows, which cannot overlap anything the client holds.
        let anchors: Vec<Option<forge_primitives::TranscriptAnchor>> = match ask {
            Ask::Below(anchor) => vec![Some(anchor)],
            Ask::BelowWindow => {
                let held = Arc::clone(&held);
                match tokio::task::spawn_blocking(move || boundary_candidates(&held.lock())).await {
                    Ok(candidates) if candidates.is_empty() => vec![None],
                    Ok(candidates) => candidates.into_iter().map(Some).collect(),
                    // A candidate list that could not be read is refused for
                    // the same reason the probe above is: the newest page
                    // would read as the end of a history it never checked.
                    Err(join) => {
                        tracing::warn!(
                            event_name = "more_boundary_probe_failed",
                            slot = %conversation.display(),
                            error = %join,
                            "the page boundary candidates did not finish; this page is refused \
                             rather than answered as the newest",
                        );
                        return ServerMessage::Error {
                            what: "more".to_owned(),
                            why: format!(
                                "the page boundary for {} could not be read, so this page \
                                 cannot be answered; asking again may find it",
                                conversation.display()
                            ),
                            seat: Some(conversation),
                            dispatch_id: None,
                        };
                    }
                }
            }
            Ask::Held | Ask::Newest => Vec::new(),
        };
        // **The transcript's own end is every walk's last stop.** A window's
        // frames can pass every rule and still name no row the file carries -
        // the ids its producer minted apart from the row ids, or a transcript
        // rewritten under a live window - and answering the ask empty carries
        // `cursor: null`, which a client reads as the end of the history: it
        // keeps its cursor and retries it forever, and everything above stays
        // unreachable. The no-anchor read is the file's own newest rows, the
        // overlap answer this walk already trusts (`Ask::BelowWindow` with no
        // candidate): the rows the client holds repeat and reconcile, the
        // ones it never saw land, and the page's cursor is a row the
        // transcript minted, so the next ask resolves and the walk crosses.
        let mut stops = anchors;
        let falls_back = !stops.iter().any(Option::is_none);
        if falls_back {
            stops.push(None);
        }
        for anchor in stops {
            let at_the_end = anchor.is_none();
            match rows_below_floor(state, &seat, &cwd, anchor, turns).await {
                BelowFloor::Page(page) => {
                    // **An empty page is a real answer** - most often the
                    // floor, where the anchor is the file's first row and
                    // nothing sits above it - but it is also what an
                    // undecodable file answers. Either way it is the page;
                    // only the log must not claim rows the read did not serve.
                    if page.turns.is_empty() {
                        tracing::debug!(
                            event_name = "below_floor_read_empty",
                            slot = %seat.display(),
                            "the read answered no rows; this page ends the walk"
                        );
                    } else if falls_back && at_the_end {
                        tracing::debug!(
                            event_name = "below_floor_walk_overlapped",
                            slot = %seat.display(),
                            "no boundary this walk could try is a row the transcript \
                             carries; the page is the transcript's newest rows, \
                             overlapping the window rather than leaving a gap"
                        );
                    }
                    return ServerMessage::Page {
                        conversation,
                        turns: page.turns,
                        cursor: page.cursor,
                    };
                }
                BelowFloor::Refused => {
                    return ServerMessage::Error {
                        what: "more".to_owned(),
                        why: format!(
                            "the fold over {} did not finish, so this page cannot be answered; \
                             asking again may find it",
                            seat.display()
                        ),
                        seat: Some(seat),
                        dispatch_id: None,
                    };
                }
                BelowFloor::Empty => {
                    tracing::debug!(
                        event_name = "page_boundary_unresolved",
                        slot = %seat.display(),
                        "a stop the transcript does not carry; the walk tries the next stop \
                         it holds, if any"
                    );
                }
            }
        }
        // **Nothing the file carries at all** - no session, no file, or an
        // empty one - is the honest end of the history. Said once here, with
        // the seat named, so a walk that stopped short is not silent.
        tracing::debug!(
            event_name = "below_floor_walk_unanswered",
            slot = %seat.display(),
            "the transcript's own newest read answered nothing; this ask is the \
             empty page"
        );
        return ServerMessage::Page { conversation, turns: Vec::new(), cursor: None };
    }
    let opening = before.clone();
    let capped = seat.clone();
    let budget = state.surface.more_page_cap_bytes();
    let folded = tokio::task::spawn_blocking(move || {
        // **The floor is read here, on the blocking pool**, for the same
        // reason as the walk above: the lock waits on the fold's condvar.
        let floor = held.lock().dropped();
        let mut page = held.read(|held| {
            page_within(
                held.messages(),
                held.rendered(),
                held.dropped(),
                held.dropped_thinking(),
                opening.as_deref(),
                turns,
                budget,
                "more_page_cap_kb",
                Some((cap, &capped)),
            )
        });
        // The bound runs in the same blocking task as the fold: a page is
        // what a client is served, and the cap is part of building it rather
        // than a pass over the socket's thread (#2374). A page cut to a byte
        // budget was capped as it was measured, so only an uncut page still
        // needs the pass - the seed's rule.
        if budget == usize::MAX {
            cap_tool_records(&mut page.turns, cap, &capped);
        }
        (page, floor)
    })
    .await;
    // **A fold that did not finish is refused for the reason the arm above
    // refuses.** An empty page carries `cursor: null`, which a client reads
    // as the end of the history - so answering one here would make the seat
    // unreachable rather than merely unread this time.
    let page = match folded {
        // **The window's own start is not the history's.** A page cut there
        // with a floor above it hands the floor back as the cursor - the
        // rule the session record shares (`floor_cursor`) - so an
        // uninterrupted walk crosses into the transcript instead of
        // stopping; with no floor above it, the `None` is the honest end of
        // the history.
        Ok((mut page, floor)) => {
            floor_cursor(&mut page, floor);
            page
        }
        Err(err) => {
            tracing::warn!(
                event_name = "transcript_fold_failed",
                slot = %seat.display(),
                error = %err,
                "the fold did not finish; this page is refused rather than answered empty",
            );
            return ServerMessage::Error {
                what: "more".to_owned(),
                why: format!(
                    "the fold over {} did not finish, so this page cannot be answered; asking \
                     again may find it",
                    seat.display()
                ),
                seat: Some(seat),
                dispatch_id: None,
            };
        }
    };
    ServerMessage::Page { conversation, turns: page.turns, cursor: page.cursor }
}

/// A call's own output, read from the transport's held copy of its seat.
///
/// The frame that names the file is a `ChatAppended` row the fold has already
/// applied, so the held conversation is where the read resolves it; a seat
/// this transport holds nothing for has no conversation to name one.
///
/// **The copy's lock is taken only to read the call's target**, then dropped
/// before the path is composed and the file read: a poll must never hold the
/// seat's lock across filesystem I/O, where the single stream fold would wait
/// behind it (row d9f20f1d). The blocking work runs off the connection's loop
/// the way every other conversation read here does.
async fn call_output(
    state: &TransportState,
    key: &SessionSlot,
    call_id: &str,
) -> forge_primitives::CallOutput {
    use forge_primitives::CallOutput;
    let conversations = Arc::clone(&state.conversations);
    let surface = Arc::clone(&state.surface);
    let key = key.clone();
    let logged = key.clone();
    let logged_call = call_id.to_owned();
    let call_id = call_id.to_owned();
    let read = tokio::task::spawn_blocking(move || {
        // **The held conversation's lock covers only reading its messages
        // for the target.** The target is taken out under it and the guard
        // dropped before any filesystem I/O, so a poll cannot park the
        // single stream fold on this seat (row d9f20f1d).
        let target = {
            let Some(held) = conversations.get(&key) else {
                return CallOutput::NoPath;
            };
            let conversation = held.lock();
            forge_workspace::output_tail::call_output_target(conversation.messages(), &call_id)
        };
        let Some(target) = target else {
            return CallOutput::NoPath;
        };
        #[cfg(test)]
        call_output_hold::park_after_target(&key, &call_id);
        let cwd = match &target {
            forge_workspace::output_tail::CallOutputTarget::Task { .. } => {
                surface.cwd_for_session(&key)
            }
            forge_workspace::output_tail::CallOutputTarget::Named(_) => None,
        };
        let Some(path) =
            forge_workspace::output_tail::resolve_call_output_path(&target, cwd.as_deref())
        else {
            return CallOutput::NoPath;
        };
        match forge_workspace::output_tail::read_output_file_tail(
            &path,
            forge_workspace::output_tail::CALL_OUTPUT_MAX_LINES,
        ) {
            None => CallOutput::FileGone,
            Some(lines) => CallOutput::Lines(lines),
        }
    })
    .await;
    match read {
        Ok(output) => output,
        Err(error) => {
            // A panicked task is forge's own problem, not "the call named no
            // file": the two read the same to a client and differently to a
            // reader of the log.
            tracing::warn!(
                event_name = "call_output_read_failed",
                slot = %logged.display(),
                call_id = %logged_call,
                %error,
                "the call-output read did not finish; the request is answered as no-path",
            );
            CallOutput::NoPath
        }
    }
}

/// A test-only gate that parks the call-output read after it has read the
/// target from the held conversation and before it composes the path, checks
/// existence, or reads the file, so a test can prove the seat's conversation
/// lock is not held across that work (row d9f20f1d).
#[cfg(test)]
mod call_output_hold {
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use forge_primitives::SessionSlot;

    /// How long a parked reader waits for release before proceeding anyway,
    /// so a lost token cannot leave the blocking pool parked forever.
    const PARK_TIMEOUT: Duration = Duration::from_secs(20);

    pub struct Hold {
        entered: tokio::sync::Notify,
        sender: std::sync::mpsc::Sender<()>,
        release: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        seat: String,
        call_id: String,
    }

    impl Hold {
        pub fn release(&self) {
            let _ = self.sender.send(());
        }

        fn park(&self) {
            self.entered.notify_one();
            let rx = self.release.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(rx) = rx {
                let _ = rx.recv_timeout(PARK_TIMEOUT);
            }
        }

        fn matches(&self, seat: &SessionSlot, call_id: &str) -> bool {
            self.seat == seat.display() && self.call_id == call_id
        }
    }

    static HOLD: Mutex<Option<Arc<Hold>>> = Mutex::new(None);

    /// An armed hold, released and disarmed when dropped so an early
    /// assertion panic unwinds cleanly and the runtime drop cannot hang.
    pub struct HoldGuard {
        hold: Arc<Hold>,
    }

    impl HoldGuard {
        pub fn entered(&self) -> &tokio::sync::Notify {
            &self.hold.entered
        }

        pub fn release(&self) {
            self.hold.release();
        }
    }

    impl Drop for HoldGuard {
        fn drop(&mut self) {
            self.hold.release();
            let mut slot = HOLD.lock().unwrap_or_else(PoisonError::into_inner);
            if slot.as_ref().is_some_and(|armed| Arc::ptr_eq(armed, &self.hold)) {
                *slot = None;
            }
        }
    }

    pub fn arm(seat: &SessionSlot, call_id: &str) -> HoldGuard {
        let (sender, rx) = std::sync::mpsc::channel();
        let hold = Arc::new(Hold {
            entered: tokio::sync::Notify::new(),
            sender,
            release: Mutex::new(Some(rx)),
            seat: seat.display(),
            call_id: call_id.to_owned(),
        });
        *HOLD.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&hold));
        HoldGuard { hold }
    }

    pub fn park_after_target(seat: &SessionSlot, call_id: &str) {
        let hold = HOLD
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|hold| hold.matches(seat, call_id))
            .cloned();
        if let Some(hold) = hold {
            hold.park();
        }
    }
}

/// Dispatch one of those, and answer the client that asked.
///
/// A client that asked for an answer always hears one - INCLUDING a refusal,
/// so it is never left watching a channel that stays empty. The wait and the
/// reply are a task's own, so nothing behind the command waits on them.
fn answered<T: serde::Serialize + Send + 'static>(
    state: &TransportState,
    command: Command,
    to: u64,
    mut answer: oneshot::Receiver<T>,
    reply_tx: &mpsc::UnboundedSender<Answer>,
) {
    let sent = words_sent(&command);
    let outcome = state.surface.dispatch(command);
    let reply_tx = reply_tx.clone();
    // **A review write answers inside its own dispatch** - the handler writes
    // the store and sends the reply before returning - so the value is here,
    // and the spend can read the store's verdict rather than the routing's: a
    // write the store refused (`false`, `null`) leaves the words in the seat
    // (#2283). Every other reply-carrying command answers later, on its own
    // task, and spends nothing.
    if let Ok(reply) = answer.try_recv() {
        let body = match outcome {
            Ok(()) => serde_json::to_value(&reply).unwrap_or_else(|_| {
                serde_json::Value::String("the answer could not be encoded".to_owned())
            }),
            Err(refusal) => serde_json::Value::String(refusal.to_string()),
        };
        if let Some(sent) = &sent
            && (sent.landed)(&body)
        {
            Live::lock(&state.live).composer_sent(&sent.seat, &sent.words);
        }
        let _ = reply_tx.send(Answer::Reply(Box::new(ServerMessage::Reply { reply_to: to, body })));
        return;
    }
    tokio::spawn(async move {
        let body = match (outcome, answer.await) {
            (Ok(()), Ok(reply)) => serde_json::to_value(reply).unwrap_or_else(|_| {
                serde_json::Value::String("the answer could not be encoded".to_owned())
            }),
            (Err(refusal), _) => serde_json::Value::String(refusal.to_string()),
            (Ok(()), Err(_)) => {
                serde_json::Value::String("the session closed before answering".to_owned())
            }
        };
        // A connection that has gone has nothing to send to; the command's
        // outcome is the core's, and the socket's death is its own.
        let _ = reply_tx.send(Answer::Reply(Box::new(ServerMessage::Reply { reply_to: to, body })));
    });
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::transport::Heartbeat;
    use crate::work::WorkCache;

    /// **A slice counted twice shows as a negative remainder.** The remainder
    /// is logged raw (#2992): a producer that names a span twice has
    /// `named_ms` overrun `open_ms`, and the line has to say so instead of
    /// clamping it to a clean zero while the fields sum past the open.
    #[test]
    fn a_double_counted_slice_logs_a_negative_remainder() {
        use crate::test_support::logged;

        fn field_ms(fields: &str, name: &str) -> f64 {
            let needle = format!("{name}=");
            let start = fields.find(&needle).expect("the field is on the record") + needle.len();
            let rest = &fields[start..];
            let end = rest.find(' ').unwrap_or(rest.len());
            rest[..end].parse().expect("a number")
        }

        // A page_ms alone overruns the fraction of a millisecond this open
        // spans, which is the double count in miniature.
        let report = OpenReport {
            seat: Some(forge_primitives::SessionSlot::orchestrator("TestOrg", "proj")),
            peer: "127.0.0.1:9".parse().expect("a socket address"),
            open_at: std::time::Instant::now(),
            queue_ms: 0.0,
            prelude_ms: 0.0,
            queued_ms: 0.0,
            hold_ms: 0.0,
            timings: crate::transport::wire::OpenTimings {
                page_ms: 1_000.0,
                ..crate::transport::wire::OpenTimings::default()
            },
        };
        let write = FrameWrite { bytes: 0, prep_ms: 0.0, write_ms: 0.0, waited: false };
        let events = logged(|| log_open(&report, &write, "TestOrg/proj/orchestrator"));
        let (_, fields) = events
            .iter()
            .find(|(_, fields)| fields.contains("event_name=\"session_open\""))
            .expect("the open's line is emitted");
        let unattributed = field_ms(fields, "unattributed_ms");
        assert!(
            unattributed < -900.0,
            "a page_ms that overruns the open is the deficit the record states: {fields}",
        );
    }

    /// **Every held-dock answer names its own operation.** A client draws the
    /// refusal where the dock stood, so a refusal tagged `dispatch` leaves
    /// the reason unattached and the second view learns nothing.
    #[test]
    fn every_held_dock_refusal_names_its_own_operation() {
        let key = forge_workspace::SessionSlot::orchestrator("Org", "proj");
        let id = uuid::Uuid::nil();
        assert_eq!(
            refusal_tag(&DispatchError::NoDraftWaiting { key: key.clone(), id }),
            "respond_slack_post",
        );
        assert_eq!(
            refusal_tag(&DispatchError::NoBrowserHandOffWaiting { key: key.clone(), id }),
            "respond_browser_hand_off",
        );
        assert_eq!(
            refusal_tag(&DispatchError::NoSettingsWriteWaiting { key: key.clone(), id }),
            "respond_settings_write",
        );
        assert_eq!(refusal_tag(&DispatchError::NoVaultAskWaiting { key, id }), "respond_vault_ask",);
        assert_eq!(refusal_tag(&DispatchError::NoActiveSession), "dispatch");
    }

    /// **A review write spends the landed words it carries, and only those.**
    /// The composer's own fold sees prompt rows and answers; a comment mints
    /// neither, so without this the seat hands words the reader already sent
    /// back to the next box that reads it (#2283).
    /// The transport over `workspace`, with the caches a connection needs and
    /// nothing else.
    fn a_transport(workspace: &Arc<forge_workspace::Workspace>) -> TransportState {
        TransportState {
            surface: Arc::new(crate::surface::ViewSurface::new(Arc::clone(workspace))),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(Arc::clone(workspace)),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            heartbeat: Heartbeat::default(),
        }
    }

    /// One review thread carrying `text`, as the page writes one.
    fn a_review_thread(text: &str) -> forge_primitives::review::ReviewThread {
        forge_primitives::review::ReviewThread {
            id: "t1".to_owned(),
            anchor: forge_primitives::review::ReviewAnchor {
                path: "src/a.rs".to_owned(),
                side: forge_primitives::review::ReviewSide::New,
                line: 1,
                content_hash: 1,
                context: Vec::new(),
                base_ref: "main".to_owned(),
            },
            comments: vec![forge_primitives::review::ReviewComment {
                author: forge_primitives::review::ReviewAuthor::User,
                text: text.to_owned(),
                at: String::new(),
                review_id: None,
            }],
            status: forge_primitives::review::ReviewStatus::Open,
            created_at: String::new(),
            updated_at: String::new(),
            commit: None,
        }
    }

    /// Seed `seat` with a landed take of `text`, as the stream hands one over.
    fn land(transport: &TransportState, seat: &SessionSlot, text: &str) {
        Live::lock(&transport.live).apply(&SessionUpdate::DictateEnded {
            key: seat.clone(),
            outcome: crate::surface::DictateOutcome::Landed {
                text: text.to_owned(),
                truncated: false,
            },
            generation: 1,
            surface: None,
            initiator: None,
        });
    }

    /// Whether the seat's landed words are still waiting to be sent.
    fn still_landed(transport: &TransportState, seat: &SessionSlot) -> bool {
        Live::lock(&transport.live).snapshot().composer.landed(seat).is_some()
    }

    /// One upsert through the transport's reply path, sending `words`.
    fn upsert(transport: &TransportState, seat: &SessionSlot, words: &str) {
        let (tx, rx) = oneshot::channel();
        let command = Command::UpsertReviewThread {
            project: "proj".to_owned(),
            branch: "b".to_owned(),
            thread: a_review_thread(words),
            origin: Some(seat.clone()),
            sent_words: Some(words.to_owned()),
            respond: Some(tx),
        };
        let (reply_tx, replies) = mpsc::unbounded_channel();
        answered(transport, command, 7, rx, &reply_tx);
        drop(replies);
    }

    /// **A review write spends the landed words it sends, and only those.**
    /// The composer's own fold sees prompt rows and answers; a comment mints
    /// neither, so without this the seat hands words the reader already sent
    /// back to the next box that reads it (#2283).
    #[tokio::test]
    async fn a_review_write_spends_the_landed_words_it_sends() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        let transport = a_transport(&fleet.workspace());
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        land(&transport, &seat, "spoken words");

        upsert(&transport, &seat, "something else");
        assert!(
            still_landed(&transport, &seat),
            "words a write does not send are still the seat's to re-hand",
        );

        upsert(&transport, &seat, "spoken words");
        assert!(!still_landed(&transport, &seat), "and the write that sent them spends them");
    }

    /// **A landing marks its seat, and a cancel does not.** The landing frame
    /// reaches only the connection that dictated; the words themselves are the
    /// seat's, and #1360 re-hands them to any page that reads it. A page that
    /// reconnected before the landing heard nothing, so its seat must be
    /// patched - otherwise the words wait for a whole read that may only come
    /// after the next prompt sent on the seat has discarded them.
    #[test]
    fn a_landed_take_marks_its_seat_and_a_cancelled_one_does_not() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(workspace);
        let seat = SessionSlot::orchestrator("TestOrg", "forge");
        let ended = |seat: &SessionSlot, outcome: DictateOutcome| SessionUpdate::DictateEnded {
            key: seat.clone(),
            outcome,
            generation: 1,
            surface: None,
            initiator: None,
        };

        assert!(
            seat_slices_moved(
                &surface,
                &seat,
                None,
                &ended(
                    &seat,
                    DictateOutcome::Landed { text: "spoken words".to_owned(), truncated: false },
                ),
            ),
            "a landing moves the composer's notice, which no frame states for another connection",
        );
        for quiet in [
            DictateOutcome::Cancelled,
            DictateOutcome::Refused { message: "not ready".to_owned() },
            DictateOutcome::Failed,
            DictateOutcome::Empty,
            DictateOutcome::NoAudio { peak_db: -90.0, seconds: 3 },
        ] {
            assert!(
                !seat_slices_moved(&surface, &seat, None, &ended(&seat, quiet)),
                "a take that wrote no words moves nothing on the record",
            );
        }
        assert!(
            !seat_slices_moved(
                &surface,
                &seat,
                None,
                &ended(
                    &SessionSlot::orchestrator("TestOrg", "other"),
                    DictateOutcome::Landed { text: "elsewhere".to_owned(), truncated: false },
                ),
            ),
            "another seat's landing is not this seat's record",
        );

        // **The mark itself, not only the predicate**: a reconnecting page's
        // seat is being read, and a mark taken there must survive the read's
        // seed. The transport test `a_landing_reaches_a_watching_connection_
        // as_a_seat_patch` proves the delivered patch; this proves the mark
        // reaches a watched subject at all.
        let mut watching = Watching::default();
        let subject = Subject::Session(seat.clone());
        watching.reading.insert(subject.clone());
        mark_patches(
            &surface,
            &mut watching,
            &ended(
                &seat,
                DictateOutcome::Landed { text: "spoken words".to_owned(), truncated: false },
            ),
            Instant::now(),
        );
        assert!(
            watching.dirty.contains(&subject),
            "a landing marked a seat the connection was reading dirty",
        );
    }

    /// **A send that spends the seat's landed words marks the seat; a seat
    /// with nothing to spend does not.** The frame reaches every seat
    /// subscriber, but another page draws the notice from the RECORD it
    /// holds, so the shared copy must be patched when a prompt or a dock
    /// answer takes the words away - and a seat carrying no notice must not
    /// buy a seat encode for a prompt it never wanted.
    #[test]
    fn a_send_marks_a_seat_carrying_landed_words() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = ViewSurface::new(workspace);
        let seat = SessionSlot::orchestrator("TestOrg", "forge");
        let notice = serde_json::json!({
            "kind": "landed",
            "text": "spoken words",
            "truncated": false,
            "generation": 3,
            "carried": true,
        });
        let record = |notice: serde_json::Value| StreamRecord {
            version: StreamVersion(1),
            projection: serde_json::json!({ "composer": { "notice": notice } }),
            stamp: None,
        };
        let mut carrying = record(notice);
        let mut spent = record(serde_json::Value::Null);
        let prompt = |source: Option<forge_workspace::PromptSource>| {
            let msg: forge_primitives::Message = serde_json::from_value(serde_json::json!({
                "type": "user",
                "session_id": "s1",
                "message": {"role": "user", "content": "the prompt"},
            }))
            .expect("a user frame");
            SessionUpdate::ChatAppended { key: seat.clone(), msg, source }
        };

        assert!(
            seat_slices_moved(
                &surface,
                &seat,
                Some(&mut carrying),
                &prompt(Some(forge_workspace::PromptSource::You)),
            ),
            "a person's send spends the notice, and every page draws it from this record",
        );
        assert!(
            !seat_slices_moved(
                &surface,
                &seat,
                Some(&mut spent),
                &prompt(Some(forge_workspace::PromptSource::You)),
            ),
            "a seat with no notice has nothing for the send to move",
        );
        for quiet in [None, Some(forge_workspace::PromptSource::Forge)] {
            assert!(
                !seat_slices_moved(&surface, &seat, Some(&mut carrying), &prompt(quiet)),
                "a tool result and forge's own machinery are user rows too: {quiet:?}",
            );
        }

        let answer = |words: &str| SessionUpdate::PendingInteractionResolved {
            key: seat.clone(),
            tool_id: "tu-ask".to_owned(),
            question_index: None,
            answered_with: Some(words.to_owned()),
        };
        assert!(
            seat_slices_moved(&surface, &seat, Some(&mut carrying), &answer("spoken words")),
            "a dock answer carrying the landed words spends them, so its seat moves",
        );
        assert!(
            !seat_slices_moved(&surface, &seat, Some(&mut carrying), &answer("other words")),
            "and an answer about something else leaves the words standing",
        );
    }

    /// **A closed store is not a send.** The write's own reply says the store
    /// refused it (`false`), and the words stay in the seat rather than being
    /// spent on the routing's success (#2283).
    #[tokio::test]
    async fn a_review_write_a_closed_store_refuses_leaves_the_words() {
        let dir = tempfile::tempdir().expect("tempdir");
        // The stub opens no store, which is the fixture's own state: a review
        // write against it answers `false`.
        let (workspace, _updates) =
            forge_workspace::Workspace::testing_stub_with_config_dir(dir.path().to_owned());
        let transport = a_transport(&workspace);
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        land(&transport, &seat, "spoken words");

        upsert(&transport, &seat, "spoken words");
        assert!(
            still_landed(&transport, &seat),
            "a store that refused the write did not take the words",
        );
    }

    /// **The release answers through the reply route.** Its blob is the only
    /// place the unlock card learns what the gate holds, so a release the set
    /// does not name would be refused before dispatch and the card would
    /// wait out its bound with nothing saying why.
    #[test]
    fn a_biometric_release_answers_through_its_reply() {
        assert!(
            answers_through_a_reply(&Command::BiometricRelease {
                enrolment: uuid::Uuid::new_v4(),
                purpose: "vault".to_owned(),
                respond: None,
            }),
            "the release reports through its reply",
        );
    }

    /// **The rewrite answers through the reply route.** Missing from
    /// `dispatch_answering` it fell to the fire-and-forget arm; missing from
    /// `answers_through_a_reply`, the transport refused it before dispatch.
    /// Either way a rotation's rewrite hung to its reply bound and the vault
    /// locked itself, with the spent token still in the blob.
    #[tokio::test]
    async fn a_biometric_rewrite_answers_through_its_reply() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        let workspace = fleet.workspace();
        let transport = a_transport(&workspace);
        let enrolment = uuid::Uuid::new_v4();
        let blob = base64::engine::general_purpose::STANDARD.encode(b"sealed");
        workspace
            .enrol_biometric(enrolment, "this device", "vault", &blob)
            .expect("the enrolment lands");
        assert!(
            answers_through_a_reply(&Command::BiometricRewrite {
                enrolment,
                purpose: "vault".to_owned(),
                blob: blob.clone(),
                respond: None,
            }),
            "the rewrite reports through its reply",
        );

        let (tx, mut rx) = mpsc::unbounded_channel();
        dispatch_answering(
            &transport,
            Command::BiometricRewrite {
                enrolment,
                purpose: "vault".to_owned(),
                blob: blob.clone(),
                respond: None,
            },
            7,
            &tx,
        );
        let Some(Answer::Reply(message)) = rx.try_recv().ok() else {
            panic!("the rewrite's answer is written inside its dispatch");
        };
        let ServerMessage::Reply { reply_to, body } = *message else {
            panic!("the rewrite's answer is not a reply");
        };
        assert_eq!(reply_to, 7);
        assert_eq!(body, serde_json::json!(true), "an existing enrolment is replaced");

        dispatch_answering(
            &transport,
            Command::BiometricRewrite {
                enrolment: uuid::Uuid::new_v4(),
                purpose: "vault".to_owned(),
                blob,
                respond: None,
            },
            8,
            &tx,
        );
        let Some(Answer::Reply(unknown)) = rx.try_recv().ok() else {
            panic!("an unknown id still answers");
        };
        let ServerMessage::Reply { reply_to, body } = *unknown else {
            panic!("an unknown id's answer is not a reply");
        };
        assert_eq!(reply_to, 8);
        assert_eq!(body, serde_json::json!(false), "an unknown id cannot be created");
    }

    /// **A submitted review carries its summary into the same spend**, and
    /// only on a reply that says the round was sealed (#2283).
    #[tokio::test]
    async fn a_submit_spends_the_landed_words_its_summary_sends() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        let transport = a_transport(&fleet.workspace());
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        land(&transport, &seat, "spoken words");

        let submit = |summary: &str| {
            let (tx, rx) = oneshot::channel();
            let command = Command::SubmitReview {
                project: "proj".to_owned(),
                branch: "b".to_owned(),
                summary: Some(summary.to_owned()),
                thread_ids: Vec::new(),
                origin: seat.clone(),
                respond: Some(tx),
            };
            let (reply_tx, replies) = mpsc::unbounded_channel();
            answered(&transport, command, 7, rx, &reply_tx);
            drop(replies);
        };

        submit("a different overview");
        assert!(still_landed(&transport, &seat), "a summary that is not the words leaves them");

        submit("spoken words");
        assert!(!still_landed(&transport, &seat), "and the summary that is them spends them");
    }

    /// The transport answers a call's output read from its own held copy: the
    /// frame that names the file is a `ChatAppended` row the fold has applied,
    /// and the session task keeps no conversation to ask.
    #[tokio::test]
    async fn a_call_output_read_resolves_from_the_transports_held_copy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        let conversations = Arc::new(crate::transport::conversation::Conversations::new());
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::clone(&conversations),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            heartbeat: Heartbeat::default(),
        };
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(Vec::new(), 0, 0));

        let path = std::env::temp_dir()
            .join(format!("forge-call-output-transport-{}.log", std::process::id()));
        std::fs::write(&path, "one\ntwo\n").expect("write the output file");
        let msg: forge_primitives::Message = serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "task_notification",
            "task_id": "t-1",
            "tool_use_id": "tu-1",
            "status": "completed",
            "output_file": path.display().to_string(),
            "summary": "done",
            "session_id": "sess-1",
            "uuid": "u-1",
        }))
        .expect("a task notification frame");
        conversations
            .apply(&SessionUpdate::ChatAppended { key: seat.clone(), msg, source: None }, Some(1));

        assert_eq!(
            call_output(&state, &seat, "tu-1").await,
            forge_primitives::CallOutput::Lines(vec!["one".to_owned(), "two".to_owned()]),
            "the copy's own frame names the file the read returns",
        );
        assert_eq!(
            call_output(&state, &seat, "tu-unknown").await,
            forge_primitives::CallOutput::NoPath,
            "a call the copy does not name is the no-path reason",
        );
        std::fs::remove_file(&path).expect("remove the output file");
        assert_eq!(
            call_output(&state, &seat, "tu-1").await,
            forge_primitives::CallOutput::FileGone,
            "a named file that has gone is its own reason, not an empty tail",
        );
    }

    /// **The conversation lock covers only reading the call's target.** A
    /// call-output poll runs off the loop on the blocking pool, and resolving
    /// or reading the file must not hold the seat's lock while it runs: the
    /// fold of the seat's stream takes that lock to apply every frame, so a
    /// parked read would stop every seat behind it (row d9f20f1d). The
    /// target here is a `task_notification`'s `output_file` (a named path),
    /// so the parked read proves the lock is free across path resolution and
    /// the file read (it times out if the guard were still held).
    /// `a_running_call_output_hold_keeps_the_lock_free_across_composition`
    /// proves the same for a still-running call whose path is composed from
    /// the seat's cwd and the sessions catalog's slug, across composition,
    /// the existence check and the file read.
    #[tokio::test]
    async fn a_call_output_read_holds_the_conversation_lock_only_for_its_target() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(Vec::new(), 0, 0));

        let path = dir.path().join("call-output.log");
        std::fs::write(&path, "one\n").expect("write the output file");
        let msg: forge_primitives::Message = serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "task_notification",
            "task_id": "t-1",
            "tool_use_id": "tu-1",
            "status": "completed",
            "output_file": path.display().to_string(),
            "summary": "done",
            "session_id": "sess-1",
            "uuid": "u-1",
        }))
        .expect("a task notification frame");
        state
            .conversations
            .apply(&SessionUpdate::ChatAppended { key: seat.clone(), msg, source: None }, Some(1));

        let hold = super::call_output_hold::arm(&seat, "tu-1");
        let reader = {
            let state = Arc::clone(&state);
            let seat = seat.clone();
            tokio::spawn(async move { super::call_output(&state, &seat, "tu-1").await })
        };
        tokio::time::timeout(Duration::from_secs(10), hold.entered().notified())
            .await
            .expect("the read parked after reading the target and before path composition");

        let copy = state.conversations.get(&seat).expect("the seat is held");
        let locked = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::task::spawn_blocking(move || {
                let conversation = copy.lock();
                conversation.messages().len()
            }),
        )
        .await
        .expect("the conversation lock is free while the read is parked")
        .expect("the lock probe ran");
        assert_eq!(locked, 1, "the free lock still sees the copy's one message");

        hold.release();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(10), reader)
                .await
                .expect("the read finishes once released")
                .expect("the read task did not panic"),
            forge_primitives::CallOutput::Lines(vec!["one".to_owned()]),
            "the parked read still answers the file's tail",
        );
        std::fs::remove_file(&path).expect("remove the output file");
    }

    /// Restores the task-output base when the test that set it unwinds, so an
    /// assertion panic does not leak the override into later tests.
    struct TaskOutputBaseReset;
    impl Drop for TaskOutputBaseReset {
        fn drop(&mut self) {
            forge_workspace::output_tail::set_task_output_base(None);
        }
    }

    /// **A still-running call's output is found under the seat's own cwd.**
    /// The launch frame carries no output path; the path is composed from its
    /// `session_id` and `task_id`, the seat's cwd the server supplies, and
    /// the sessions catalog's slug rule, against a base the test plants its
    /// own tree under.
    #[tokio::test]
    async fn a_running_call_output_is_found_under_the_seats_cwd() {
        use std::os::unix::fs::MetadataExt as _;

        let dir = tempfile::tempdir().expect("tempdir");
        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(Vec::new(), 0, 0));

        let base = tempfile::tempdir().expect("the task output base");
        forge_workspace::output_tail::set_task_output_base(Some(base.path().to_path_buf()));
        let _base_reset = TaskOutputBaseReset;
        let cwd = state.surface.cwd_for_session(&seat).expect("the seat's cwd resolves");
        let slug = forge_workspace::userdata::catalog::scan::project_key_for_directory(Some(
            &cwd.to_string_lossy(),
        ));
        let uid = std::fs::metadata(base.path()).expect("the base metadata").uid();
        let tasks =
            base.path().join(format!("claude-{uid}")).join(slug).join("sess-run").join("tasks");
        std::fs::create_dir_all(&tasks).expect("create the planted tasks tree");
        std::fs::write(tasks.join("t-run.output"), "planted\n").expect("plant the output file");

        let msg: forge_primitives::Message = serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "task_started",
            "task_id": "t-run",
            "description": "watch",
            "uuid": "u-run",
            "session_id": "sess-run",
            "tool_use_id": "tu-run",
        }))
        .expect("a task_started frame");
        state
            .conversations
            .apply(&SessionUpdate::ChatAppended { key: seat.clone(), msg, source: None }, Some(1));

        assert_eq!(
            call_output(&state, &seat, "tu-run").await,
            forge_primitives::CallOutput::Lines(vec!["planted".to_owned()]),
            "the running call's output is composed under the seat's cwd's slug",
        );
        assert_eq!(
            call_output(&state, &seat, "tu-unknown").await,
            forge_primitives::CallOutput::NoPath,
            "a call with no frame is no-path",
        );
    }

    /// **A running call's output read keeps the conversation lock free across
    /// path composition and the existence check.** The sibling test above
    /// proves the lock is released before the named-path read; this proves
    /// it for a still-running call, whose path is composed from the seat's
    /// cwd and the sessions catalog's slug before the file's existence is
    /// checked. The read parks after taking the target out of the held copy
    /// and before composing the path; a thread taking the seat's lock while
    /// it is parked must succeed promptly and see the copy's message.
    #[tokio::test]
    async fn a_running_call_output_hold_keeps_the_lock_free_across_composition() {
        use std::os::unix::fs::MetadataExt as _;

        let dir = tempfile::tempdir().expect("tempdir");
        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(Vec::new(), 0, 0));

        let base = tempfile::tempdir().expect("the task output base");
        forge_workspace::output_tail::set_task_output_base(Some(base.path().to_path_buf()));
        let _base_reset = TaskOutputBaseReset;
        let cwd = state.surface.cwd_for_session(&seat).expect("the seat's cwd resolves");
        let slug = forge_workspace::userdata::catalog::scan::project_key_for_directory(Some(
            &cwd.to_string_lossy(),
        ));
        let uid = std::fs::metadata(base.path()).expect("the base metadata").uid();
        let tasks =
            base.path().join(format!("claude-{uid}")).join(slug).join("sess-1").join("tasks");
        std::fs::create_dir_all(&tasks).expect("create the planted tasks tree");
        std::fs::write(tasks.join("t-1.output"), "one\n").expect("plant the output file");

        let msg: forge_primitives::Message = serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "task_started",
            "task_id": "t-1",
            "description": "watch",
            "uuid": "u-1",
            "session_id": "sess-1",
            "tool_use_id": "tu-1",
        }))
        .expect("a task_started frame");
        state
            .conversations
            .apply(&SessionUpdate::ChatAppended { key: seat.clone(), msg, source: None }, Some(1));

        let hold = super::call_output_hold::arm(&seat, "tu-1");
        let reader = {
            let state = Arc::clone(&state);
            let seat = seat.clone();
            tokio::spawn(async move { super::call_output(&state, &seat, "tu-1").await })
        };
        tokio::time::timeout(Duration::from_secs(10), hold.entered().notified())
            .await
            .expect("the read parked after reading the target and before composing the path");

        let copy = state.conversations.get(&seat).expect("the seat is held");
        let locked = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::task::spawn_blocking(move || {
                let conversation = copy.lock();
                conversation.messages().len()
            }),
        )
        .await
        .expect("the conversation lock is free while composition and the existence check run")
        .expect("the lock probe ran");
        assert_eq!(locked, 1, "the free lock still sees the copy's one message");

        hold.release();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(10), reader)
                .await
                .expect("the read finishes once released")
                .expect("the read task did not panic"),
            forge_primitives::CallOutput::Lines(vec!["one".to_owned()]),
            "the parked read still composes the path and answers the file's tail",
        );
    }

    /// **A panic in the encode answers the loop; a cancellation does not.** The
    /// release and the end of the connection cancel the read and send their own
    /// answer, so a guard that fired on both would answer one ask twice. The
    /// panic half drives the spawn the connection itself uses, so a spawn that
    /// stops arming the guard fails here.
    #[tokio::test]
    async fn a_panicking_read_answers_the_loop_and_a_cancelled_one_does_not() {
        let (reply, mut answers) = mpsc::unbounded_channel();
        // A panic inside the read's task, the guard dropped by the unwind as
        // the task's own future is.
        let guard = ReadAnswerGuard {
            reply,
            generation: 0,
            subject: Subject::Home,
            seat: None,
            peer: "127.0.0.1:1".parse().expect("a peer"),
            open_at: Instant::now(),
            queue_ms: 0.0,
            prelude_ms: 0.0,
            queued_ms: 0.0,
            hold_ms: 0.0,
            answered: false,
        };
        let _task = spawn_read(guard, async { panic!("the encode broke") });
        let answer = tokio::time::timeout(Duration::from_secs(5), answers.recv())
            .await
            .expect("the panic answered the loop")
            .expect("the channel is open");
        let Answer::Read(read) = answer else { panic!("a read's answer, not a reply") };
        assert!(
            read.outcome
                .as_ref()
                .err()
                .is_some_and(|why| why.to_string().contains("without an answer")),
            "the refusal names what happened",
        );

        // A drop that is not a panic - a cancellation - answers nothing.
        let (reply, mut answers) = mpsc::unbounded_channel();
        let cancelled = ReadAnswerGuard {
            reply,
            generation: 0,
            subject: Subject::Home,
            seat: None,
            peer: "127.0.0.1:1".parse().expect("a peer"),
            open_at: Instant::now(),
            queue_ms: 0.0,
            prelude_ms: 0.0,
            queued_ms: 0.0,
            hold_ms: 0.0,
            answered: false,
        };
        drop(cancelled);
        assert!(answers.try_recv().is_err(), "a cancelled read answered its own ask twice");
    }

    /// **Only a ping that went out can go unanswered.** The state holds no
    /// read clock at all, so a quiet read - a connection busy in one long
    /// write - cannot be mistaken for silence: a beat with no outstanding
    /// ping asks again, however long it has been.
    #[tokio::test]
    async fn a_ping_is_the_only_thing_that_can_go_unanswered() {
        let dead = Duration::from_secs(60);
        let keepalive = Keepalive::default();
        let start = tokio::time::Instant::now();

        assert_eq!(keepalive.beat(start, dead), Beat::Ping, "no ping out: ask");
        assert_eq!(
            keepalive.beat(start + Duration::from_secs(65), dead),
            Beat::Ping,
            "nothing was sent, so nothing went unanswered and the beat asks",
        );

        // A ping ON THE WIRE is what starts the clock, and the writer's
        // completion is what tells the beat that.
        let at = tokio::time::Instant::now();
        keepalive.stamp_if_unheard(keepalive.generation(), at);
        assert_eq!(
            keepalive.beat(at + Duration::from_secs(30), dead),
            Beat::Wait,
            "inside the bound the answer is still owed",
        );
        assert_eq!(
            keepalive.beat(at + Duration::from_secs(65), dead),
            Beat::Reap,
            "past it the peer has not answered, and that is the evidence",
        );
    }

    /// **Asking does not stamp the deadline.** A send can block in flush
    /// behind a full buffer; a deadline taken when the beat decided would
    /// expire before the peer ever saw the ping, and the next tick would cut
    /// a peer that was never given time to answer.
    #[test]
    fn asking_does_not_stamp_the_deadline() {
        let dead = Duration::from_secs(60);
        let keepalive = Keepalive::default();
        let start = tokio::time::Instant::now();

        assert_eq!(keepalive.beat(start, dead), Beat::Ping);
        assert_eq!(keepalive.sent(), None, "the deadline starts when the ping is on the wire");
    }

    /// **A pointer move and a wheel are streams; a text, a key and a click
    /// are not.** The gate decides which refused gestures get a line, so a
    /// stream mistaken for discrete floods the log, and a click mistaken for
    /// a stream leaves the refusal with no record.
    #[test]
    fn only_discrete_gestures_are_recorded() {
        use forge_primitives::browser::InputModifiers;

        let mouse = |action| BrowserInputEvent::Mouse {
            action,
            x: 1.0,
            y: 2.0,
            button: 0,
            clicks: 1,
            modifiers: InputModifiers::default(),
        };
        assert!(discrete_gesture(&mouse(MouseAction::Press)));
        assert!(discrete_gesture(&mouse(MouseAction::Release)));
        assert!(!discrete_gesture(&mouse(MouseAction::Move)));
        assert!(!discrete_gesture(&BrowserInputEvent::Wheel {
            x: 1.0,
            y: 2.0,
            delta_x: 3.0,
            delta_y: 4.0,
            modifiers: InputModifiers::default(),
        }));
        assert!(discrete_gesture(&BrowserInputEvent::Text { text: "x".to_owned() }));
        assert!(discrete_gesture(&BrowserInputEvent::Key {
            down: true,
            key: "Enter".to_owned(),
            code: "Enter".to_owned(),
            windows_vk: 13,
            modifiers: InputModifiers::default(),
        }));
        assert!(discrete_gesture(&BrowserInputEvent::Key {
            down: false,
            key: "Enter".to_owned(),
            code: "Enter".to_owned(),
            windows_vk: 13,
            modifiers: InputModifiers::default(),
        }));
    }

    /// **Every arm names itself**: a record that said "gesture" for a wheel
    /// and a key would leave the reader guessing which one the page missed.
    #[test]
    fn every_gesture_kind_names_itself() {
        use forge_primitives::browser::InputModifiers;

        let mouse = |action| BrowserInputEvent::Mouse {
            action,
            x: 1.0,
            y: 2.0,
            button: 0,
            clicks: 1,
            modifiers: InputModifiers::default(),
        };
        assert_eq!(gesture_kind(&mouse(MouseAction::Press)), "mouse press");
        assert_eq!(gesture_kind(&mouse(MouseAction::Release)), "mouse release");
        assert_eq!(gesture_kind(&mouse(MouseAction::Move)), "mouse move");
        assert_eq!(
            gesture_kind(&BrowserInputEvent::Wheel {
                x: 1.0,
                y: 2.0,
                delta_x: 3.0,
                delta_y: 4.0,
                modifiers: InputModifiers::default(),
            }),
            "wheel",
        );
        let key = |down| BrowserInputEvent::Key {
            down,
            key: "Enter".to_owned(),
            code: "Enter".to_owned(),
            windows_vk: 13,
            modifiers: InputModifiers::default(),
        };
        assert_eq!(gesture_kind(&key(true)), "key down");
        assert_eq!(gesture_kind(&key(false)), "key up");
        assert_eq!(gesture_kind(&BrowserInputEvent::Text { text: "x".to_owned() }), "text");
    }

    /// **A refused text is counted, never quoted.** The log's own record of a
    /// gesture names its kind and, for text, how long it was.
    #[test]
    fn a_gesture_is_named_by_its_kind_not_its_text() {
        assert_eq!(gesture_kind(&BrowserInputEvent::Text { text: "hunter2".to_owned() }), "text");
        assert_eq!(text_chars(&BrowserInputEvent::Text { text: "hunter2".to_owned() }), Some(7));
        assert_eq!(
            text_chars(&BrowserInputEvent::Key {
                down: false,
                key: "a".to_owned(),
                code: "KeyA".to_owned(),
                windows_vk: 65,
                modifiers: forge_primitives::browser::InputModifiers::default(),
            }),
            None
        );
    }

    /// The address a test's own socket is attached from; no listener is
    /// bound, so nothing dials it.
    fn attached_from() -> std::net::SocketAddr {
        "127.0.0.1:0".parse().expect("a test address")
    }

    /// The origin a desktop shell's webview dials from.
    const SHELL_ORIGIN: &str = "tauri://localhost";

    /// A socket that accepts every frame at once and never says anything
    /// back, for the tests that only need a send to complete.
    struct NullSink;

    impl futures_util::Stream for NullSink {
        type Item = Result<Message, axum::Error>;
        fn poll_next(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            std::task::Poll::Pending
        }
    }

    impl futures_util::Sink<Message> for NullSink {
        type Error = axum::Error;
        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn start_send(self: std::pin::Pin<&mut Self>, _item: Message) -> Result<(), Self::Error> {
            Ok(())
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// The door a [`Gated`] socket's flush waits behind.
    #[derive(Clone, Default)]
    struct Gate {
        open: Arc<std::sync::atomic::AtomicBool>,
        waker: Arc<Mutex<Option<std::task::Waker>>>,
    }

    impl Gate {
        /// Let the held flush finish, and wake the writer that parked on it.
        fn open(&self) {
            self.open.store(true, Ordering::Relaxed);
            if let Some(waker) = self.waker.lock().expect("the gate").take() {
                waker.wake();
            }
        }
    }

    /// A socket whose stream the test feeds and whose flush is held until the
    /// test opens the gate: a peer that is reading nothing while the
    /// connection is still up. Every frame the sink was handed is kept, in
    /// order, so a test can read what crossed and in what order.
    struct Gated {
        inbound: mpsc::UnboundedReceiver<Message>,
        fed: Arc<Mutex<Vec<Message>>>,
        gate: Gate,
        /// Signalled the first time a flush is held, so a test knows a write
        /// is in flight.
        held: Option<oneshot::Sender<()>>,
    }

    impl futures_util::Stream for Gated {
        type Item = Result<Message, axum::Error>;
        fn poll_next(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            self.inbound.poll_recv(cx).map(|said| said.map(Ok))
        }
    }

    impl futures_util::Sink<Message> for Gated {
        type Error = axum::Error;

        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn start_send(self: std::pin::Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
            self.fed.lock().expect("the frame log").push(item);
            Ok(())
        }
        fn poll_flush(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            if self.gate.open.load(Ordering::Relaxed) {
                return std::task::Poll::Ready(Ok(()));
            }
            if let Some(held) = self.held.take() {
                let _ = held.send(());
            }
            *self.gate.waker.lock().expect("the gate") = Some(cx.waker().clone());
            std::task::Poll::Pending
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// A socket that keeps every message it is handed and never says
    /// anything back, so a test can read the frame a path actually wrote.
    struct Recorded(Arc<Mutex<Vec<Message>>>);

    impl futures_util::Stream for Recorded {
        type Item = Result<Message, axum::Error>;
        fn poll_next(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            std::task::Poll::Pending
        }
    }

    impl futures_util::Sink<Message> for Recorded {
        type Error = axum::Error;

        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn start_send(self: std::pin::Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
            if let Ok(mut held) = self.0.lock() {
                held.push(item);
            }
            Ok(())
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// **A text frame written by a path that never calls `frame_for` is
    /// compressed too** (#2560): the batched stream and a subscribe's queued
    /// backlog write through `feed`, and the encoder rides the socket so they
    /// cannot bypass it.
    #[tokio::test]
    async fn a_batched_text_frame_crosses_the_encoder() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let mut socket =
            ClientSocket::new(Recorded(Arc::clone(&recorded)), true, Arc::new(Progress::new()));
        let text =
            format!("{{\"kind\":\"update\",\"pad\":\"{}\"}}", "x".repeat(COMPRESSED_MIN_BYTES));
        futures_util::SinkExt::send(&mut socket, Message::Text(text.clone().into()))
            .await
            .expect("the frame goes");
        socket.settle().await;
        let held = recorded.lock().expect("the frame log");
        let Some(Message::Binary(bytes)) = held.first() else {
            panic!("a text frame over the threshold crossed as text: {:?}", held.first())
        };
        assert_eq!(bytes.first().copied(), Some(COMPRESSED_JSON_TAG), "the compressed kind tag");
        let mut body = String::new();
        std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&bytes[1..]), &mut body)
            .expect("the body inflates");
        assert_eq!(body, text, "the body is the frame it stood for");
    }

    /// **A text frame the encoder leaves alone is handed on as itself**
    /// (#2560): a frame under the threshold, or one for a client that never
    /// declared the capability, is the frame the caller built. Rebuilding it
    /// would copy every frame the batched stream and the subscribe backlog
    /// write, which are the hottest writes on the socket.
    #[tokio::test]
    async fn a_text_frame_the_encoder_leaves_alone_is_not_rebuilt() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let mut socket =
            ClientSocket::new(Recorded(Arc::clone(&recorded)), true, Arc::new(Progress::new()));
        let frame = Message::Text("{\"kind\":\"update\"}".into());
        let Message::Text(kept) = &frame else { panic!("a text frame") };
        // Kept alive across the send: a rebuilt string could otherwise land
        // on the address the original freed and pass by accident.
        let kept = kept.clone();
        let address = kept.as_str().as_ptr();
        futures_util::SinkExt::send(&mut socket, frame).await.expect("the frame goes");
        socket.settle().await;
        {
            let held = recorded.lock().expect("the frame log");
            let Some(Message::Text(sent)) = held.first() else {
                panic!("an under-threshold frame was not text: {:?}", held.first())
            };
            assert_eq!(
                sent.as_str().as_ptr(),
                address,
                "the encoder rebuilt a text frame it should have passed through"
            );
        }

        // The control: a client that never declared the capability gets its
        // large frame passed through too, whatever its size.
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let mut socket =
            ClientSocket::new(Recorded(Arc::clone(&recorded)), false, Arc::new(Progress::new()));
        let frame = Message::Text("x".repeat(COMPRESSED_MIN_BYTES).into());
        let Message::Text(kept) = &frame else { panic!("a text frame") };
        let kept = kept.clone();
        let address = kept.as_str().as_ptr();
        futures_util::SinkExt::send(&mut socket, frame).await.expect("the frame goes");
        socket.settle().await;
        {
            let held = recorded.lock().expect("the frame log");
            let Some(Message::Text(sent)) = held.first() else {
                panic!("a non-declaring client's frame was not text: {:?}", held.first())
            };
            assert_eq!(
                sent.as_str().as_ptr(),
                address,
                "a non-declaring client's frame was rebuilt"
            );
        }

        // **The threshold is inclusive**: a frame of exactly the minimum
        // compresses for a client that declared the capability.
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let mut socket =
            ClientSocket::new(Recorded(Arc::clone(&recorded)), true, Arc::new(Progress::new()));
        let frame = Message::Text("x".repeat(COMPRESSED_MIN_BYTES).into());
        futures_util::SinkExt::send(&mut socket, frame).await.expect("the frame goes");
        socket.settle().await;
        let held = recorded.lock().expect("the frame log");
        assert!(
            matches!(
                held.first(),
                Some(Message::Binary(bytes)) if bytes.first().copied() == Some(COMPRESSED_JSON_TAG)
            ),
            "a frame at the threshold must cross compressed",
        );
    }

    /// The clock a measured write reads, recording the frame each start was
    /// handed and answering a fixed second. **Deterministic**: the test never
    /// waits, and a start read taken before the frame exists records nothing.
    struct FakeClock {
        starts: std::cell::RefCell<Vec<usize>>,
        base: Instant,
    }

    impl WriteClock for FakeClock {
        fn start(&self, frame: &Message) -> Instant {
            self.starts.borrow_mut().push(frame_bytes(frame));
            self.base
        }

        fn end(&self) -> Instant {
            self.base + Duration::from_secs(1)
        }
    }

    /// A sink whose write is held until the test releases it.
    struct HeldSink {
        ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl futures_util::Sink<Message> for HeldSink {
        type Error = axum::Error;
        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            if self.ready.load(std::sync::atomic::Ordering::Relaxed) {
                std::task::Poll::Ready(Ok(()))
            } else {
                std::task::Poll::Pending
            }
        }
        fn start_send(self: std::pin::Pin<&mut Self>, _item: Message) -> Result<(), Self::Error> {
            Ok(())
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// A peer that stopped reading: its stream hands over whatever the test
    /// sends and then parks, and its writes take frames into a buffer whose
    /// flush never completes - the socket a peer that vanished mid-frame
    /// leaves behind.
    struct StoppedReading {
        inbound: mpsc::UnboundedReceiver<Message>,
        /// Signalled the first time a flush hangs, which is the moment the
        /// connection is stuck in a write with the role already held.
        writing: Option<oneshot::Sender<()>>,
    }

    impl futures_util::Stream for StoppedReading {
        type Item = Result<Message, axum::Error>;

        fn poll_next(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            self.inbound.poll_recv(cx).map(|said| said.map(Ok))
        }
    }

    impl futures_util::Sink<Message> for StoppedReading {
        type Error = axum::Error;

        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn start_send(self: std::pin::Pin<&mut Self>, _item: Message) -> Result<(), Self::Error> {
            Ok(())
        }
        fn poll_flush(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            if let Some(writing) = self.writing.take() {
                let _ = writing.send(());
            }
            std::task::Poll::Pending
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// **A completion that arrives after the answer is dropped.** The select
    /// reads a Pong before the writer's completion, so the primitive is what
    /// keeps an answered ping from arming a deadline: the generation moved
    /// since the ping was queued, so the stamp is skipped.
    #[tokio::test]
    async fn a_stamp_for_a_ping_already_answered_is_dropped() {
        let keepalive = Keepalive::default();
        let generation = keepalive.generation();
        keepalive.heard();
        keepalive.stamp_if_unheard(generation, tokio::time::Instant::now());
        assert_eq!(keepalive.sent(), None, "an answered ping owes nothing");
    }

    /// Any frame is the answer, and the next beat asks again rather than
    /// reaping.
    #[tokio::test]
    async fn an_answer_clears_the_outstanding_ping() {
        let dead = Duration::from_secs(60);
        let keepalive = Keepalive::default();
        let at = tokio::time::Instant::now();
        keepalive.stamp_if_unheard(keepalive.generation(), at);

        keepalive.heard();

        assert_eq!(
            keepalive.beat(at + Duration::from_secs(65), dead),
            Beat::Ping,
            "the answer retired the ping, so the next beat asks again",
        );
    }

    /// **A peer that stops reading is cut at the write bound, its role passes
    /// to the waiter, and the release names the write.**
    ///
    /// The mirror of the keepalive's case (#2473): a peer that vanishes with a
    /// frame IN FLIGHT leaves no ping outstanding, so no beat can see it - the
    /// write is the only thing that can. **The connection ends rather than the
    /// write being retried**: half a frame cannot be resumed, so keeping the
    /// socket would deliver garbage to a client still parsing the frame it
    /// began.
    #[tokio::test(start_paused = true)]
    async fn a_peer_that_stops_reading_is_cut_at_the_write_bound() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));

        let (inbound, peer_in) = mpsc::unbounded_channel();
        let (writing, stuck) = oneshot::channel();
        let mut peer = ClientSocket::new(
            StoppedReading { inbound: peer_in, writing: Some(writing) },
            false,
            Arc::new(Progress::new()),
        );
        let settings = crate::transport::settings_channel();
        let driven = tokio::spawn({
            let state = Arc::clone(&state);
            async move {
                let receiver = settings.subscribe();
                drive(
                    &mut peer,
                    &state,
                    attached_from(),
                    receiver,
                    None,
                    &mut ConnectionLife::new(mint_connection_id()),
                )
                .await
            }
        });

        // The snapshot answering the subscribe is the frame whose write
        // stops.
        inbound
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Usage,
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the peer's one message goes");
        stuck.await.expect("the subscribe's answer reaches the socket");

        // **The bound, reached on the test's own clock**: a drive that never
        // ends fails by name here rather than hanging the run.
        let outcome = tokio::time::timeout(WRITE_BOUND * 2, driven)
            .await
            .expect("the connection ends at the write bound rather than never")
            .expect("the connection task joins");
        let error = outcome.expect_err("a peer that stopped reading must not end cleanly");
        let stalled = error.downcast_ref::<WriteStalled>().unwrap_or_else(|| {
            panic!(
                "the connection ends on the write bound rather than on a socket error: {error:?}"
            )
        });
        assert!(
            stalled.waited >= WRITE_BOUND,
            "the bound's own record carries how long the write ran: {:?}",
            stalled.waited,
        );
    }

    /// A fake socket whose inbound is a channel and whose writes are logged.
    struct Feeding {
        inbound: mpsc::UnboundedReceiver<Message>,
        fed: Arc<Mutex<Vec<Message>>>,
    }

    impl futures_util::Stream for Feeding {
        type Item = Result<Message, axum::Error>;
        fn poll_next(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            self.inbound.poll_recv(cx).map(|next| next.map(Ok))
        }
    }

    impl futures_util::Sink<Message> for Feeding {
        type Error = axum::Error;
        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn start_send(self: std::pin::Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
            if let Ok(mut held) = self.fed.lock() {
                held.push(item);
            }
            Ok(())
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// A claim-test connection's handles: the sender into its socket, the
    /// frames it wrote, and its task.
    type ClaimConnection = (
        mpsc::UnboundedSender<Message>,
        Arc<Mutex<Vec<Message>>>,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    );

    /// Drive one connection over a fake socket, answering its frames through
    /// `to_server` and reading its writes from `fed`.
    fn a_driven_connection(state: &Arc<TransportState>) -> ClaimConnection {
        let (to_server, inbound) = mpsc::unbounded_channel();
        let fed = Arc::new(Mutex::new(Vec::new()));
        let mut socket = ClientSocket::new(
            Feeding { inbound, fed: Arc::clone(&fed) },
            false,
            Arc::new(Progress::new()),
        );
        let settings = crate::transport::settings_channel();
        let state = Arc::clone(state);
        let driven = tokio::spawn(async move {
            let receiver = settings.subscribe();
            drive(
                &mut socket,
                &state,
                attached_from(),
                receiver,
                None,
                &mut ConnectionLife::new(mint_connection_id()),
            )
            .await
        });
        (to_server, fed, driven)
    }

    /// [`a_driven_connection`] with its answer lane's sending end in hand, so
    /// a test can answer as a released read would.
    fn a_driven_connection_with_answers(
        state: &Arc<TransportState>,
    ) -> (ClaimConnection, mpsc::UnboundedSender<Answer>) {
        let (to_server, inbound) = mpsc::unbounded_channel();
        let fed = Arc::new(Mutex::new(Vec::new()));
        let mut socket = ClientSocket::new(
            Feeding { inbound, fed: Arc::clone(&fed) },
            false,
            Arc::new(Progress::new()),
        );
        let settings = crate::transport::settings_channel();
        let lane = AnswerChannel::open();
        let reply = lane.reply.clone();
        let state = Arc::clone(state);
        let driven = tokio::spawn(async move {
            let receiver = settings.subscribe();
            drive_with_replies(
                &mut socket,
                &state,
                attached_from(),
                receiver,
                None,
                &mut ConnectionLife::new(mint_connection_id()),
                lane,
            )
            .await
        });
        ((to_server, fed, driven), reply)
    }

    /// Wait until the log holds a frame matching `wanted`, bounded by a
    /// deadline: a condition that never arrives fails the caller's assertion
    /// instead of hanging the run.
    async fn until_frame(
        fed: &Arc<Mutex<Vec<Message>>>,
        wanted: impl Fn(&ServerMessage) -> bool,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if fed.lock().is_ok_and(|frames| written_frame(&frames, &wanted).is_some()) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    fn claim_frame(enrolment: &str, purpose: &str) -> Message {
        Message::Text(
            serde_json::to_string(&ClientMessage::VaultEnrolmentClaim {
                enrolment: enrolment.to_owned(),
                purpose: purpose.to_owned(),
            })
            .expect("the claim encodes")
            .into(),
        )
    }

    /// **A refused claim hears no rotation.** An id the store does not hold
    /// leaves the connection unclaimed - and a handler that marked before the
    /// check would deliver the token here. **The wire's purpose is not the
    /// check** (the vault row is), so only the id can refuse a claim.
    #[tokio::test]
    async fn a_refused_claim_hears_no_rotation() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let workspace = fleet.workspace();
        let id = uuid::Uuid::new_v4();
        workspace
            .enrol_biometric(
                id,
                "this device",
                "vault",
                &forge_primitives::biometric::BiometricBlob::encode(b"wrapped").blob,
            )
            .expect("the enrol lands");
        let state = Arc::new(TransportState::for_workspace(&workspace));
        let (to_server, fed, driven) = a_driven_connection(&state);

        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Home,
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the subscribe goes");
        // **The subscribe's own answer first**: the claim must be processed
        // by a loop that is already free, or this test proves nothing.
        assert!(
            until_frame(&fed, |message| matches!(message, ServerMessage::Snapshot { .. })).await,
            "the home snapshot crossed",
        );
        // An id the store never saw.
        to_server
            .send(claim_frame(&uuid::Uuid::new_v4().to_string(), "vault"))
            .expect("the claim goes");
        // **The claims-processed fence.** A second subscription's snapshot
        // cannot be answered before the frames queued ahead of it have run,
        // so once this seat's snapshot lands the refused claim has been
        // handled - no yield counting.
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Session(seat.clone()),
                    answering: false,
                    review: false,
                })
                .expect("the fence subscribe encodes")
                .into(),
            ))
            .expect("the fence subscribe goes");
        assert!(
            until_frame(&fed, |message| matches!(
                message,
                ServerMessage::Snapshot { subject: Subject::Session(got), .. } if *got == seat
            ))
            .await,
            "the claim fence's snapshot crossed",
        );

        fleet.emit(SessionUpdate::VaultRotated { refresh_token: "next".to_owned() });
        // **The update-stream fence**: a lock is every view's news and rides
        // the same stream, so once it is written any rotation ahead of it is
        // already in the log.
        fleet.emit(SessionUpdate::VaultLockChanged { locked: true });
        assert!(
            until_frame(&fed, |message| matches!(
                message,
                ServerMessage::Update { update, .. }
                    if matches!(&**update, SessionUpdate::VaultLockChanged { locked } if *locked)
            ))
            .await,
            "the lock fence crossed",
        );

        let rotated = {
            let frames = fed.lock().expect("the frame log");
            written_frame(
                &frames,
                |message| matches!(message, ServerMessage::Update { update, .. } if matches!(**update, SessionUpdate::VaultRotated { .. })),
            )
        };
        assert_eq!(rotated, None, "an unclaimed connection is never written a rotation");
        drop(to_server);
        let _ = driven.await;
    }

    /// **A revoked enrolment stops hearing rotations at once.** The claim is
    /// re-checked against the store at delivery, so a device revoked between
    /// its claim and the next rotation hears nothing on the connection it
    /// already holds - not just on the next one it opens.
    #[tokio::test]
    async fn a_revoked_claim_hears_no_later_rotation() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let workspace = fleet.workspace();
        let id = uuid::Uuid::new_v4();
        workspace
            .enrol_biometric(
                id,
                "this device",
                "vault",
                &forge_primitives::biometric::BiometricBlob::encode(b"wrapped").blob,
            )
            .expect("the enrol lands");
        let state = Arc::new(TransportState::for_workspace(&workspace));
        let (to_server, fed, driven) = a_driven_connection(&state);

        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Home,
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the subscribe goes");
        assert!(
            until_frame(&fed, |message| matches!(message, ServerMessage::Snapshot { .. })).await,
            "the home snapshot crossed",
        );
        to_server.send(claim_frame(&id.to_string(), "vault")).expect("the claim goes");
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }

        fleet.emit(SessionUpdate::VaultRotated { refresh_token: "first".to_owned() });
        assert!(
            until_frame(&fed, |message| matches!(
                message,
                ServerMessage::Update { update, .. }
                    if matches!(&**update, SessionUpdate::VaultRotated { refresh_token } if refresh_token == "first")
            ))
            .await,
            "the claimed connection heard the first rotation",
        );

        workspace.revoke_biometric(id, None).expect("the revoke lands");
        fleet.emit(SessionUpdate::VaultRotated { refresh_token: "second".to_owned() });
        // **The ordering fence**: a lock is every view's news and rides the
        // same stream, so once it is written, every update ahead of it -
        // including a rotation, had one been forwarded - is already in the
        // log.
        fleet.emit(SessionUpdate::VaultLockChanged { locked: true });
        assert!(
            until_frame(&fed, |message| matches!(
                message,
                ServerMessage::Update { update, .. }
                    if matches!(&**update, SessionUpdate::VaultLockChanged { locked } if *locked)
            ))
            .await,
            "the lock fence crossed",
        );
        let rotations = fed
            .lock()
            .expect("the frame log")
            .iter()
            .filter(|frame| {
                matches!(frame, Message::Text(text) if serde_json::from_str::<ServerMessage>(text)
                .is_ok_and(|message| matches!(
                    message,
                    ServerMessage::Update { update, .. }
                        if matches!(&*update, SessionUpdate::VaultRotated { .. })
                )))
            })
            .count();
        assert_eq!(rotations, 1, "a revoked claim is never written another rotation");
        drop(to_server);
        let _ = driven.await;
    }

    /// **A matched claim marks the connection even when the session holds no
    /// token**, so the next rotation reaches it: the common locked start.
    /// **The purpose the client names is not the check** - the vault row is -
    /// so a claim naming another purpose still hears the rotation.
    #[tokio::test]
    async fn a_matched_claim_hears_a_rotation_without_a_token() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let workspace = fleet.workspace();
        let id = uuid::Uuid::new_v4();
        workspace
            .enrol_biometric(
                id,
                "this device",
                "vault",
                &forge_primitives::biometric::BiometricBlob::encode(b"wrapped").blob,
            )
            .expect("the enrol lands");
        let state = Arc::new(TransportState::for_workspace(&workspace));
        let (to_server, fed, driven) = a_driven_connection(&state);

        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Home,
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the subscribe goes");
        assert!(
            until_frame(&fed, |message| matches!(message, ServerMessage::Snapshot { .. })).await,
            "the home snapshot crossed",
        );
        to_server.send(claim_frame(&id.to_string(), "sso")).expect("the claim goes");
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }

        fleet.emit(SessionUpdate::VaultRotated { refresh_token: "next".to_owned() });
        // **The payload too**: the frame's own token is the one emitted, not
        // merely a rotation of some kind.
        let seen = until_frame(&fed, |message| {
            matches!(
                message,
                ServerMessage::Update { update, .. }
                    if matches!(&**update, SessionUpdate::VaultRotated { refresh_token } if refresh_token == "next")
            )
        })
        .await;
        assert!(seen, "a matched claim hears the next rotation carrying its token");
        drop(to_server);
        let _ = driven.await;
    }

    /// **A matched claim that lands with a token is handed it now.** The
    /// catch-up branch is what makes a claim into an unlocked session a
    /// device that does not wait for the next rotation; a claim with no token
    /// is the sibling test.
    #[tokio::test]
    async fn a_matched_claim_is_handed_the_token_the_session_holds() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let workspace = fleet.workspace();
        let id = uuid::Uuid::new_v4();
        workspace
            .enrol_biometric(
                id,
                "this device",
                "vault",
                &forge_primitives::biometric::BiometricBlob::encode(b"wrapped").blob,
            )
            .expect("the enrol lands");
        // The session as an unlocked vault leaves it, holding a token.
        let config = forge_tools::vault::VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(
            forge_tools::vault::session::test_session(&config, None, "claim-token")
                .expect("a session"),
        );
        forge_tools::vault::session::test_install_unlocked(
            &session,
            forge_tools::vault::crypto::Unlocked {
                user_key: forge_tools::vault::crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        workspace.test_install_vault_session(session);
        let state = Arc::new(TransportState::for_workspace(&workspace));
        let (to_server, fed, driven) = a_driven_connection(&state);

        to_server.send(claim_frame(&id.to_string(), "vault")).expect("the claim goes");
        let seen = until_frame(&fed, |message| {
            matches!(
                message,
                ServerMessage::Update { update, .. }
                    if matches!(&**update, SessionUpdate::VaultRotated { refresh_token } if refresh_token == "test-refresh")
            )
        })
        .await;
        assert!(seen, "a matched claim into an unlocked session is handed the token");
        drop(to_server);
        let _ = driven.await;
    }

    /// Where a frame the test is looking for crossed, in the order the sink
    /// was handed it.
    fn written_frame(frames: &[Message], wanted: impl Fn(&ServerMessage) -> bool) -> Option<usize> {
        frames.iter().position(|frame| match frame {
            Message::Text(text) => {
                serde_json::from_str::<ServerMessage>(text).is_ok_and(|message| wanted(&message))
            }
            _ => false,
        })
    }

    fn is_pong(message: &ServerMessage) -> bool {
        matches!(message, ServerMessage::Pong)
    }

    fn is_ping(frame: &Message) -> bool {
        matches!(frame, Message::Ping(_))
    }

    /// **A write in flight stops nothing else on the connection.** The whole
    /// point of the split: while the writer is stuck mid-frame, an inbound
    /// command is read and executed, and its reply is queued behind the frame
    /// already being written - in that order when the peer reads again.
    #[tokio::test]
    async fn an_inbound_command_is_served_while_a_write_is_in_flight() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let progress = Arc::new(Progress::new());
        let (to_server, inbound) = mpsc::unbounded_channel();
        let (held, first_flush) = oneshot::channel();
        let gate = Gate::default();
        let fed = Arc::new(Mutex::new(Vec::new()));
        let mut socket = ClientSocket::new(
            Gated { inbound, fed: Arc::clone(&fed), gate: gate.clone(), held: Some(held) },
            false,
            Arc::clone(&progress),
        );
        let settings = crate::transport::settings_channel();
        let driven = tokio::spawn({
            let state = Arc::clone(&state);
            async move {
                let receiver = settings.subscribe();
                drive(
                    &mut socket,
                    &state,
                    attached_from(),
                    receiver,
                    None,
                    &mut ConnectionLife::new(mint_connection_id()),
                )
                .await
            }
        });

        // The usage record is the bulk frame: the writer is stuck on its
        // flush, and the gate is where it waits.
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Usage,
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the message goes");
        first_flush.await.expect("the subscribe's answer reached the socket");

        // A ping, then a showing. The ping is read first, so the pong is
        // queued before the showing lands; the showing is the observable
        // proof that the read half served inbound while the frame was in
        // flight.
        let seat = orchestrator();
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Ping).expect("the ping encodes").into(),
            ))
            .expect("the message goes");
        showing(&to_server, Some(seat.clone()));
        until(
            || progress.showing_seat().as_ref() == Some(&seat),
            "the read half served an inbound command while a write was in flight",
        )
        .await;
        assert_eq!(
            written_frame(&fed.lock().expect("the frame log"), is_pong),
            None,
            "the pong crossed while the frame in flight still held the socket",
        );

        // The gate opens, and the queue drains in the order it was built.
        gate.open();
        until(
            || written_frame(&fed.lock().expect("the frame log"), is_pong).is_some(),
            "the queued reply crossed once the frame did",
        )
        .await;
        {
            let frames = fed.lock().expect("the frame log");
            let snapshot = written_frame(frames.as_slice(), |message| {
                matches!(message, ServerMessage::Snapshot { subject: Subject::Usage, .. })
            })
            .expect("the subscribe's answer crossed first");
            let pong = written_frame(frames.as_slice(), is_pong).expect("the pong crossed");
            assert!(
                snapshot < pong,
                "the reply queued behind the frame in flight, and in that order on the wire",
            );
        }

        drop(to_server);
        let _ = driven.await;
    }

    /// Hold a seat's conversation lock on a blocking thread until the test
    /// releases it.
    ///
    /// **Not a guard in the test's own hand**: holding one across an await is
    /// clippy's `await_holding_lock`, and the whole point here is to await
    /// while the lock is held. The guard lives on a blocking task, and the
    /// test keeps only the release.
    async fn hold_conversation(
        state: &Arc<TransportState>,
        seat: &SessionSlot,
    ) -> (tokio::sync::oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
        let held = state.conversations.get(seat).expect("the seat is held");
        let (locked_tx, locked) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let holding = tokio::task::spawn_blocking(move || {
            let _guard = held.lock();
            let _ = locked_tx.send(());
            let _ = released.blocking_recv();
        });
        locked.await.expect("the conversation lock is held");
        (release, holding)
    }

    /// **A core read that waits must not stop the connection's liveness.**
    ///
    /// The page polls `ReadCallOutput` while a tool call is open, and its
    /// answer is a read that takes the seat's conversation lock before it can
    /// even find the file to tail. The handler joins that read on the
    /// connection loop, so a lock held anywhere behind it - the fold applying
    /// a burst, a backlogged blocking pool - stops the loop reading or writing
    /// anything. Measured 2026-12-09 on a loaded box: polls taken 20-26 s
    /// apart with no frame between them, while the desktop shell calls a link
    /// with no byte in 15 s quiet plus a 10 s unanswered probe dead, loses it,
    /// and drops the seat read the page was waiting on ("reading
    /// conversation"). The probe here is that deadline in small: a ping sent
    /// while the read waits is answered while it still waits.
    #[tokio::test]
    async fn a_ping_is_answered_while_a_call_output_read_waits() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(Vec::new(), 0, 0));
        // The lock the read's blocking task queues on, held for as long as the
        // connection is asked to prove it is still alive.
        let (release, holding) = hold_conversation(&state, &seat).await;

        let (to_server, fed, driven) = a_driven_connection(&state);
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Command {
                    command: Box::new(Command::ReadCallOutput {
                        key: seat.clone(),
                        call_id: "call-waiting".to_owned(),
                    }),
                    reply_to: None,
                })
                .expect("the command encodes")
                .into(),
            ))
            .expect("the command goes");
        // The page's poll cadence gives the loop a turn to take it.
        tokio::time::sleep(Duration::from_millis(100)).await;
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Ping).expect("the ping encodes").into(),
            ))
            .expect("the ping goes");

        // **The acceptance is the dispatch gap, not the absence of a reap**:
        // the pong crosses while the read is still in flight, which no wall
        // clock has to agree with - the lock stays held until the assertions
        // below pass, so the ping cannot have waited for the read. Live, the
        // same gap was 25.7 s of `command_dispatched` silence before the fix.
        until(
            || written_frame(&fed.lock().expect("the frame log"), is_pong).is_some(),
            "the ping was answered while the core read waited",
        )
        .await;
        // **And the read is still the one waiting**: no call-output answer
        // has crossed, so the pong was served while the core read was in
        // flight, not after it.
        assert!(
            written_frame(&fed.lock().expect("the frame log"), |message| {
                matches!(
                    message,
                    ServerMessage::Update { update, .. }
                        if matches!(&**update, SessionUpdate::CallOutput { .. })
                )
            })
            .is_none(),
            "the call-output answer crossed while its read was still locked",
        );

        let _ = release.send(());
        let _ = holding.await;
        drop(to_server);
        let _ = driven.await;
    }

    /// The control for the test above: the same command and the same ping,
    /// with the seat's lock free. The ping is answered while the command is
    /// in flight, so the wait is what the failing test measures - not the
    /// probe's own plumbing.
    #[tokio::test]
    async fn the_ping_probe_answers_while_an_unblocked_call_output_read_runs() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(Vec::new(), 0, 0));

        let (to_server, fed, driven) = a_driven_connection(&state);
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Command {
                    command: Box::new(Command::ReadCallOutput {
                        key: seat.clone(),
                        call_id: "call-waiting".to_owned(),
                    }),
                    reply_to: None,
                })
                .expect("the command encodes")
                .into(),
            ))
            .expect("the command goes");
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Ping).expect("the ping encodes").into(),
            ))
            .expect("the ping goes");

        until(
            || written_frame(&fed.lock().expect("the frame log"), is_pong).is_some(),
            "the ping was answered",
        )
        .await;

        drop(to_server);
        let _ = driven.await;
    }

    /// Drive a connection with one id-less read parked at the test hold, and
    /// prove the loop still answers a ping while the read waits.
    ///
    /// **The partition this pins is the handler's**: a family that awaits its
    /// read inline never reaches the task, so the hold never parks and the
    /// ping waits behind the read - the 25.7 s silence of row a40b8164
    /// through that family's door.
    async fn a_ping_crosses_while_this_read_waits(message: ClientMessage, what: &str) {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        state.conversations.insert(
            &orchestrator(),
            crate::transport::conversation::Conversation::new(Vec::new(), 0, 0),
        );
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_reads(Arc::clone(&hold));
        let (to_server, fed, driven) = a_driven_connection(&state);
        to_server
            .send(Message::Text(serde_json::to_string(&message).expect("the read encodes").into()))
            .expect("the read goes");
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .unwrap_or_else(|_| panic!("the {what} read never reached its task"));
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Ping).expect("the ping encodes").into(),
            ))
            .expect("the ping goes");
        until(
            || written_frame(&fed.lock().expect("the frame log"), is_pong).is_some(),
            &format!("the ping was answered while the {what} read waited"),
        )
        .await;
        hold.release.add_permits(1);
        drop(to_server);
        let _ = driven.await;
    }

    /// **A seat_range read runs off the loop**: the range is read from a task,
    /// so the connection keeps beating while it waits; an inline await would
    /// stall the loop and the ping would wait behind it.
    #[tokio::test]
    async fn a_ping_is_answered_while_a_seat_range_read_runs() {
        a_ping_crosses_while_this_read_waits(
            ClientMessage::SeatRange { slot: orchestrator(), epoch: None, from: 1, to: 2 },
            "seat_range",
        )
        .await;
    }

    /// **A document read runs off the loop**: a hand-off's document loading
    /// must not stop the connection's keepalive.
    #[tokio::test]
    async fn a_ping_is_answered_while_a_document_read_runs() {
        a_ping_crosses_while_this_read_waits(
            ClientMessage::DocumentRead {
                session: orchestrator(),
                path: "doc.md".to_owned(),
                reviewable: false,
            },
            "document_read",
        )
        .await;
    }

    /// **A commit scan runs off the loop**: git I/O over a whole tree must not
    /// stop the connection's keepalive.
    #[tokio::test]
    async fn a_ping_is_answered_while_a_commit_diff_read_runs() {
        a_ping_crosses_while_this_read_waits(
            ClientMessage::CommitDiff { session: orchestrator(), sha: "0bde6a8d2".to_owned() },
            "commit_diff",
        )
        .await;
    }

    /// **A file read runs off the loop**: a read out of the tree scope must
    /// not stop the connection's keepalive.
    #[tokio::test]
    async fn a_ping_is_answered_while_a_file_content_read_runs() {
        a_ping_crosses_while_this_read_waits(
            ClientMessage::FileContent {
                session: orchestrator(),
                path: "src/main.rs".to_owned(),
                sha: None,
            },
            "file_content",
        )
        .await;
    }

    /// **A page read runs off the loop**, closing the last family whose
    /// inline await could reintroduce the 25.7 s loop silence of row
    /// a40b8164 (the page-lock liveness test deferred as #3306).
    #[tokio::test]
    async fn a_ping_is_answered_while_a_more_page_read_runs() {
        a_ping_crosses_while_this_read_waits(
            ClientMessage::More { conversation: orchestrator(), before: None, turns: 20 },
            "more",
        )
        .await;
    }

    /// **An id-less answer keeps its ask's place on the wire while the loop
    /// stays free.** Two call-output polls are asked in order; the first
    /// waits on its seat's conversation lock, the second answers at once.
    /// The second must not overtake the first (the protocol's own walk pins
    /// answer order for asks that carry no reply id), and the peer's ping
    /// must still be answered while the first read waits - the loop is free
    /// even though the wire order is held.
    #[tokio::test]
    async fn id_less_answers_cross_in_ask_order_while_the_loop_stays_free() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let waiting_seat = orchestrator();
        let quick_seat = SessionSlot::orchestrator("TestOrg", "proj-unheld");
        state.conversations.insert(
            &waiting_seat,
            crate::transport::conversation::Conversation::new(Vec::new(), 0, 0),
        );
        let (release, holding) = hold_conversation(&state, &waiting_seat).await;

        let (to_server, fed, driven) = a_driven_connection(&state);
        let ask = |key: &SessionSlot, call_id: &str| {
            Message::Text(
                serde_json::to_string(&ClientMessage::Command {
                    command: Box::new(Command::ReadCallOutput {
                        key: key.clone(),
                        call_id: call_id.to_owned(),
                    }),
                    reply_to: None,
                })
                .expect("the command encodes")
                .into(),
            )
        };
        to_server.send(ask(&waiting_seat, "first")).expect("the first ask goes");
        to_server.send(ask(&quick_seat, "second")).expect("the second ask goes");
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Ping).expect("the ping encodes").into(),
            ))
            .expect("the ping goes");

        // The loop is free: the pong crosses while the first read waits.
        until(
            || written_frame(&fed.lock().expect("the frame log"), is_pong).is_some(),
            "the loop answered the ping while the first read waited",
        )
        .await;
        // And nothing of the second ask crossed ahead of the first.
        assert!(
            written_frame(&fed.lock().expect("the frame log"), |message| {
                matches!(message, ServerMessage::Update { .. })
            })
            .is_none(),
            "an answer overtook the ask before it",
        );

        let _ = release.send(());
        until(
            || {
                fed.lock()
                    .expect("the frame log")
                    .iter()
                    .filter(|frame| written_call_output(frame).is_some())
                    .count()
                    == 2
            },
            "both asks were answered once the first read returned",
        )
        .await;
        let (first, second) = {
            let frames = fed.lock().expect("the frame log");
            let first = written_frame(frames.as_slice(), |message| {
                matches!(written_call_output_message(message), Some(key) if key == &waiting_seat)
            })
            .expect("the first ask was answered");
            let second = written_frame(frames.as_slice(), |message| {
                matches!(written_call_output_message(message), Some(key) if key == &quick_seat)
            })
            .expect("the second ask was answered");
            (first, second)
        };
        assert!(first < second, "the wire order is the ask order");

        let _ = holding.await;
        drop(to_server);
        let _ = driven.await;
    }

    /// **A stale read answer cannot claim the read installed after it.** The
    /// client can release a subject while its read's task has already
    /// answered, leaving that answer in the lane; the next subscribe installs
    /// its own reading. The stale answer must be dropped on the generation it
    /// does not name: not written as the released subject's snapshot, and not
    /// by taking the live reading, whose subscriber would then never be
    /// answered ("reading conversation").
    #[tokio::test]
    async fn a_stale_read_answer_does_not_claim_the_next_read() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        state.conversations.insert(
            &orchestrator(),
            crate::transport::conversation::Conversation::new(Vec::new(), 0, 0),
        );
        let page_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_page(&orchestrator(), Arc::clone(&page_hold));

        let ((to_server, fed, driven), replies) = a_driven_connection_with_answers(&state);
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Session(orchestrator()),
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the subscribe goes");
        tokio::time::timeout(Duration::from_secs(10), page_hold.entered.notified())
            .await
            .expect("the read is in flight at its page hold");

        // **The shape a released read leaves behind**: an answer minted for a
        // reading that is no longer installed, arriving now - **and for the
        // SAME seat as the live read**, which only the generation tells
        // apart; a test that sent another subject would pass under a
        // subject-only guard.
        replies
            .send(Answer::Read(Box::new(ReadAnswer {
                generation: u64::MAX,
                subject: Subject::Session(orchestrator()),
                seat: Some(orchestrator()),
                peer: attached_from(),
                open_at: Instant::now(),
                queue_ms: 0.0,
                prelude_ms: 0.0,
                queued_ms: 0.0,
                hold_ms: 0.0,
                outcome: Ok((serde_json::json!({}), OpenTimings::default())),
            })))
            .expect("the stale answer goes");
        // **A fence on the answer lane, not a sleep**: an id-less read asked
        // after the stale answer crosses the same channel, so its answer
        // arriving proves the stale one was already received and ruled on.
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Command {
                    command: Box::new(Command::ReadCallOutput {
                        key: SessionSlot::orchestrator("TestOrg", "proj-unheld"),
                        call_id: "fence".to_owned(),
                    }),
                    reply_to: None,
                })
                .expect("the fence encodes")
                .into(),
            ))
            .expect("the fence goes");
        let fenced = until_frame(&fed, |message| {
            matches!(
                message,
                ServerMessage::Update { update, .. }
                    if matches!(&**update, SessionUpdate::CallOutput { .. })
            )
        })
        .await;
        assert!(fenced, "the answer lane drained past the fence");
        assert!(
            written_frame(&fed.lock().expect("the frame log"), |message| {
                matches!(
                    message,
                    ServerMessage::Snapshot { subject: Subject::Session(slot), .. }
                        if slot == &orchestrator()
                )
            })
            .is_none(),
            "a stale answer wrote the live read's record",
        );

        // **And the live read is untouched**: releasing it answers its own
        // subscribe.
        page_hold.release.add_permits(1);
        let answered = until_frame(&fed, |message| {
            matches!(
                message,
                ServerMessage::Snapshot { subject: Subject::Session(slot), .. }
                    if slot == &orchestrator()
            )
        })
        .await;
        assert!(answered, "the stale answer aborted the read installed after it");

        drop(to_server);
        let _ = driven.await;
    }

    /// **A subscribe read past its bound is refused and the queue drains.**
    /// The subscribe lane has the id-less lane's bound: a read that never
    /// returns answers its own refusal, and the subscribes that queued behind
    /// it are served rather than held for the connection's life.
    #[tokio::test(start_paused = true)]
    async fn a_subscribe_past_its_bound_is_refused_and_the_queue_drains() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        state.conversations.insert(
            &orchestrator(),
            crate::transport::conversation::Conversation::new(Vec::new(), 0, 0),
        );
        let page_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_page(&orchestrator(), Arc::clone(&page_hold));

        let (to_server, fed, driven) = a_driven_connection(&state);
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Session(orchestrator()),
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the subscribe goes");
        tokio::time::timeout(Duration::from_secs(10), page_hold.entered.notified())
            .await
            .expect("the read is in flight at its page hold");
        // An ask queued behind the read waits its turn; the refusal below is
        // what frees it.
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Home,
                    answering: false,
                    review: false,
                })
                .expect("the queued subscribe encodes")
                .into(),
            ))
            .expect("the queued subscribe goes");
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }

        advance_and_settle(READ_BOUND + Duration::from_secs(1)).await;
        until(
            || {
                let frames = fed.lock().expect("the frame log");
                let (mut refused, mut served) = (false, false);
                for frame in frames.iter() {
                    let Message::Text(text) = frame else { continue };
                    let Ok(message) = serde_json::from_str::<ServerMessage>(text) else {
                        continue;
                    };
                    refused |= matches!(
                        &message,
                        ServerMessage::Error { what, seat: Some(slot), .. }
                            if what == "subscribe" && slot == &orchestrator()
                    );
                    served |=
                        matches!(&message, ServerMessage::Snapshot { subject: Subject::Home, .. });
                }
                refused && served
            },
            "the bounded read was refused and the queued ask served",
        )
        .await;

        // **The refusal is the bound's own sentence**, not another cause's.
        let refusal_why = {
            let frames = fed.lock().expect("the frame log");
            frames.iter().find_map(|frame| {
                let Message::Text(text) = frame else { return None };
                let message = serde_json::from_str::<ServerMessage>(text).ok()?;
                match message {
                    ServerMessage::Error { what, why, seat: Some(slot), .. }
                        if what == "subscribe" && slot == orchestrator() =>
                    {
                        Some(why)
                    }
                    _ => None,
                }
            })
        };
        assert!(
            refusal_why.as_deref().is_some_and(|why| why.contains("did not finish")),
            "the bound's refusal names its own cause: {refusal_why:?}",
        );
        // **A refused subscribe gives its seat's hold back**, or a view of a
        // seat whose read never answered keeps the watch scanning for a
        // connection that no longer wants it.
        assert_eq!(
            fleet.workspace().held_seat_count(&orchestrator()),
            0,
            "a refused subscribe gives its hold back",
        );

        drop(to_server);
        let _ = driven.await;
    }

    /// **A client that buries one read under more subscribes than the
    /// transport holds ends its own connection**, rather than growing the
    /// queue without bound behind a read that may never return.
    #[tokio::test]
    async fn a_subscribe_queue_past_its_cap_ends_the_connection() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        state.conversations.insert(
            &orchestrator(),
            crate::transport::conversation::Conversation::new(Vec::new(), 0, 0),
        );
        let page_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_page(&orchestrator(), Arc::clone(&page_hold));

        let subscribe = |what: Subject| {
            Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what,
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            )
        };
        let (to_server, _fed, driven) = a_driven_connection(&state);
        // The seat's read parks, so everything Home asks next queues.
        to_server.send(subscribe(Subject::Session(orchestrator()))).expect("the seat goes");
        tokio::time::timeout(Duration::from_secs(10), page_hold.entered.notified())
            .await
            .expect("the seat read is in flight at its page hold");
        for _ in 0..MAX_WAITING_SUBSCRIBES {
            to_server.send(subscribe(Subject::Home)).expect("the queued subscribe goes");
        }
        // **The ask past the cap is the one that ends it**; the send may lose
        // the race with the teardown, so its result is not the assertion.
        let _ = to_server.send(subscribe(Subject::Home));

        let outcome = tokio::time::timeout(Duration::from_secs(10), driven)
            .await
            .expect("the connection ended at the cap")
            .expect("the connection task finished");
        let error = outcome.expect_err("the cap ends the connection rather than queueing");
        assert!(
            error.to_string().contains("more subscribes are queued"),
            "the ending names the queue bound: {error}",
        );
        page_hold.release.add_permits(1);
    }

    /// **One release withdraws one queued ask, not every one for the
    /// subject.** Two asks for Home queued behind another seat's read are two
    /// wants; releasing Home once gives one back and the client's other asks
    /// stay owed.
    #[tokio::test]
    async fn one_release_withdraws_one_queued_ask() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        state.conversations.insert(
            &orchestrator(),
            crate::transport::conversation::Conversation::new(Vec::new(), 0, 0),
        );
        let page_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_page(&orchestrator(), Arc::clone(&page_hold));

        let (to_server, fed, driven) = a_driven_connection(&state);
        let subscribe = |what: Subject| {
            Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what,
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            )
        };
        let pongs = || {
            let frames = fed.lock().expect("the frame log");
            frames
                .iter()
                .filter(|frame| {
                    matches!(
                        frame,
                        Message::Text(text)
                            if serde_json::from_str::<ServerMessage>(text)
                                .is_ok_and(|message| is_pong(&message))
                    )
                })
                .count()
        };
        let ping = || {
            Message::Text(
                serde_json::to_string(&ClientMessage::Ping).expect("the ping encodes").into(),
            )
        };
        // The seat's read parks, so everything Home asks next is queued.
        to_server.send(subscribe(Subject::Session(orchestrator()))).expect("the seat goes");
        tokio::time::timeout(Duration::from_secs(10), page_hold.entered.notified())
            .await
            .expect("the seat read is in flight at its page hold");
        to_server.send(subscribe(Subject::Home)).expect("the first home ask goes");
        to_server.send(subscribe(Subject::Home)).expect("the second home ask goes");
        // **A fence, not a pause**: a ping is answered in message order, so
        // its pong proves both Home asks were queued before the release.
        let fenced = pongs();
        to_server.send(ping()).expect("the fence goes");
        until(|| pongs() > fenced, "both home asks were queued").await;
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Unsubscribe { what: Subject::Home })
                    .expect("the release encodes")
                    .into(),
            ))
            .expect("the release goes");
        // The release gets the same fence, so it is taken before the seat's
        // read is let go.
        let fenced = pongs();
        to_server.send(ping()).expect("the fence goes");
        until(|| pongs() > fenced, "the release was taken").await;

        // **The kept ask is served once the seat's read frees the lane.**
        page_hold.release.add_permits(1);
        until(
            || {
                let frames = fed.lock().expect("the frame log");
                let mut released = 0usize;
                let mut served = false;
                for frame in frames.iter() {
                    let Message::Text(text) = frame else { continue };
                    let Ok(message) = serde_json::from_str::<ServerMessage>(text) else {
                        continue;
                    };
                    match message {
                        ServerMessage::Error { what, seat, .. }
                            if what == "subscribe" && seat.is_none() =>
                        {
                            released += 1;
                        }
                        ServerMessage::Snapshot { subject: Subject::Home, .. } => served = true,
                        _ => {}
                    }
                }
                released <= 1 && served
            },
            "the kept home ask was served, and only the released one was withdrawn",
        )
        .await;
        let released = {
            let frames = fed.lock().expect("the frame log");
            frames
                .iter()
                .filter(|frame| {
                    matches!(
                        frame,
                        Message::Text(text)
                            if serde_json::from_str::<ServerMessage>(text).is_ok_and(|message| {
                                matches!(
                                    message,
                                    ServerMessage::Error { ref what, seat: None, .. }
                                        if what == "subscribe"
                                )
                            })
                    )
                })
                .count()
        };
        assert_eq!(released, 1, "one release answered exactly one queued ask");

        // **The withdrawn ask is the OLDEST matching one**, so its refusal
        // keeps its place in the lane and crosses before the ask that was
        // kept is served; withdrawing the last match would swap the two.
        let (refusal_at, snapshot_at) = {
            let frames = fed.lock().expect("the frame log");
            let (mut refusal_at, mut snapshot_at) = (None, None);
            for (at, frame) in frames.iter().enumerate() {
                let Message::Text(text) = frame else { continue };
                let Ok(message) = serde_json::from_str::<ServerMessage>(text) else {
                    continue;
                };
                match message {
                    ServerMessage::Error { what, seat: None, .. } if what == "subscribe" => {
                        refusal_at.get_or_insert(at);
                    }
                    ServerMessage::Snapshot { subject: Subject::Home, .. } => {
                        snapshot_at.get_or_insert(at);
                    }
                    _ => {}
                }
            }
            (refusal_at, snapshot_at)
        };
        assert!(
            matches!(
                (refusal_at, snapshot_at),
                (Some(refusal), Some(snapshot)) if refusal < snapshot
            ),
            "the oldest queued ask was withdrawn before the kept ask was served: \
             refusal {refusal_at:?}, snapshot {snapshot_at:?}",
        );

        drop(to_server);
        let _ = driven.await;
    }

    /// **A release takes a completed subscription before a queued ask**: the
    /// completed watch is the older want, so one unsubscribe gives it back and
    /// the queued ask - a want the client still holds - is served.
    #[tokio::test]
    async fn a_release_takes_the_completed_subscription_before_a_queued_ask() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        state.conversations.insert(
            &orchestrator(),
            crate::transport::conversation::Conversation::new(Vec::new(), 0, 0),
        );
        let page_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_page(&orchestrator(), Arc::clone(&page_hold));

        let (to_server, fed, driven) = a_driven_connection(&state);
        let subscribe = |what: Subject| {
            Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what,
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            )
        };
        let home_snapshots = || {
            let frames = fed.lock().expect("the frame log");
            frames
                .iter()
                .filter(|frame| {
                    matches!(
                        frame,
                        Message::Text(text)
                            if serde_json::from_str::<ServerMessage>(text).is_ok_and(|message| {
                                matches!(
                                    message,
                                    ServerMessage::Snapshot { subject: Subject::Home, .. }
                                )
                            })
                    )
                })
                .count()
        };
        let released_subscribes = || {
            let frames = fed.lock().expect("the frame log");
            frames
                .iter()
                .filter(|frame| {
                    matches!(
                        frame,
                        Message::Text(text)
                            if serde_json::from_str::<ServerMessage>(text).is_ok_and(|message| {
                                matches!(
                                    message,
                                    ServerMessage::Error { ref what, seat: None, .. }
                                        if what == "subscribe"
                                )
                            })
                    )
                })
                .count()
        };
        // The first Home subscribe completes, so its watch is a completed
        // want when the release comes.
        to_server.send(subscribe(Subject::Home)).expect("the first home ask goes");
        until(|| home_snapshots() >= 1, "the first home ask was served").await;
        // The seat's read parks, so the next Home ask queues behind it.
        to_server.send(subscribe(Subject::Session(orchestrator()))).expect("the seat goes");
        tokio::time::timeout(Duration::from_secs(10), page_hold.entered.notified())
            .await
            .expect("the seat read is in flight at its page hold");
        to_server.send(subscribe(Subject::Home)).expect("the second home ask goes");
        // **A fence, not a pause**: a ping is answered in message order, so
        // its pong proves the second ask was queued before the release.
        let pongs = || {
            let frames = fed.lock().expect("the frame log");
            frames
                .iter()
                .filter(|frame| {
                    matches!(
                        frame,
                        Message::Text(text)
                            if serde_json::from_str::<ServerMessage>(text)
                                .is_ok_and(|message| is_pong(&message))
                    )
                })
                .count()
        };
        let ping = || {
            Message::Text(
                serde_json::to_string(&ClientMessage::Ping).expect("the ping encodes").into(),
            )
        };
        let fenced = pongs();
        to_server.send(ping()).expect("the fence goes");
        until(|| pongs() > fenced, "the second home ask was queued").await;
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Unsubscribe { what: Subject::Home })
                    .expect("the release encodes")
                    .into(),
            ))
            .expect("the release goes");
        // The release gets the same fence, so it is taken before the seat's
        // read is let go.
        let fenced = pongs();
        to_server.send(ping()).expect("the fence goes");
        until(|| pongs() > fenced, "the release was taken").await;
        // **The kept ask is served once the seat's read frees the lane.**
        page_hold.release.add_permits(1);
        until(|| home_snapshots() >= 2, "the kept home ask was served").await;
        assert_eq!(
            released_subscribes(),
            0,
            "the release took the completed subscription, not the queued ask",
        );

        drop(to_server);
        let _ = driven.await;
    }

    /// **A read past its bound answers unfinished**, so the numbers behind it
    /// are not held for the connection's life.
    #[tokio::test(start_paused = true)]
    async fn a_read_past_its_bound_answers_unfinished() {
        let (reply, mut answers) = mpsc::unbounded_channel();
        let mut reads = Reads {
            who: Caller { id: 0, peer: attached_from() },
            one: None,
            waiting: std::collections::VecDeque::new(),
            reply,
            last_ask: 0,
            last_read: 0,
            in_flight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            tasks: Vec::new(),
        };
        let seat = orchestrator();
        let refused = seat.clone();
        let seen = Arc::new(std::sync::Mutex::new(None));
        let recorder = Arc::clone(&seen);
        reads.serve(
            0,
            Some(seat),
            "more",
            move |why| {
                *recorder.lock().expect("the cause recorder") = Some(why);
                more_unanswered(why, &refused)
            },
            std::future::pending::<ServerMessage>(),
        );
        // **The task arms its timer on its first poll**, so the clock moves
        // after it has run, or the advance lands on a deadline that does not
        // exist yet.
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        advance_and_settle(READ_BOUND + Duration::from_secs(1)).await;
        let answer = tokio::time::timeout(Duration::from_secs(5), answers.recv())
            .await
            .expect("the bounded read answered")
            .expect("an answer");
        let Answer::Ordered { seq, message } = answer else {
            panic!("an ordered answer");
        };
        assert_eq!(seq, 0);
        assert!(
            matches!(*message, ServerMessage::Error { ref what, .. } if what == "more"),
            "the answer is the ask's own refusal",
        );
        assert!(
            matches!(*seen.lock().expect("the cause recorder"), Some(ReadUnanswered::Unfinished)),
            "a bound answers its family with Unfinished, never Busy",
        );
    }

    /// **A connection past its in-flight share is answered, not queued**: the
    /// refusal rides the ask's number, so the wire order still holds.
    #[tokio::test(start_paused = true)]
    async fn a_read_past_the_in_flight_cap_is_refused() {
        let (written, _guard) = catch_records();
        let (reply, mut answers) = mpsc::unbounded_channel();
        let mut reads = Reads {
            who: Caller { id: 0, peer: attached_from() },
            one: None,
            waiting: std::collections::VecDeque::new(),
            reply,
            last_ask: 0,
            last_read: 0,
            in_flight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            tasks: Vec::new(),
        };
        let seat = orchestrator();
        let cap = u64::try_from(MAX_IN_FLIGHT_READS).expect("the cap fits in u64");
        for seq in 0..cap {
            reads.serve(
                seq,
                Some(seat.clone()),
                "more",
                |_| ServerMessage::Pong,
                std::future::pending::<ServerMessage>(),
            );
        }
        let refused = seat.clone();
        let seen = Arc::new(std::sync::Mutex::new(None));
        let recorder = Arc::clone(&seen);
        reads.serve(
            cap,
            Some(seat),
            "more",
            move |why| {
                *recorder.lock().expect("the cause recorder") = Some(why);
                more_unanswered(why, &refused)
            },
            std::future::pending::<ServerMessage>(),
        );

        let answer = tokio::time::timeout(Duration::from_secs(1), answers.recv())
            .await
            .expect("the capped ask is answered now")
            .expect("an answer");
        let Answer::Ordered { seq, message } = answer else {
            panic!("an ordered answer");
        };
        assert_eq!(seq, cap, "the refusal rides the ask's own number");
        assert!(
            matches!(
                *message,
                ServerMessage::Error { what: ref family, seat: Some(ref seat), .. }
                    if family == "more" && seat == &orchestrator()
            ),
            "the cap refusal is the ask's family, naming its seat",
        );
        assert!(
            matches!(*seen.lock().expect("the cause recorder"), Some(ReadUnanswered::Busy)),
            "a read the cap never started answers Busy, never Unfinished",
        );
        // **A read that never started leaves no start line.** Only reads in
        // flight are attributable from the log, so a refused ask cannot be
        // read as one of them.
        let caught = String::from_utf8(written.lock().expect("not poisoned").clone())
            .expect("the capture holds utf-8");
        assert_eq!(
            caught.lines().filter(|line| line.contains("\"record_read_started\"")).count(),
            usize::try_from(cap).expect("the cap fits in usize"),
            "only the reads that started wrote a line; the refusal wrote none: {caught}",
        );
    }

    /// **A read that leaves the loop names itself**: family, seat, this
    /// connection's id and its peer, at a level the shipped filter keeps, so a
    /// parked read is attributable while it is parked rather than
    /// reconstructed from archives (row 9ac4cf0c).
    #[tokio::test]
    async fn a_serve_start_names_its_family_seat_and_connection() {
        let (written, _guard) = catch_records();
        let (reply, _answers) = mpsc::unbounded_channel();
        let mut reads = Reads {
            who: Caller { id: 77, peer: "127.0.0.1:4567".parse().expect("an address") },
            one: None,
            waiting: std::collections::VecDeque::new(),
            reply,
            last_ask: 0,
            last_read: 0,
            in_flight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            tasks: Vec::new(),
        };
        reads.serve(
            0,
            Some(orchestrator()),
            "more",
            |_| ServerMessage::Pong,
            std::future::pending::<ServerMessage>(),
        );
        let line = record(&written, "record_read_started");
        assert_eq!(line["level"], "DEBUG", "a read starting is not forge's health: {line}");
        assert_eq!(line["family"], "more", "{line}");
        assert_eq!(line["slot"], "TestOrg/proj/orchestrator", "{line}");
        assert_eq!(
            line["client"].as_u64(),
            Some(77),
            "the connection id is this connection's: {line}",
        );
        assert_eq!(line["peer"], "127.0.0.1:4567", "the peer is this connection's: {line}");
    }

    /// **Each family's refusal states the cause it was answered with**: the
    /// two causes read differently in a family's own words, a commit scan's
    /// refusal is its own failed layer, and a range refusal claims nothing
    /// for the epoch it asked about - the family's `error` would reset a
    /// healthy stream over a transient condition.
    #[test]
    fn every_family_states_the_cause_it_was_answered_with() {
        let seat = orchestrator();
        let why_of = |message: ServerMessage| match message {
            ServerMessage::Error { why, .. } => why,
            other => panic!("an error frame, got {other:?}"),
        };
        let busy = why_of(more_unanswered(ReadUnanswered::Busy, &seat));
        let unfinished = why_of(more_unanswered(ReadUnanswered::Unfinished, &seat));
        assert!(busy.contains("too many reads"), "{busy}");
        assert!(unfinished.contains("did not finish"), "{unfinished}");
        assert_ne!(busy, unfinished, "the two causes read differently");

        let document_busy = why_of(document_read_unanswered(ReadUnanswered::Busy, &seat));
        let document_unfinished =
            why_of(document_read_unanswered(ReadUnanswered::Unfinished, &seat));
        assert!(document_busy.contains("too many reads"), "{document_busy}");
        assert!(document_unfinished.contains("did not finish"), "{document_unfinished}");
        assert_ne!(document_busy, document_unfinished, "the document's causes read apart");

        let file_why = |message: ServerMessage| match message {
            ServerMessage::FileContent { content: FileContentWire::Failed { why }, .. } => why,
            other => panic!("a failed file content frame, got {other:?}"),
        };
        let file_busy =
            file_why(file_content_unanswered(ReadUnanswered::Busy, &seat, "a.rs", None));
        let file_unfinished =
            file_why(file_content_unanswered(ReadUnanswered::Unfinished, &seat, "a.rs", None));
        assert!(file_busy.contains("too many reads"), "{file_busy}");
        assert!(file_unfinished.contains("did not finish"), "{file_unfinished}");
        assert_ne!(file_busy, file_unfinished, "the file's causes read apart");

        let scan = commit_diff_unanswered("0bde6a8d2");
        let ServerMessage::CommitDiff { sha, files, truncated } = scan else {
            panic!("a commit scan refusal is the scan's own frame");
        };
        assert_eq!(sha, "0bde6a8d2", "the refusal names the sha it was asked for");
        assert!(
            matches!(files, forge_primitives::git_diff::LayerState::ScanFailed),
            "a scan that could not run answers its own failed layer",
        );
        assert!(!truncated, "nothing was read, so nothing was withheld");

        let epoch = Some(forge_primitives::SessionId::from("5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45"));
        let range = seat_range_unanswered(&seat, epoch.as_ref());
        let ServerMessage::SeatFrames { slot, epoch: answered, frames } = range else {
            panic!("a range refusal is an empty stretch, never the family's error");
        };
        assert_eq!(slot, seat, "the refusal names the seat it was asked for");
        assert_eq!(answered, epoch, "and the epoch the client asked about");
        assert!(frames.is_empty(), "nothing is claimed delivered for the range");
    }

    /// **The order queue releases strictly by ask number**, whatever order
    /// the tasks answer in, and holds a later answer until the missing one
    /// lands.
    #[test]
    fn ordered_answers_release_in_ask_order() {
        let frame = |n: u64| ServerMessage::Error {
            what: n.to_string(),
            why: String::new(),
            seat: None,
            dispatch_id: None,
        };
        let mut ordered = OrderedAnswers::default();
        assert!(ordered.push(2, frame(2)).is_ok(), "a held answer fits");
        assert!(ordered.push(1, frame(1)).is_ok(), "a held answer fits");
        assert!(ordered.take_ready().is_none(), "answers waited for the missing ask");
        assert!(ordered.push(0, frame(0)).is_ok(), "the front is taken");
        for n in 0..3_u64 {
            let Some(ServerMessage::Error { what, .. }) = ordered.take_ready() else {
                panic!("the next answer in ask order");
            };
            assert_eq!(what, n.to_string(), "ask {n} crossed where it was asked");
        }
        assert!(ordered.take_ready().is_none(), "nothing answers out of turn");
    }

    /// **A read whose task dies still answers its number, in its own ask's
    /// words, and the answer behind it is released** - one dead read cannot
    /// strand the wire order.
    #[tokio::test]
    async fn a_panicking_read_answers_so_the_order_cannot_stall() {
        let (reply, mut answers) = mpsc::unbounded_channel();
        let mut reads = Reads {
            who: Caller { id: 0, peer: attached_from() },
            one: None,
            waiting: std::collections::VecDeque::new(),
            reply,
            last_ask: 0,
            last_read: 0,
            in_flight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            tasks: Vec::new(),
        };
        let seat = orchestrator();
        let refused = seat.clone();
        let seen = Arc::new(std::sync::Mutex::new(None));
        let recorder = Arc::clone(&seen);
        let dead = reads.next_ask();
        reads.serve(
            dead,
            Some(seat.clone()),
            "more",
            move |why| {
                *recorder.lock().expect("the cause recorder") = Some(why);
                more_unanswered(why, &refused)
            },
            async { panic!("the read died") },
        );
        // **A live successor behind the dead number**, which is the case the
        // queue must not stall: both answers are fed to one order queue.
        let next = reads.next_ask();
        reads.serve(next, Some(seat), "more", |_| ServerMessage::Pong, async {
            ServerMessage::Pong
        });

        let mut ordered = OrderedAnswers::default();
        for _ in 0..2 {
            let answer = tokio::time::timeout(Duration::from_secs(5), answers.recv())
                .await
                .expect("both reads answered")
                .expect("an answer");
            let Answer::Ordered { seq, message } = answer else {
                panic!("an ordered answer");
            };
            assert!(ordered.push(seq, *message).is_ok(), "both answers are held");
        }
        let Some(ServerMessage::Error { what, why, seat: refused, .. }) = ordered.take_ready()
        else {
            panic!("the dead read's own refusal crossed first");
        };
        assert_eq!(what, "more", "the answer is in the ask's own words");
        assert!(why.contains("did not finish"), "{why}");
        assert_eq!(refused, Some(orchestrator()), "and it names the ask's seat");
        assert!(
            matches!(*seen.lock().expect("the cause recorder"), Some(ReadUnanswered::Unfinished)),
            "a panicking read answers its family with Unfinished",
        );
        let Some(ServerMessage::Pong) = ordered.take_ready() else {
            panic!("the successor behind the dead read was released");
        };
    }

    /// **A completed read gives its in-flight slot back**, so a long-lived
    /// connection is never refused after its first 64 reads.
    #[tokio::test]
    async fn a_completed_read_frees_its_in_flight_slot() {
        let (reply, mut answers) = mpsc::unbounded_channel();
        let mut reads = Reads {
            who: Caller { id: 0, peer: attached_from() },
            one: None,
            waiting: std::collections::VecDeque::new(),
            reply,
            last_ask: 0,
            last_read: 0,
            in_flight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            tasks: Vec::new(),
        };
        let seat = orchestrator();
        let cap = u64::try_from(MAX_IN_FLIGHT_READS).expect("the cap fits in u64");
        for seq in 0..cap {
            reads.serve(
                seq,
                Some(seat.clone()),
                "more",
                |_| ServerMessage::Error {
                    what: "busy".to_owned(),
                    why: String::new(),
                    seat: None,
                    dispatch_id: None,
                },
                async { ServerMessage::Pong },
            );
        }
        for _ in 0..cap {
            let answer = tokio::time::timeout(Duration::from_secs(5), answers.recv())
                .await
                .expect("every started read answered")
                .expect("an answer");
            let Answer::Ordered { message, .. } = answer else { panic!("an ordered answer") };
            assert!(matches!(*message, ServerMessage::Pong), "the read itself answered");
        }
        // **The counter is given back when the task ends**, which may trail
        // its answer by a drop: let the runtime finish those drops.
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        reads.serve(
            cap,
            Some(seat),
            "more",
            |_| ServerMessage::Error {
                what: "busy".to_owned(),
                why: String::new(),
                seat: None,
                dispatch_id: None,
            },
            async { ServerMessage::Pong },
        );
        let answer = tokio::time::timeout(Duration::from_secs(5), answers.recv())
            .await
            .expect("a completed read admitted the next one")
            .expect("an answer");
        let Answer::Ordered { seq, message } = answer else { panic!("an ordered answer") };
        assert_eq!(seq, cap);
        assert!(
            matches!(*message, ServerMessage::Pong),
            "the slot a finished read held is given back",
        );
    }

    /// **A connection's end aborts the id-less reads it left running**: a
    /// pending read's task ends with the `Reads` it belonged to, rather than
    /// holding its state and its slot for an answer nobody can receive.
    #[tokio::test]
    async fn ending_a_connection_aborts_its_id_less_reads() {
        let (reply, _answers) = mpsc::unbounded_channel();
        let in_flight = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut reads = Reads {
            who: Caller { id: 0, peer: attached_from() },
            one: None,
            waiting: std::collections::VecDeque::new(),
            reply,
            last_ask: 0,
            last_read: 0,
            in_flight: Arc::clone(&in_flight),
            tasks: Vec::new(),
        };
        reads.serve(
            0,
            Some(orchestrator()),
            "more",
            |_| ServerMessage::Pong,
            std::future::pending::<ServerMessage>(),
        );
        // **Let the task start and park at its bound**, which is the state a
        // connection actually ends with: a read that was running, not one
        // whose future never got its first poll.
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            in_flight.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "precondition: the read is in flight",
        );
        drop(reads);
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            in_flight.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "the ended connection's read was aborted, not left running",
        );
    }

    /// **The number the order is waiting for is taken even at the bound** -
    /// it is the answer that drains everything behind it.
    #[test]
    fn the_order_queue_accepts_its_front_at_the_bound() {
        let mut ordered = OrderedAnswers::default();
        let bound = u64::try_from(MAX_ORDERED_ANSWERS).expect("the bound fits in u64");
        for seq in 1..=bound {
            assert!(
                ordered.push(seq, ServerMessage::Pong).is_ok(),
                "a later answer is held under the bound",
            );
        }
        assert!(ordered.take_ready().is_none(), "the front is still missing");
        assert!(
            matches!(ordered.push(bound + 1, ServerMessage::Pong), Err(OrderedBound::Count)),
            "a later answer is refused by the count bound while the queue is full",
        );
        assert!(
            ordered.push(0, ServerMessage::Pong).is_ok(),
            "the front answer is taken at the bound, where it drains the queue",
        );
        for expected in 0..=bound {
            assert!(ordered.take_ready().is_some(), "answer {expected} drains in order");
        }
        assert!(ordered.take_ready().is_none(), "nothing answers out of turn");
    }

    /// **The queue is bounded in bytes as well as count**: every answer held
    /// behind the front is measured, so one past the budget is refused rather
    /// than parking half a gigabyte of pages behind a missing number.
    #[test]
    fn the_order_queue_refuses_a_later_answer_past_its_byte_budget() {
        let mut ordered = OrderedAnswers { byte_cap: 8 * 1024, ..OrderedAnswers::default() };
        assert!(
            ordered.push(1, ServerMessage::Pong).is_ok(),
            "a small held answer fits the budget",
        );
        let big = ServerMessage::Error {
            what: "x".repeat(9 * 1024),
            why: String::new(),
            seat: None,
            dispatch_id: None,
        };
        assert!(
            matches!(ordered.push(2, big), Err(OrderedBound::Bytes)),
            "an answer past the byte budget is refused while the front is missing",
        );
        // **The front is taken at any bound**: it is the answer that drains.
        assert!(ordered.push(0, ServerMessage::Pong).is_ok(), "the front is accepted");
        for expected in 0..=1 {
            assert!(ordered.take_ready().is_some(), "answer {expected} drains in order");
        }
        assert!(ordered.take_ready().is_none(), "nothing answers out of turn");
    }

    /// **Each bound's refusal names itself**: a byte-budget ending reported as
    /// the count bound would send a reader after answers never held.
    #[test]
    fn each_order_bound_names_itself() {
        let count = bound_sentence(OrderedBound::Count);
        let bytes = bound_sentence(OrderedBound::Bytes);
        assert!(count.contains(&MAX_ORDERED_ANSWERS.to_string()), "{count}");
        assert!(bytes.contains(&MAX_ORDERED_BYTES.to_string()), "{bytes}");
        assert_ne!(count, bytes, "the two bounds read apart");
    }

    /// **An update that lands while a subject's first read is in flight is
    /// marked**: the read has no base yet, so only the reading set carries the
    /// move into a patch after the answer. Without the reading walk the mark
    /// is dropped and the field stays stale until the next update.
    #[tokio::test]
    async fn an_update_during_a_first_read_is_marked_for_its_patch() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        let mut watching = Watching::default();
        // The first read is in flight: the subject is being read and has no
        // base to diff against yet.
        watching.reading.insert(Subject::Session(seat.clone()));
        assert!(watching.streams.is_empty(), "a first read has no base");
        mark_patches(
            &state.surface,
            &mut watching,
            &SessionUpdate::ReviewActivityNotice {
                key: seat.clone(),
                branch: "main".to_owned(),
                waiting: 1,
                message: "a review moved".to_owned(),
            },
            Instant::now(),
        );
        assert!(
            watching.dirty.contains(&Subject::Session(seat)),
            "an in-flight read's moved slice is marked for its patch",
        );
    }

    /// The seat a logged frame answers a call-output read for.
    fn written_call_output_message(message: &ServerMessage) -> Option<&SessionSlot> {
        match message {
            ServerMessage::Update { update, .. } => match &**update {
                SessionUpdate::CallOutput { key, .. } => Some(key),
                _ => None,
            },
            _ => None,
        }
    }

    /// The same, off a raw frame, for counting the answers the sink holds.
    fn written_call_output(frame: &Message) -> Option<ServerMessage> {
        match frame {
            Message::Text(text) => serde_json::from_str::<ServerMessage>(text)
                .ok()
                .filter(|message| written_call_output_message(message).is_some()),
            _ => None,
        }
    }

    /// **A ping behind a stalled frame is not reaped, and its deadline starts
    /// when the writer reports it written.** The beat keeps running on the
    /// read half while the write is in flight, so the ping is queued with
    /// the frame still holding the socket; a deadline taken at the queue
    /// would have cut a live peer before the frame ever landed.
    ///
    /// **The heartbeat is scaled** so the early-deadline window fits under
    /// the write bound: the gate opens after the queue's deadline would have
    /// passed and before the writer's own bound.
    #[tokio::test(start_paused = true)]
    async fn a_ping_behind_a_stalled_frame_is_stamped_only_when_written() {
        let every = Duration::from_secs(1);
        let dead = Duration::from_secs(4);
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state =
            Arc::new(TransportState::for_workspace(&fleet.workspace()).with_heartbeat(Heartbeat {
                every,
                dead,
                wedge: WRITE_BOUND * 10,
            }));
        let (to_server, inbound) = mpsc::unbounded_channel();
        let (held, first_flush) = oneshot::channel();
        let gate = Gate::default();
        let fed = Arc::new(Mutex::new(Vec::new()));
        let mut socket = ClientSocket::new(
            Gated { inbound, fed: Arc::clone(&fed), gate: gate.clone(), held: Some(held) },
            false,
            Arc::new(Progress::new()),
        );
        let settings = crate::transport::settings_channel();
        let driven = tokio::spawn({
            let state = Arc::clone(&state);
            async move {
                let receiver = settings.subscribe();
                drive(
                    &mut socket,
                    &state,
                    attached_from(),
                    receiver,
                    None,
                    &mut ConnectionLife::new(mint_connection_id()),
                )
                .await
            }
        });

        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Usage,
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the message goes");
        first_flush.await.expect("the subscribe's answer reached the socket");

        // One beat while the write is stuck: the ping is queued behind it.
        advance_and_settle(every).await;
        assert_eq!(
            fed.lock().expect("the frame log").iter().filter(|frame| is_ping(frame)).count(),
            0,
            "the ping waits in the queue while the frame in flight holds the socket",
        );

        // **Past the deadline a queue-time stamp would have armed**, with the
        // frame still in flight: the connection must still be up.
        advance_and_settle(dead + every).await;
        assert!(!driven.is_finished(), "a ping queued behind a stalled frame reaped its peer");

        // The peer reads again: the frame, then the ping, land.
        gate.open();
        until(
            || fed.lock().expect("the frame log").iter().any(is_ping),
            "the queued ping crossed once the frame did",
        )
        .await;

        // The stamp is the ping's write: inside its bound here.
        advance_and_settle(Duration::from_secs(3)).await;
        assert!(!driven.is_finished(), "a ping on the wire is owed its whole bound");

        // And with no answer it is reaped eventually, on the wire's clock.
        advance_and_settle(dead + every).await;
        let ended = tokio::time::timeout(WRITE_BOUND * 2, driven)
            .await
            .expect("the unanswered ping was reaped eventually")
            .expect("the connection task joins");
        assert!(
            ended
                .expect_err("a peer that never answered must not end cleanly")
                .downcast_ref::<PeerVanished>()
                .is_some(),
            "the ending names the unanswered ping",
        );
    }

    /// **A peer that answers the ping while the read half is held in a
    /// handler is not reaped.** The Pong and the writer's completion can both
    /// be ready on the pass that returns from the handler, and the biased
    /// select reads the Pong first; a stamp taken then would arm a deadline
    /// over an answer and end a live streaming client a bound later, with a
    /// record that says it never answered.
    #[tokio::test(start_paused = true)]
    async fn a_pong_that_lands_before_the_completion_is_not_stamped_over() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let host = Arc::new(StalledDetach::default());
        // The refusal's own detach must answer, or the read half stays in it.
        host.detach_answers.store(true, Ordering::Relaxed);
        fleet.workspace().install_browser_host(
            Arc::clone(&host) as Arc<dyn forge_workspace::browser::BrowserHost>
        );
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let (to_server, inbound) = mpsc::unbounded_channel();
        let (held, first_flush) = oneshot::channel();
        let gate = Gate::default();
        let fed = Arc::new(Mutex::new(Vec::new()));
        let mut socket = ClientSocket::new(
            Gated { inbound, fed: Arc::clone(&fed), gate: gate.clone(), held: Some(held) },
            false,
            Arc::new(Progress::new()),
        );
        let settings = crate::transport::settings_channel();
        let driven = tokio::spawn({
            let state = Arc::clone(&state);
            async move {
                let receiver = settings.subscribe();
                drive(
                    &mut socket,
                    &state,
                    attached_from(),
                    receiver,
                    None,
                    &mut ConnectionLife::new(mint_connection_id()),
                )
                .await
            }
        });

        // A subscribe whose answer is the frame in flight.
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Usage,
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the message goes");
        first_flush.await.expect("the subscribe's answer reached the socket");

        // The beat queues a ping behind that frame.
        advance_and_settle(HEARTBEAT_EVERY).await;

        // The read half parks in an attach: the await the race needs. A
        // branch never fires while another is being driven.
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::BrowserView {
                    seat: orchestrator(),
                    tab: None,
                    reply_to: None,
                })
                .expect("the view encodes")
                .into(),
            ))
            .expect("the message goes");
        until(|| host.attach_entered.load(Ordering::Relaxed), "the attach parked").await;

        // The peer reads again while the handler is still parked: the frame
        // and then the ping land, and the peer answers the ping. Both the
        // answer and the completion are waiting when the handler returns.
        gate.open();
        until(
            || fed.lock().expect("the frame log").iter().any(is_ping),
            "the queued ping crossed once the frame did",
        )
        .await;
        to_server
            .send(Message::Pong(tokio_tungstenite::tungstenite::Bytes::new()))
            .expect("the pong goes");
        host.released.notify_one();
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }

        // **Past the bound a stamp would have armed.** A ping the peer
        // answered owes nothing, so the connection is still up.
        advance_and_settle(HEARTBEAT_DEAD).await;
        assert!(!driven.is_finished(), "an answered ping was stamped and reaped a live client");

        drop(to_server);
        let _ = driven.await;
    }

    /// **A writer's failure ends the read half and releases what it held.**
    /// The error surfaces through the read half's own stream, and the hold it
    /// took goes back with the guard that owns it - a hold leaked here would
    /// keep a seat's watch scanning for a connection that is gone.
    #[tokio::test(start_paused = true)]
    async fn a_writer_failure_ends_the_read_half_and_releases_its_holds() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let slot = orchestrator();
        let (to_server, peer_in) = mpsc::unbounded_channel();
        let (writing, stuck) = oneshot::channel();
        let mut socket = ClientSocket::new(
            StoppedReading { inbound: peer_in, writing: Some(writing) },
            false,
            Arc::new(Progress::new()),
        );
        let settings = crate::transport::settings_channel();
        let driven = tokio::spawn({
            let state = Arc::clone(&state);
            async move {
                let receiver = settings.subscribe();
                drive(
                    &mut socket,
                    &state,
                    attached_from(),
                    receiver,
                    None,
                    &mut ConnectionLife::new(mint_connection_id()),
                )
                .await
            }
        });

        subscribed(&to_server, &slot);
        stuck.await.expect("the seat's snapshot reached the socket");
        assert_eq!(
            fleet.workspace().held_seat_count(&slot),
            1,
            "the subscribe took the seat's hold"
        );

        let ended = tokio::time::timeout(WRITE_BOUND * 2, driven)
            .await
            .expect("the writer's failure ends the read half")
            .expect("the connection task joins")
            .expect_err("a failed write must not end cleanly");
        assert!(
            ended.downcast_ref::<WriteStalled>().is_some(),
            "the read half ends on the writer's own error: {ended:?}",
        );
        assert_eq!(
            fleet.workspace().held_seat_count(&slot),
            0,
            "the hold went back with the read half",
        );
    }

    /// Every record a site writes, captured on this test's own thread.
    ///
    /// **A guard rather than `test_support::logged`, which runs a closure to
    /// completion on the caller's thread.** A connection is a task on this
    /// current-thread runtime, so the thread-local subscriber applies for as
    /// long as the guard is held across the awaits.
    fn catch_records() -> (Arc<Mutex<Vec<u8>>>, tracing::subscriber::DefaultGuard) {
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().expect("the sink is not poisoned").extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let written = Arc::new(Mutex::new(Vec::<u8>::new()));
        let sink = Arc::clone(&written);
        let subscriber = tracing_subscriber::fmt()
            .json()
            .flatten_event(true)
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(move || Sink(Arc::clone(&sink)))
            .with_ansi(false)
            .finish();
        (written, tracing::subscriber::set_default(subscriber))
    }

    /// The one record an event name wrote, as parsed JSON.
    fn record(written: &Arc<Mutex<Vec<u8>>>, event_name: &str) -> serde_json::Value {
        let caught = String::from_utf8(written.lock().expect("not poisoned").clone())
            .expect("the capture holds utf-8");
        let line = caught
            .lines()
            .find(|line| line.contains(&format!("\"{event_name}\"")))
            .unwrap_or_else(|| panic!("no `{event_name}` record was written; caught: {caught}"));
        serde_json::from_str(line).expect("the record is JSON")
    }

    /// Every record an event name wrote, in the order they were written.
    fn records(written: &Arc<Mutex<Vec<u8>>>, event_name: &str) -> Vec<serde_json::Value> {
        let caught = String::from_utf8(written.lock().expect("not poisoned").clone())
            .expect("the capture holds utf-8");
        caught
            .lines()
            .filter(|line| line.contains(&format!("\"{event_name}\"")))
            .map(|line| serde_json::from_str(line).expect("the record is JSON"))
            .collect()
    }

    /// Drive one connection from `greet` to its end, with the origin it dials.
    fn greeted(
        state: Arc<TransportState>,
        peer: std::net::SocketAddr,
        origin: Option<&'static str>,
    ) -> (mpsc::UnboundedSender<Message>, tokio::task::JoinHandle<()>) {
        let (to_server, inbound) = mpsc::unbounded_channel();
        let (outbound, _from_server) = mpsc::unbounded_channel();
        let driven = tokio::spawn(async move {
            greet(Peer { inbound, outbound }, state, peer, false, origin.map(str::to_owned)).await;
        });
        (to_server, driven)
    }

    /// **A stalled write's record names the seat and the peer.** The
    /// remote-open diagnosis placed an 11-20 s open on the snapshot's socket
    /// write and nothing else: `connection_write_stalled` named only an
    /// internal client id, so a stall could not be tied to the seat on screen
    /// or to the address that dialed. This is that tie - the record a reader
    /// asks the client-side log about.
    #[tokio::test(start_paused = true)]
    async fn a_stalled_write_names_the_seat_and_the_peer() {
        let (written, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state =
            Arc::new(TransportState::for_workspace(&fleet.workspace()).with_heartbeat(Heartbeat {
                every: WRITE_BOUND * 5,
                dead: WRITE_BOUND * 10,
                wedge: WRITE_BOUND * 10,
            }));
        let peer = attached_from();
        let slot = orchestrator();
        let (to_server, inbound) = mpsc::unbounded_channel();
        let progress = Arc::new(Progress::new());
        let settings = crate::transport::settings_channel();
        let driven = tokio::spawn({
            let state = Arc::clone(&state);
            let progress = Arc::clone(&progress);
            async move {
                let mut socket = ClientSocket::new(
                    StoppedReading { inbound, writing: None },
                    false,
                    Arc::clone(&progress),
                );
                let receiver = settings.subscribe();
                supervise(
                    &mut socket,
                    &state,
                    peer,
                    mint_connection_id(),
                    receiver,
                    None,
                    &progress,
                )
                .await
            }
        });

        showing(&to_server, Some(slot.clone()));
        until(|| progress.showing_seat().as_ref() == Some(&slot), "the showing reached the record")
            .await;

        // The snapshot answering the subscribe is the frame whose write
        // never completes.
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Usage,
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the message goes");

        let outcome = tokio::time::timeout(WRITE_BOUND * 2, driven)
            .await
            .expect("the connection ends at the write bound rather than never")
            .expect("the connection task joins");
        let error = outcome.expect_err("a peer that stopped reading must not end cleanly");
        assert!(
            error.downcast_ref::<WriteStalled>().is_some(),
            "the connection ends on the write bound rather than on another error: {error:?}",
        );

        let line = record(&written, "connection_write_stalled");
        assert_eq!(line["level"], "DEBUG", "a stalled write is information: {line}");
        assert_eq!(line["slot"], slot.display(), "the record names the seat on screen: {line}");
        assert_eq!(line["peer"], peer.to_string(), "the record names the client: {line}");
    }

    /// **An ending names the seat and the peer too.** A connection that ends
    /// on an error is read beside the wedged and stalled records, and it
    /// carried neither: the same read that places a stall has to know which
    /// page stopped and where it dialed in from. This peer vanishes - it stops
    /// answering the keepalive - which is the ordinary error ending.
    #[tokio::test(start_paused = true)]
    async fn an_ending_names_the_seat_and_the_peer() {
        let (written, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state =
            Arc::new(TransportState::for_workspace(&fleet.workspace()).with_heartbeat(Heartbeat {
                every: Duration::from_millis(10),
                dead: Duration::from_millis(100),
                wedge: WRITE_BOUND * 10,
            }));
        let peer = attached_from();
        let slot = orchestrator();
        let (to_server, inbound) = mpsc::unbounded_channel();
        let (outbound, _from_server) = mpsc::unbounded_channel();
        // The greeting path rather than the supervisor alone: the ending is
        // recorded after the supervisor returns, so only the real entry point
        // sees it.
        let driven = tokio::spawn({
            let state = Arc::clone(&state);
            async move {
                greet(Peer { inbound, outbound }, state, peer, false, None).await;
            }
        });

        showing(&to_server, Some(slot.clone()));

        tokio::time::timeout(WRITE_BOUND * 2, driven)
            .await
            .expect("the connection ends when its peer stops answering, not never")
            .expect("the connection task joins");

        let line = record(&written, "connection_ended");
        assert_eq!(line["level"], "DEBUG", "a session's own work is information: {line}");
        assert_eq!(line["slot"], slot.display(), "the record names the seat on screen: {line}");
        assert_eq!(line["peer"], peer.to_string(), "the record names the client: {line}");
        assert!(
            line["error"].as_str().is_some_and(|error| error.contains("keepalive")),
            "the record says why the connection ended: {line}",
        );

        // **One connection, one id.** The attach mints it and hands it to the
        // supervisor; a second mint inside that handoff would leave the attach
        // record naming a connection none of the later records name, and no
        // other assertion here would notice.
        let attached = record(&written, "connection_attached");
        let reaped = record(&written, "connection_reaped");
        assert!(
            reaped["client"].as_u64().is_some(),
            "the reaped record names a connection at all: {reaped}",
        );
        assert_eq!(
            attached["client"], reaped["client"],
            "the reaped record names the connection the attach named: {attached} beside {reaped}",
        );
        assert_eq!(
            reaped["client"], line["client"],
            "the ended record names the connection the reap named: {reaped} beside {line}",
        );
    }

    /// **An ending with nothing shown names no seat.** The slot is a display
    /// string or `<none>`, never an empty one, so a reader does not have to
    /// tell "no seat" from a seat whose name is empty.
    #[tokio::test(start_paused = true)]
    async fn an_ending_without_a_showing_names_no_seat() {
        let (written, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state =
            Arc::new(TransportState::for_workspace(&fleet.workspace()).with_heartbeat(Heartbeat {
                every: Duration::from_millis(10),
                dead: Duration::from_millis(100),
                wedge: WRITE_BOUND * 10,
            }));
        let peer = "127.0.0.1:7".parse().expect("a test address");
        // The sender stays alive so the keepalive reaps the peer; a closed
        // stream would be a clean close and write no ending at all.
        let (to_server, driven) = greeted(Arc::clone(&state), peer, None);

        tokio::time::timeout(WRITE_BOUND * 2, driven)
            .await
            .expect("the connection ends when its peer stops answering, not never")
            .expect("the connection task joins");
        drop(to_server);

        let line = record(&written, "connection_ended");
        assert_eq!(
            line["slot"], "<none>",
            "an ending with nothing on screen names no seat: {line}",
        );
    }

    /// **An attach names the client**, so a slow or stalled connection says
    /// which client-side log to ask for: the shell's own perf log lives on the
    /// host that dialed, the web page's is forge's `forge-perf-web.log`, and a
    /// native client has neither. This pins the shell and native branches of
    /// the kind mapping; the web branch is `origin.rs`'s own unit test.
    #[tokio::test(start_paused = true)]
    async fn an_attach_names_the_clients_origin_and_kind() {
        let (written, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state =
            Arc::new(TransportState::for_workspace(&fleet.workspace()).with_heartbeat(Heartbeat {
                every: Duration::from_millis(10),
                dead: Duration::from_millis(100),
                wedge: WRITE_BOUND * 10,
            }));
        let shell_peer: std::net::SocketAddr = "127.0.0.1:5".parse().expect("a test address");
        let native_peer: std::net::SocketAddr = "127.0.0.1:6".parse().expect("a test address");
        let (shell_out, shell) = greeted(Arc::clone(&state), shell_peer, Some(SHELL_ORIGIN));
        let (native_out, native) = greeted(Arc::clone(&state), native_peer, None);

        until(
            || records(&written, "connection_attached").len() == 2,
            "both attaches reached the record",
        )
        .await;
        drop(shell_out);
        drop(native_out);
        tokio::time::timeout(WRITE_BOUND * 2, shell)
            .await
            .expect("the shell's connection ends when its peer goes")
            .expect("the shell's connection task joins");
        tokio::time::timeout(WRITE_BOUND * 2, native)
            .await
            .expect("the native connection ends when its peer goes")
            .expect("the native connection task joins");

        let lines = records(&written, "connection_attached");
        let shell_line = lines
            .iter()
            .find(|line| line["peer"] == shell_peer.to_string())
            .unwrap_or_else(|| panic!("no attach names the shell's peer: {lines:?}"));
        assert_eq!(shell_line["level"], "DEBUG", "an attach is information: {shell_line}");
        assert_eq!(shell_line["origin"], SHELL_ORIGIN, "the record names the origin: {shell_line}");
        assert_eq!(
            shell_line["client_kind"], "shell",
            "the record names the client-side log to ask for: {shell_line}",
        );
        assert!(
            shell_line["client"].as_u64().is_some(),
            "the record names the connection: {shell_line}",
        );

        let native_line = lines
            .iter()
            .find(|line| line["peer"] == native_peer.to_string())
            .unwrap_or_else(|| panic!("no attach names the native peer: {lines:?}"));
        assert_eq!(
            native_line["origin"], "<none>",
            "a client with no origin names no origin: {native_line}",
        );
        assert_eq!(
            native_line["client_kind"], "native",
            "a client with no origin has no page log: {native_line}",
        );
    }

    /// A peer that stopped reading, with a witness for its own drop: the
    /// socket half the writer owns, which a stopped writer must let go.
    struct StuckWithDrop {
        inbound: mpsc::UnboundedReceiver<Message>,
        dropped: Arc<std::sync::atomic::AtomicBool>,
        writing: Option<oneshot::Sender<()>>,
    }

    impl futures_util::Stream for StuckWithDrop {
        type Item = Result<Message, axum::Error>;
        fn poll_next(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            self.inbound.poll_recv(cx).map(|said| said.map(Ok))
        }
    }

    impl Drop for StuckWithDrop {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::Relaxed);
        }
    }

    impl futures_util::Sink<Message> for StuckWithDrop {
        type Error = axum::Error;

        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn start_send(self: std::pin::Pin<&mut Self>, _item: Message) -> Result<(), Self::Error> {
            Ok(())
        }
        fn poll_flush(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            if let Some(writing) = self.writing.take() {
                let _ = writing.send(());
            }
            std::task::Poll::Pending
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// A sink that panics inside the writer task: forge's own bug, which the
    /// read half must report as one rather than as the peer leaving.
    struct Panics {
        inbound: mpsc::UnboundedReceiver<Message>,
    }

    impl futures_util::Stream for Panics {
        type Item = Result<Message, axum::Error>;
        fn poll_next(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            self.inbound.poll_recv(cx).map(|said| said.map(Ok))
        }
    }

    impl futures_util::Sink<Message> for Panics {
        type Error = axum::Error;
        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn start_send(self: std::pin::Pin<&mut Self>, _item: Message) -> Result<(), Self::Error> {
            panic!("the writer sunk a frame")
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// **A writer that died without a record is an error, not a clean
    /// close.** A panic drops the writer's `done` sender, and the read half
    /// must say so: a forge bug reported as the client leaving is invisible.
    #[tokio::test]
    async fn a_writer_that_panics_ends_the_read_half_as_an_error() {
        let (_from_test, inbound) = mpsc::unbounded_channel();
        let mut socket = ClientSocket::new(Panics { inbound }, false, Arc::new(Progress::new()));
        socket.write(Message::Text("a frame".into()));

        let seen = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("the read half ends rather than waiting on a dead writer");
        let error = seen
            .expect("the stream yields the writer's ending")
            .expect_err("a panicked writer is not a clean close");
        assert!(
            error.downcast_ref::<WriterLost>().is_some(),
            "the ending names the missing record: {error:?}",
        );
    }

    /// **A panicked writer is recorded against the connection that lost it.**
    /// The writer knows neither the connection's number nor the peer, so the
    /// record is the supervisor's; without it a panic leaves no line a reader
    /// can act on. This also pins `stop`'s wait: a stop that aborts without
    /// awaiting never sees the panic.
    #[tokio::test]
    async fn a_panicked_writer_is_recorded_with_the_connection_that_lost_it() {
        let (written, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let peer = attached_from();
        let (to_server, inbound) = mpsc::unbounded_channel();
        let progress = Arc::new(Progress::new());
        let settings = crate::transport::settings_channel();
        let driven = tokio::spawn({
            let state = Arc::clone(&state);
            let progress = Arc::clone(&progress);
            async move {
                let receiver = settings.subscribe();
                let mut socket =
                    ClientSocket::new(Panics { inbound }, false, Arc::clone(&progress));
                supervise(
                    &mut socket,
                    &state,
                    peer,
                    mint_connection_id(),
                    receiver,
                    None,
                    &progress,
                )
                .await
            }
        });

        // The pong is the first write, and the sink panics on it.
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Ping).expect("the ping encodes").into(),
            ))
            .expect("the message goes");

        let ended = tokio::time::timeout(WRITE_BOUND * 2, driven)
            .await
            .expect("a panicked writer ends the connection")
            .expect("the connection task joins")
            .expect_err("a panicked writer must not end cleanly");
        assert!(
            ended.downcast_ref::<WriterLost>().is_some(),
            "the ending names the missing record: {ended:?}",
        );

        let line = record(&written, "connection_writer_lost");
        assert_eq!(line["level"], "WARN", "a writer panic is forge's own problem: {line}");
        assert_eq!(line["peer"], peer.to_string(), "the record names the peer: {line}");
        assert!(line["client"].as_u64().is_some(), "the record names the connection: {line}");
    }

    /// **A connection's end aborts its writer; it does not leave it
    /// detached writing to nobody.** The sink's drop is the witness, and the
    /// clock is never advanced: a writer left detached would only die on its
    /// own bound, long after the connection it belonged to is gone.
    #[tokio::test(start_paused = true)]
    async fn a_stopped_writer_is_aborted_and_lets_its_socket_half_go() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let (to_server, inbound) = mpsc::unbounded_channel();
        let (writing, stuck) = oneshot::channel();
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let progress = Arc::new(Progress::new());
        let settings = crate::transport::settings_channel();
        let driven = tokio::spawn({
            let state = Arc::clone(&state);
            let dropped = Arc::clone(&dropped);
            let progress = Arc::clone(&progress);
            async move {
                let receiver = settings.subscribe();
                let mut socket = ClientSocket::new(
                    StuckWithDrop { inbound, dropped, writing: Some(writing) },
                    false,
                    Arc::clone(&progress),
                );
                supervise(
                    &mut socket,
                    &state,
                    attached_from(),
                    mint_connection_id(),
                    receiver,
                    None,
                    &progress,
                )
                .await
            }
        });

        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Usage,
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the message goes");
        stuck.await.expect("the writer reached the flush it cannot complete");

        // The read half ends and the writer goes with it, with no clock
        // advance: only an aborted writer drops the half it owns.
        drop(to_server);
        until(|| driven.is_finished(), "the connection ended").await;
        assert!(
            dropped.load(Ordering::Relaxed),
            "the writer was left detached with its socket half",
        );
    }

    /// A sink whose feed takes 35 s and whose flush takes another 35 s: each
    /// half finishes inside a bound and together they outlast one, so only a
    /// shape that judges the pair together ends it.
    struct SlowBoth {
        fed: std::pin::Pin<Box<tokio::time::Sleep>>,
        flushed: std::pin::Pin<Box<tokio::time::Sleep>>,
    }

    impl futures_util::Sink<Message> for SlowBoth {
        type Error = axum::Error;
        fn poll_ready(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::future::Future::poll(self.fed.as_mut(), cx).map(|()| Ok(()))
        }
        fn start_send(self: std::pin::Pin<&mut Self>, _item: Message) -> Result<(), Self::Error> {
            Ok(())
        }
        fn poll_flush(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::future::Future::poll(self.flushed.as_mut(), cx).map(|()| Ok(()))
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// **One whole send is one bound.** The base wrapped `SinkExt::send` -
    /// the feed and its flush - in a single `write_within`; splitting them
    /// into two bounded entries would give a frame twice the bound, past the
    /// 65 s margin the browser's probe deadline is sized against. Each half
    /// finishes inside a bound here - the feed at 35 s, its flush another
    /// 35 s on - and together they do not: one bound ends it at 60 s, while
    /// two bounds would let the send complete at 70 s.
    #[tokio::test(start_paused = true)]
    async fn a_whole_send_is_bounded_once() {
        let writer = Writer::new(
            SlowBoth {
                fed: Box::pin(tokio::time::sleep(Duration::from_secs(35))),
                flushed: Box::pin(tokio::time::sleep(Duration::from_secs(70))),
            },
            Arc::new(Progress::new()),
        );
        let mut writer = writer;
        writer.enqueue(Write::Send(Message::Text("a frame".into()), None));

        let failure = tokio::time::timeout(WRITE_BOUND * 2, wait_for_writer(&mut writer))
            .await
            .expect("the send ends at its own bound rather than never")
            .expect("a send that outlasts one bound is not a clean end");
        assert!(
            failure.downcast_ref::<WriteStalled>().is_some(),
            "one whole send is judged on one bound: {failure:?}",
        );
    }

    /// **A take's frame is next, not last.** A frame already being written
    /// is not preempted; the control lane's frame is guaranteed to be the
    /// very next write after it, so it is not queued behind the bulk that
    /// arrived with it - which is the whole reason the lane exists, and what
    /// a take's phases waited out before it.
    ///
    /// The gated sink stands in for the slow peer: the first bulk frame is
    /// held inside its own write while everything else is queued, which is
    /// the state a big snapshot leaves a take's start in.
    #[tokio::test]
    async fn a_dictate_frame_is_written_at_the_next_frame_boundary_ahead_of_bulk() {
        let (_from_test, inbound) = mpsc::unbounded_channel();
        let fed = Arc::new(Mutex::new(Vec::new()));
        let gate = Gate::default();
        let (held_tx, held) = oneshot::channel();
        let writer = Writer::new(
            Gated { inbound, fed: Arc::clone(&fed), gate: gate.clone(), held: Some(held_tx) },
            Arc::new(Progress::new()),
        );
        let bulk = |n: usize| Message::Text(format!("bulk {n}").into());

        writer.enqueue(Write::Send(bulk(1), None));
        held.await.expect("the first bulk frame is mid-write");

        writer.enqueue(Write::Send(bulk(2), None));
        writer.enqueue_control(Write::Send(Message::Text("the take".into()), None));
        writer.enqueue(Write::Send(bulk(3), None));
        let (settled_tx, settled) = oneshot::channel();
        writer.enqueue(Write::Flush(Some(settled_tx)));

        gate.open();
        settled.await.expect("the queue drained");

        let fed = fed.lock().expect("the frame log");
        let said: Vec<String> =
            fed.iter().filter_map(|frame| frame.to_text().ok().map(str::to_owned)).collect();
        assert_eq!(
            said,
            ["bulk 1", "the take", "bulk 2", "bulk 3"],
            "the take's frame is the write after the one in flight, and bulk keeps its order",
        );
        assert_eq!(fed.len(), 4, "and nothing was dropped");
    }

    /// **The bound is the writer's, on both halves of a write.** A flush a
    /// stopped reader never completes is a peer that stopped reading
    /// mid-frame; a sink whose buffer is full is the same peer one step
    /// earlier. Either ends the writer at the bound, and its `done` is what
    /// the read half reads the reason from.
    #[tokio::test(start_paused = true)]
    async fn a_flush_that_never_completes_ends_the_writer_at_the_write_bound() {
        let (_from_test, inbound) = mpsc::unbounded_channel();
        let mut writer =
            Writer::new(StoppedReading { inbound, writing: None }, Arc::new(Progress::new()));
        writer.enqueue(Write::Feed(Message::Text("a frame".into())));
        writer.enqueue(Write::Flush(None));

        let failure = tokio::time::timeout(WRITE_BOUND * 2, wait_for_writer(&mut writer))
            .await
            .expect("the flush ends at the write bound rather than never")
            .expect("a flush that never completes is not a clean end");
        assert!(
            failure.downcast_ref::<WriteStalled>().is_some(),
            "the writer ends on the write bound rather than on a sink error: {failure:?}",
        );
    }

    /// The buffer full before any flush: the frame itself cannot be taken,
    /// and that is bounded too.
    #[tokio::test(start_paused = true)]
    async fn a_frame_the_sink_cannot_take_ends_the_writer_at_the_write_bound() {
        let ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut writer = Writer::new(HeldSink { ready }, Arc::new(Progress::new()));
        writer.enqueue(Write::Feed(Message::Text("a frame".into())));

        let failure = tokio::time::timeout(WRITE_BOUND * 2, wait_for_writer(&mut writer))
            .await
            .expect("the frame ends at the write bound rather than never")
            .expect("a frame the buffer cannot take is not a clean end");
        assert!(
            failure.downcast_ref::<WriteStalled>().is_some(),
            "the writer ends on the write bound rather than on a sink error: {failure:?}",
        );
    }

    /// The error a writer ended on, or `None` when its queue closed cleanly.
    async fn wait_for_writer(writer: &mut Writer) -> Option<anyhow::Error> {
        let mut done = writer.done.take().expect("the writer's own record");
        (&mut done).await.expect("the writer keeps its record")
    }

    /// **The greeting's write is bounded too.** It is the first frame every
    /// connection sends, and a peer that never reads it would otherwise hold
    /// the connection's task until TCP gives up.
    #[tokio::test(start_paused = true)]
    async fn a_greeting_that_cannot_be_written_ends_at_the_write_bound() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let (_keep, inbound) = mpsc::unbounded_channel();
        let peer = StoppedReading { inbound, writing: None };

        tokio::time::timeout(WRITE_BOUND * 2, greet(peer, state, attached_from(), false, None))
            .await
            .expect("the greeting ends at the write bound rather than never");
    }

    /// A frame for the write tests, whose encoded length is what the record
    /// has to carry.
    fn a_frame() -> ServerMessage {
        ServerMessage::Error {
            what: "frame".to_owned(),
            why: "a measured write".to_owned(),
            seat: None,
            dispatch_id: None,
        }
    }

    /// **The measurement starts after the frame exists (#2506).** The clock
    /// is handed the serialised frame, so a start read taken before - or
    /// around - the serialisation cannot be recorded: the fake sees the
    /// frame's own length, and the elapsed is its fixed second exactly.
    #[tokio::test]
    async fn the_write_is_timed_from_after_the_frame_is_serialised() {
        let bytes = serde_json::to_string(&a_frame()).expect("the frame encodes").len();
        let clock = FakeClock { starts: std::cell::RefCell::new(Vec::new()), base: Instant::now() };

        let mut socket = ClientSocket::new(NullSink, false, Arc::new(Progress::new()));
        let write = send_frame_timed(&mut socket, a_frame(), &clock).expect("the write lands");
        assert!(!write.waited, "nothing was ahead of this frame");
        assert_eq!(write.bytes, bytes, "the record carries the frame's own size");
        assert_eq!(write.write_ms, 1000.0, "the record's elapsed is the clock's, exactly");
        assert_eq!(
            clock.starts.borrow().as_slice(),
            &[bytes],
            "the clock is read once, with the serialised frame",
        );
    }

    /// **The write's record reports the bytes the socket was handed (#2560).**
    /// A frame over the threshold to a declaring connection crosses
    /// compressed, and the line that exists to make the win measurable must
    /// carry the compressed size; under the threshold the same connection
    /// still writes the text frame it always did.
    #[tokio::test]
    async fn a_compressed_write_reports_the_bytes_it_wrote() {
        let large = ServerMessage::Snapshot {
            subject: Subject::Home,
            version: StreamVersion(1),
            data: json!({ "padding": "x".repeat(100_000) }),
        };
        let text = serde_json::to_string(&large).expect("the frame encodes").len();
        let clock = FakeClock { starts: std::cell::RefCell::new(Vec::new()), base: Instant::now() };
        let mut socket = ClientSocket::new(NullSink, true, Arc::new(Progress::new()));

        let write = send_frame_timed(&mut socket, large, &clock).expect("the write lands");
        assert!(
            write.bytes < text / 4,
            "the record carries the compressed size, not the text's: {} of {text}",
            write.bytes,
        );
        assert_eq!(
            clock.starts.borrow().as_slice(),
            &[write.bytes],
            "the clock is handed the frame actually written",
        );

        let small = serde_json::to_string(&a_frame()).expect("the frame encodes").len();
        let write = send_frame_timed(&mut socket, a_frame(), &clock).expect("the write lands");
        assert_eq!(write.bytes, small, "a frame under the threshold stays the text frame it was");
    }

    /// **The threshold is exact** (#2560): a body of exactly the budget
    /// crosses compressed, and one byte under stays the text frame it was -
    /// the boundary a reader computes from this code is the boundary that
    /// runs.
    #[test]
    fn the_compression_threshold_is_exact() {
        let at_len = |len: usize| {
            let base = serde_json::to_string(&ServerMessage::Snapshot {
                subject: Subject::Home,
                version: StreamVersion(1),
                data: json!({ "pad": "" }),
            })
            .expect("the frame encodes")
            .len();
            let pad = "x".repeat(len - base);
            let text = serde_json::to_string(&ServerMessage::Snapshot {
                subject: Subject::Home,
                version: StreamVersion(1),
                data: json!({ "pad": pad }),
            })
            .expect("the frame encodes");
            assert_eq!(text.len(), len, "precondition: the frame is exactly {len} bytes");
            text
        };

        let under = at_len(COMPRESSED_MIN_BYTES - 1);
        assert!(
            matches!(frame_for_flag(true, &under), Message::Text(_)),
            "a byte under the threshold stayed not-text",
        );
        let at = at_len(COMPRESSED_MIN_BYTES);
        assert!(
            matches!(frame_for_flag(true, &at), Message::Binary(_)),
            "a frame at exactly the threshold crossed as text",
        );
    }

    /// **`waited` is not a constant (#2506).** A write handed over while
    /// another is still to complete says so; the false case is pinned beside
    /// it. The gate holds the first frame's flush, so the second write really
    /// is behind one in flight - which is what a slow peer looks like from
    /// the read half now that the write itself is the writer's.
    #[tokio::test]
    async fn a_write_handed_over_behind_another_says_it_waited() {
        let bytes = serde_json::to_string(&a_frame()).expect("the frame encodes").len();
        let clock = FakeClock { starts: std::cell::RefCell::new(Vec::new()), base: Instant::now() };
        let (_from_test, inbound) = mpsc::unbounded_channel();
        let (held, first_flush) = oneshot::channel();
        let gate = Gate::default();
        let mut socket = ClientSocket::new(
            Gated {
                inbound,
                fed: Arc::new(Mutex::new(Vec::new())),
                gate: gate.clone(),
                held: Some(held),
            },
            false,
            Arc::new(Progress::new()),
        );

        socket.send(Message::Text("{\"kind\":\"bulk\"}".into())).await.expect("the frame queues");
        first_flush.await.expect("the writer reached the flush it cannot complete");

        let write = send_frame_timed(&mut socket, a_frame(), &clock).expect("the write lands");
        assert!(write.waited, "a write handed over behind one in flight says so");
        assert_eq!(write.bytes, bytes, "the record carries the frame's own size");
        assert_eq!(write.write_ms, 1000.0, "the record's elapsed is the clock's, exactly");

        gate.open();
    }

    /// The oldest boundary a window names, as a walk below the floor starts
    /// from it - the oldest candidate the file may or may not carry (#2280).
    fn boundary_of(
        window: &crate::transport::conversation::Conversation,
    ) -> Option<forge_primitives::TranscriptAnchor> {
        super::boundary_candidates(window).into_iter().next()
    }

    /// **A hand-off raised with no client attached waits for one.** The
    /// transport's attached count no longer decides it: the ask parks, a
    /// connection that attaches later reads it from the seat's
    /// `pending_asks`, and the answer command releases the call.
    #[tokio::test]
    async fn a_hand_off_raised_with_no_client_waits_for_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        let root = dir.path().join("proj");
        std::fs::create_dir_all(root.join("docs")).expect("the project tree");
        std::fs::write(root.join("docs/readme.md"), b"# hi\n").expect("the document");

        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            heartbeat: Heartbeat::default(),
        };
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let handed = {
            let ws = fleet.workspace();
            let seat = seat.clone();
            tokio::spawn(async move { ws.hand_off_document(&seat, "docs/readme.md", false).await })
        };
        // The late connection: nothing was subscribed when the ask was
        // raised, so the seat's own record is what carries it.
        let id = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(id) = state.surface.pending_asks(&seat).iter().find_map(|ask| match ask
                {
                    forge_primitives::PendingAsk::DocumentHandOff(held) => Some(held.id),
                    _ => None,
                }) {
                    break id;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the ask parks with no client attached and reads from the seat");

        // **The record a late client actually reads carries the ask.** The
        // core verb above is not the delivery path; a client that attaches
        // after the raise reads the seat's snapshot, so the record's own
        // `pending_asks` is what has to hold it.
        let record =
            crate::transport::wire::encode_subject(&state, &Subject::Session(seat.clone()))
                .await
                .expect("the seat record encodes");
        assert!(
            record["pending_asks"]
                .as_array()
                .is_some_and(|asks| asks.iter().any(|ask| ask["kind"] == "document_hand_off"
                    && ask["request"]["id"] == id.to_string())),
            "the held hand-off is on the seat record a late client reads: {record}",
        );

        // The answer rides the command a client's approve sends, so the
        // dispatch guard and the registry are both on this path.
        state
            .surface
            .dispatch(forge_workspace::Command::AnswerDocumentHandOff {
                key: seat.clone(),
                id,
                answer: forge_primitives::document::DocumentHandOffEnding::Approve {
                    review_id: None,
                    note: None,
                },
            })
            .expect("the answer lands on the parked ask");
        handed.await.expect("the task joins").expect("and the park releases");

        // A later raise is not a refusal either: it parks and waits for the
        // next client.
        let again = {
            let ws = fleet.workspace();
            let seat = seat.clone();
            tokio::spawn(async move { ws.hand_off_document(&seat, "docs/readme.md", false).await })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if fleet
                    .workspace()
                    .pending_asks(&seat)
                    .iter()
                    .any(|ask| matches!(ask, forge_primitives::PendingAsk::DocumentHandOff(_)))
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the raise parks again with no client");
        again.abort();
        let _ = again.await;
    }

    /// Escalating from observing to answering opens a new stream - and what
    /// the old one had queued is handed back rather than dropped. The queue is
    /// not only about the subject just asked for: it can hold news about a
    /// seat this client is already watching, and dropping the receiver drops
    /// that news with no error anywhere.
    #[tokio::test]
    async fn escalating_hands_back_what_the_replaced_stream_had_queued() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            heartbeat: Heartbeat::default(),
        };

        // A client observing, with two updates queued and nobody reading them.
        let mut updates = Some((state.surface.subscribe_client(false), false));
        fleet.emit(SessionUpdate::CatalogLoaded);
        fleet.emit(SessionUpdate::CatalogLoaded);

        let handed_back = open_stream(&state, &mut updates, true);

        assert_eq!(
            handed_back.len(),
            2,
            "both updates the replaced stream was holding come back to be forwarded",
        );
        assert!(
            matches!(updates, Some((_, true))),
            "and the connection is on an answering stream now",
        );
    }

    /// **A frame queued across a stream replacement is bounded like every
    /// other one** (#2374): the subscribe-queue path is a fourth place a
    /// record crosses to a client, and without its cap the queued frame
    /// carries the record whole while the snapshot carries the marker.
    #[tokio::test]
    async fn a_queued_frame_reaches_the_client_capped() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            heartbeat: Heartbeat::default(),
        };
        let seat = forge_primitives::SessionSlot::orchestrator("TestOrg", "proj");
        let msg: forge_primitives::Message = serde_json::from_value(serde_json::json!({
            "type": "user",
            "uuid": "tool-result-1",
            "session_id": "s",
            "message": {"role": "user", "content": "the call"},
            "tool_use_result": {"payload": "x".repeat(100_000)},
        }))
        .expect("a user frame");
        let frame = SeatUpdate {
            seq: Some(9),
            epoch: 0,
            update: Arc::new(SessionUpdate::ChatAppended { key: seat.clone(), source: None, msg }),
        };

        let queued = forward_queued(&state, vec![frame], &[Subject::Session(seat)], 1, false);

        assert_eq!(queued.len(), 1, "the frame is forwarded to the seat's watcher");
        let SessionUpdate::ChatAppended {
            msg: forge_primitives::Message::User { tool_use_result, .. },
            ..
        } = &*queued[0].update
        else {
            panic!("the queued frame is the chat frame it was queued as")
        };
        let record = tool_use_result.as_ref().expect("the frame carries its record");
        assert_eq!(record["omitted"], true, "the queued record is bounded: {record}");
    }

    /// The role only goes up while a connection lives: a later observing
    /// subscribe leaves the answering stream in place rather than downgrading
    /// it, and hands nothing back.
    #[tokio::test]
    async fn a_later_observing_subscribe_does_not_downgrade_the_stream() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            heartbeat: Heartbeat::default(),
        };

        let mut updates = Some((state.surface.subscribe_client(true), true));
        fleet.emit(SessionUpdate::CatalogLoaded);

        let handed_back = open_stream(&state, &mut updates, false);

        assert!(handed_back.is_empty(), "the stream was not replaced, so nothing is handed back");
        assert!(
            matches!(updates, Some((_, true))),
            "and the client is still counted as one that can answer",
        );
    }

    /// **A hand-off's answer is stamped with the connection that sent it, and
    /// a client cannot claim another's.** The stamp is the only place
    /// `answer.client` is ever set, so a helper that stopped stamping would
    /// leave every ending naming nobody while each suite stayed green.
    #[test]
    fn an_answer_is_stamped_with_the_connection_that_sent_it() {
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let id = uuid::Uuid::from_u128(7);
        let answer = |client| forge_primitives::browser::HandOffAnswer {
            ending: forge_primitives::browser::HandOffEnding::Feedback,
            source: forge_primitives::browser::HandOffSource::Feedback,
            client,
        };

        let Command::RespondBrowserHandOff { answer: stamped, .. } = stamp(
            Command::RespondBrowserHandOff { key: seat.clone(), id, answer: answer(None) },
            7,
        ) else {
            panic!("the command is a hand-off answer");
        };
        assert_eq!(stamped.client, Some(7), "the connection that carried it is named");

        let Command::RespondBrowserHandOff { answer: claimed, .. } =
            stamp(Command::RespondBrowserHandOff { key: seat, id, answer: answer(Some(99)) }, 7)
        else {
            panic!("the command is a hand-off answer");
        };
        assert_eq!(claimed.client, Some(7), "and a client cannot claim another's");
    }

    /// A connection hears its own take's updates and no other's: another
    /// connection's take is dropped, and so is an in-process take's - which
    /// carries no connection at all - because neither is this connection's
    /// to draw.
    #[test]
    fn only_its_own_takes_updates_are_heard() {
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let mine = SessionUpdate::DictateStarted {
            key: seat.clone(),
            floor_db: -50.0,
            generation: 1,
            initiator: Some(7),
        };
        assert!(ours_to_hear(&mine, 7), "a connection hears the take it started");
        assert!(!ours_to_hear(&mine, 8), "and not one another connection started");

        let terminal = SessionUpdate::DictateLevel {
            key: seat,
            peak_db: -20.0,
            generation: 1,
            initiator: None,
        };
        assert!(
            !ours_to_hear(&terminal, 7),
            "the terminal's in-process take is nobody's on the socket"
        );

        assert!(
            ours_to_hear(&SessionUpdate::CatalogLoaded, 7),
            "every other update keeps the watch rule alone"
        );
    }

    /// The claim is reset while a newer take's `DictateStarted` is on its
    /// way: without that, the newer start inherits the older take's
    /// generation, the older take's end retires the claim in the window, and
    /// its `DictateStarted` then stamps nothing - the live take is unclaimed,
    /// every frame drops as `NoTake`, and the meter is dead under a record
    /// that still draws it (#1886).
    #[test]
    fn a_new_claim_resets_before_the_older_take_ends() {
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let mut streaming = Streaming::default();
        streaming.claim(&seat);
        streaming.stamp(&seat, 1);

        // Take 2's start, and take 1's end processed in the window before
        // take 2's `DictateStarted`.
        streaming.claim(&seat);
        streaming.retire(&seat, &DictateOutcome::Cancelled, 1);
        let claimed = streaming.seats.len();
        assert_eq!(claimed, 1, "the seat the live take streams into was stripped");

        // And take 2's own `DictateStarted` stamps it, its own end retiring
        // it, whatever order the end lands in.
        streaming.stamp(&seat, 2);
        streaming.retire(&seat, &DictateOutcome::Cancelled, 2);
        assert!(streaming.seats.is_empty(), "take 2's own end must retire the claim");
    }

    /// A stale end leaves a claim a newer take registered under.
    ///
    /// A stop leaves the take finishing while the reader can start the next
    /// take at once, so an older take's end arrives after the newer take has
    /// claimed the seat - and read as an end OF THE CLAIM it strips the seat
    /// the live take streams into: frames drop as `NoTake` and the teardown
    /// has nothing to close (#1886). The generation the claim was stamped
    /// with is what tells the two ends apart.
    #[test]
    fn a_stale_end_leaves_a_newer_claim() {
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let mut streaming = Streaming::default();
        streaming.claim(&seat);
        streaming.stamp(&seat, 1);
        // The next take claims the seat while the older one is finishing -
        // the claim stands, so the stamp is what the newer start moves.
        streaming.claim(&seat);
        streaming.stamp(&seat, 2);

        streaming.retire(&seat, &DictateOutcome::Cancelled, 1);
        assert_eq!(
            streaming.seats.len(),
            1,
            "the older take's end stripped the claim the newer take holds",
        );
        assert_eq!(streaming.seats[0].generation, 2, "and the stamp is the newer take's");

        // The claim's own end retires it - and with it the seat is free.
        streaming.retire(&seat, &DictateOutcome::Cancelled, 2);
        assert!(streaming.seats.is_empty(), "the claim's own end must retire it");
    }

    /// A refusal never retires a claim: it answers a start that never ran, so
    /// a live take under the seat keeps its entry (#1880).
    #[test]
    fn a_refusal_never_retires_a_claim() {
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let mut streaming = Streaming::default();
        streaming.claim(&seat);

        // A first-ever refused start: the claim was added optimistically for
        // it, and it stays - the take it answered never ran.
        streaming.retire(&seat, &DictateOutcome::Refused { message: "busy".to_owned() }, 0);
        assert_eq!(streaming.seats.len(), 1, "a refused start's end moved the claim");

        // And a refusal arriving under a LIVE take's stamp moves nothing
        // either.
        streaming.stamp(&seat, 1);
        streaming.retire(&seat, &DictateOutcome::Refused { message: "busy".to_owned() }, 0);
        assert_eq!(streaming.seats.len(), 1, "a refusal's end moved the live claim");
        assert_eq!(streaming.seats[0].generation, 1, "and left its stamp alone");
    }

    /// A binary message at the wire's shape: the kind tag, then the
    /// samples.
    fn payload(samples: &[i16]) -> Vec<u8> {
        let mut bytes = vec![super::super::frame::Kind::Dictation.tag()];
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    /// A frame is the samples its bytes carry, addressed to the seats its
    /// own connection started: the seats come from the memory, never from
    /// the message.
    #[test]
    fn a_frame_is_the_samples_its_own_connection_sent() {
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let streaming = Streaming { seats: vec![Claim { seat, generation: 0 }], read_aloud: false };
        assert_eq!(
            frame_route(&payload(&[16384]), &streaming),
            FrameRoute::Audio(vec![0.5]),
            "the samples the bytes carry"
        );
    }

    /// A frame before any take - or after one resolved - has nowhere to
    /// go, and is dropped rather than held for a take that may never come.
    #[test]
    fn a_frame_on_a_connection_with_no_take_goes_nowhere() {
        assert_eq!(frame_route(&payload(&[0]), &Streaming::default()), FrameRoute::NoTake);
    }

    /// The read-aloud recording is a destination with no seat at all: a
    /// frame lands while one is running and nowhere when it is not.
    #[test]
    fn a_frame_lands_in_the_read_aloud_recording_with_no_seat() {
        let recording = Streaming { seats: Vec::new(), read_aloud: true };

        assert_eq!(
            frame_route(&payload(&[16384]), &recording),
            FrameRoute::Audio(vec![0.5]),
            "a recording is a destination for a frame with no seat behind it"
        );
        assert_eq!(
            frame_route(&payload(&[16384]), &Streaming::default()),
            FrameRoute::NoTake,
            "a connection that is not recording has no destination for one"
        );
    }

    /// A binary message that is not a frame is refused with its own
    /// reason, so the record says which way it was not a frame.
    #[test]
    fn a_binary_message_that_is_not_a_frame_is_refused_by_its_reason() {
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let streaming = Streaming { seats: vec![Claim { seat, generation: 0 }], read_aloud: false };
        assert_eq!(
            frame_route(&[], &streaming),
            FrameRoute::Refused(super::super::frame::Refusal::ShortHeader)
        );
        assert_eq!(
            frame_route(&[9, 0], &streaming),
            FrameRoute::Refused(super::super::frame::Refusal::UnknownKind(9))
        );
    }

    /// The read's two outcomes as a viewer draws them: the document with
    /// its bytes base64 and its detected kind, or the error a route renders
    /// where the document would have been - refused under the seat that
    /// asked, so a client holding several seats drains only its own.
    #[test]
    fn a_document_answer_carries_the_bytes_and_the_kind_or_the_refusal() {
        use forge_primitives::document::{DocumentKind, DocumentRead};
        use forge_primitives::review::{
            ReviewAnchor, ReviewAuthor, ReviewComment, ReviewSide, ReviewStatus, ReviewThread,
        };

        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = crate::surface::ViewSurface::new(Arc::clone(&workspace));
        let seat = SessionSlot::orchestrator("TestOrg", "forge");
        // The document's own review, seeded under the scope key the answer
        // derives from the read's path - and a second document's, which must
        // NOT ride this one's answer.
        let scope = forge_primitives::review::doc_scope_ref("/proj/docs/readme.md");
        let other = forge_primitives::review::doc_scope_ref("/proj/docs/other.md");
        let doc_thread = |id: &str, base_ref: &str| ReviewThread {
            id: id.to_owned(),
            anchor: ReviewAnchor {
                path: "/proj/docs/readme.md".to_owned(),
                side: ReviewSide::New,
                line: 1,
                content_hash: 7,
                context: vec!["# hi".to_owned()],
                base_ref: base_ref.to_owned(),
            },
            comments: vec![ReviewComment {
                author: ReviewAuthor::User,
                text: "one line, please".to_owned(),
                at: String::new(),
                review_id: None,
            }],
            status: ReviewStatus::Open,
            created_at: String::new(),
            updated_at: String::new(),
            commit: None,
        };
        assert!(workspace.upsert_review_thread("forge", &scope, doc_thread("d1", &scope)));
        assert!(workspace.upsert_review_thread("forge", &other, doc_thread("d2", &other)));
        workspace
            .submit_review(
                "forge",
                &scope,
                None,
                &["d1".to_owned()],
                SessionSlot::from_str_for_test("reader"),
            )
            .expect("a set for the document's scope");

        let landed = Ok(DocumentRead {
            path: std::path::PathBuf::from("/proj/docs/readme.md"),
            kind: DocumentKind::Markdown,
            bytes: b"# hi\n".to_vec(),
            reviewable: true,
            content_hash: 42,
        });

        let ServerMessage::DocumentRead {
            session,
            path,
            document_kind,
            bytes,
            reviewable,
            content_hash,
            threads,
            reviews,
        } = document_answer(&surface, &seat, landed)
        else {
            panic!("a read that landed is its own answer")
        };
        assert_eq!(session, seat, "the answer names the seat it was read for");
        assert_eq!(path, "/proj/docs/readme.md", "and the resolved absolute path");
        assert_eq!(document_kind, DocumentKind::Markdown, "and the kind the read detected");
        assert_eq!(bytes, "IyBoaQo=", "the bytes base64: what a client decodes is the document");
        assert!(reviewable, "and whether the document is reviewable");
        assert_eq!(content_hash, "42", "and the document's hash, as decimal digits");
        assert_eq!(threads.len(), 1, "the document's OWN comments ride the answer");
        assert_eq!(threads[0].thread.id, "d1");
        assert_eq!(threads[0].thread.anchor.base_ref, scope, "read under the document's scope");
        assert!(
            matches!(
                threads[0].resolution,
                Some(crate::transport::wire::ThreadResolutionWire::Placed {
                    line: 1,
                    moved_from: None,
                }),
            ),
            "and its captured line still sits where it was written: {:?}",
            threads[0].resolution,
        );
        assert_eq!(reviews.len(), 1, "and so do its review sets");

        // The same scope read under a revised document: the captured line is
        // gone, so the thread is carried with an OUTDATED landing rather than
        // dropped - what lets the viewer draw it at its old line, marked.
        let revised = Ok(DocumentRead {
            path: std::path::PathBuf::from("/proj/docs/readme.md"),
            kind: DocumentKind::Markdown,
            bytes: b"# changed\n".to_vec(),
            reviewable: true,
            content_hash: 43,
        });
        let ServerMessage::DocumentRead { threads, .. } = document_answer(&surface, &seat, revised)
        else {
            panic!("a read that landed is its own answer")
        };
        assert_eq!(threads[0].thread.id, "d1", "the thread is still carried");
        assert!(
            matches!(
                threads[0].resolution,
                Some(crate::transport::wire::ThreadResolutionWire::Outdated {
                    reason: crate::transport::wire::OutdatedReasonWire::Gone,
                }),
            ),
            "and the revision is reported, not guessed: {:?}",
            threads[0].resolution,
        );

        // **A leading BOM is not part of the first line.** The client decodes
        // the bytes with TextDecoder, which strips a UTF-8 BOM, so the line
        // it captures and hashes is `# hi`; the server must strip the same
        // prefix or the comment reads outdated on the very read that filed
        // it, and the viewer then writes that false state into the store.
        let bommed = Ok(DocumentRead {
            path: std::path::PathBuf::from("/proj/docs/readme.md"),
            kind: DocumentKind::Markdown,
            bytes: b"\xef\xbb\xbf# hi\n".to_vec(),
            reviewable: true,
            content_hash: 44,
        });
        let ServerMessage::DocumentRead { threads, .. } = document_answer(&surface, &seat, bommed)
        else {
            panic!("a read that landed is its own answer")
        };
        assert!(
            matches!(
                threads[0].resolution,
                Some(crate::transport::wire::ThreadResolutionWire::Placed {
                    line: 1,
                    moved_from: None,
                }),
            ),
            "a BOM does not move the first line the client captured: {:?}",
            threads[0].resolution,
        );

        // **A read whose bytes are not text carries no landing.** The PDF's
        // bytes fail UTF-8, so there are no source lines to place against and
        // every thread answers `resolution: null` - what socket.md promises.
        // A lossy decode would keep every test above green while placing a
        // thread against replacement characters.
        let pdf_path = "/proj/docs/scan.pdf";
        let pdf_scope = forge_primitives::review::doc_scope_ref(pdf_path);
        let pdf_thread = ReviewThread {
            id: "p1".to_owned(),
            anchor: ReviewAnchor {
                path: pdf_path.to_owned(),
                side: ReviewSide::New,
                line: 1,
                content_hash: 9,
                context: vec!["a page".to_owned()],
                base_ref: pdf_scope.clone(),
            },
            comments: Vec::new(),
            status: ReviewStatus::Open,
            created_at: String::new(),
            updated_at: String::new(),
            commit: None,
        };
        assert!(workspace.upsert_review_thread("forge", &pdf_scope, pdf_thread));
        let pdf = Ok(DocumentRead {
            path: std::path::PathBuf::from(pdf_path),
            kind: DocumentKind::Pdf,
            bytes: b"%PDF-1.4\n\xff\xfe".to_vec(),
            reviewable: false,
            content_hash: 45,
        });
        let ServerMessage::DocumentRead { threads, .. } = document_answer(&surface, &seat, pdf)
        else {
            panic!("a read that landed is its own answer")
        };
        assert_eq!(threads.len(), 1, "the PDF scope's thread rides the answer");
        assert!(
            threads[0].resolution.is_none(),
            "a non-text read has no lines, so it carries no landing: {:?}",
            threads[0].resolution,
        );

        // A scope with nothing in it crosses empty rather than carrying the
        // other document's rows - the control for the read's own scope.
        let clean = Ok(DocumentRead {
            path: std::path::PathBuf::from("/proj/docs/third.md"),
            kind: DocumentKind::Text,
            bytes: b"x".to_vec(),
            reviewable: false,
            content_hash: 8,
        });
        let ServerMessage::DocumentRead { threads, reviews, .. } =
            document_answer(&surface, &seat, clean)
        else {
            panic!("a read that landed is its own answer")
        };
        assert!(threads.is_empty(), "no other document's comments leak in");
        assert!(reviews.is_empty(), "and no review sets either");

        let refused = document_answer(
            &surface,
            &seat,
            Err("a PDF opens read-only; it cannot be handed reviewable".to_owned()),
        );
        let ServerMessage::Error { what, why, seat: named, .. } = refused else {
            panic!("a refused read is an error, not an empty document")
        };
        assert_eq!(what, "document_read", "the refusal names what was asked for");
        assert!(why.contains("read-only"), "and carries the read's own reason: {why}");
        assert_eq!(named, Some(seat), "under the seat that asked");
    }

    /// **A refused dispatch answers the press that made it.** The refusal
    /// carries the dispatch id that press minted, which is what lets a page
    /// tell its own refused press from a sibling's; with nothing to name,
    /// the refusal would have to be attributed by "whoever pressed last",
    /// and the add's own refusal landing after a sibling's press would be
    /// handed to the sibling.
    #[test]
    fn a_refused_dispatch_echoes_the_dispatch_its_press_made() {
        let refused = dispatch_refusal(&DispatchError::PluginActionRunning, Some(41));
        let ServerMessage::Error { what, why, seat, dispatch_id } = refused else {
            panic!("a refusal is an error frame")
        };
        assert_eq!(what, "dispatch", "the tag a client routes a refusal by");
        assert!(
            why.contains("already running"),
            "in the core's own words, not this layer's: {why}"
        );
        assert_eq!(seat, None, "a plugin refusal belongs to no seat");
        assert_eq!(dispatch_id, Some(41), "and it names the dispatch the press made");

        let refused = dispatch_refusal(&DispatchError::PluginActionRunning, None);
        let ServerMessage::Error { dispatch_id, .. } = refused else {
            panic!("a refusal is an error frame")
        };
        assert_eq!(dispatch_id, None, "a press that named none is echoed with none");
    }

    /// A transcript of `turns` single-frame turns, each a user row carrying
    /// its own number - so a page cut on a turn boundary is a page whose
    /// cursors are the session's own indices.
    fn transcript_rows(turns: usize) -> Vec<String> {
        (0..turns)
            .map(|at| {
                format!(
                    "{{\"type\":\"user\",\"uuid\":\"u{at}\",\"session_id\":\"s1\",\
                     \"message\":{{\"role\":\"user\",\"content\":\"turn {at}\"}}}}"
                )
            })
            .collect()
    }

    /// The frames the same transcript holds, as the read types them.
    fn transcript_frames(turns: usize) -> Vec<forge_primitives::Message> {
        (0..turns).map(turn_row).collect()
    }

    /// The same transcript as a LIVE conversation held it: each turn's row,
    /// and the `Result` frame the CLI sent and never wrote, in the order the
    /// stream delivered them.
    fn live_frames(turns: usize) -> Vec<forge_primitives::Message> {
        let mut frames = Vec::with_capacity(turns * 2);
        for at in 0..turns {
            frames.push(turn_row(at));
            frames.push(result_frame(at));
        }
        frames
    }

    /// The row a turn opens at.
    fn turn_row(at: usize) -> forge_primitives::Message {
        serde_json::from_value(serde_json::json!({
            "type": "user",
            "uuid": format!("u{at}"),
            "message": {"role": "user", "content": format!("turn {at}")},
            "session_id": "s1",
        }))
        .expect("a user frame")
    }

    /// A call: the assistant row that opens a tool call.
    fn calling_row(at: usize) -> forge_primitives::Message {
        serde_json::from_value(serde_json::json!({
            "type": "assistant",
            "uuid": format!("call{at}"),
            "message": {
                "id": format!("m{at}"),
                "role": "assistant",
                "model": "claude-opus-5",
                "content": [{
                    "type": "tool_use",
                    "id": format!("tu{at}"),
                    "name": "Bash",
                    "input": {"command": "ls"},
                }],
            },
            "session_id": "s1",
        }))
        .expect("an assistant frame")
    }

    /// The row a call's result arrives on.
    fn resulting_row(at: usize) -> forge_primitives::Message {
        serde_json::from_value(serde_json::json!({
            "type": "user",
            "uuid": format!("result{at}"),
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": format!("tu{at}"),
                    "content": "ok",
                }],
            },
            "session_id": "s1",
        }))
        .expect("a user frame")
    }

    /// A turn's `Result` frame: what the live stream sends and the file has
    /// no row for.
    fn result_frame(at: usize) -> forge_primitives::Message {
        serde_json::from_value(serde_json::json!({
            "type": "result",
            "subtype": "success",
            "uuid": format!("r{at}"),
            "session_id": "s1",
            "is_error": false,
            "num_turns": at + 1,
            "duration_ms": 12,
            "duration_api_ms": 9,
        }))
        .expect("a result frame")
    }

    /// The `Result` frame a cancelled turn carries before its `TurnCancelled`
    /// update: the CLI reports an interrupt as `error_during_execution`.
    fn cancelled_result_frame(at: usize) -> forge_primitives::Message {
        serde_json::from_value(serde_json::json!({
            "type": "result",
            "subtype": "error_during_execution",
            "uuid": format!("r{at}"),
            "session_id": "s1",
            "is_error": true,
            "num_turns": at + 1,
            "duration_ms": 12,
            "duration_api_ms": 9,
        }))
        .expect("an error result frame")
    }

    /// The words each turn of a page opened on.
    fn turn_texts(page: &crate::transport::wire::Page) -> Vec<String> {
        page.turns
            .iter()
            .map(|turn| {
                turn.messages
                    .iter()
                    .find_map(|frame| {
                        frame["message"]["content"][0]["text"].as_str().map(str::to_owned)
                    })
                    .unwrap_or_default()
            })
            .collect()
    }

    /// **A page below the window hands back the row it stopped at.** The
    /// cursor names its own oldest row - the byte it starts at, and the id
    /// that byte is verified by - so the page below it seeks rather than
    /// searching; a page whose oldest row is the file's own first row carries
    /// none, which is the one answer a client stops on.
    #[test]
    fn a_transcript_page_hands_the_row_below_it_back_as_its_cursor() {
        // The rows as a page below the floor sees them: the newest 12 of a
        // conversation's own rows, each with the byte it starts at.
        let transcript = transcript_frames(160);
        let from = 148_usize;
        let span = forge_primitives::TranscriptSpan {
            messages: transcript[from..].to_vec(),
            offsets: (from as u64..160).map(|at| at * 100).collect(),
            exhausted: false,
        };
        let page = page_of_span(&span, 4, false, usize::MAX, None);

        assert_eq!(
            turn_texts(&page),
            vec!["turn 156", "turn 157", "turn 158", "turn 159"],
            "the newest turns of the span",
        );
        assert_eq!(
            page.cursor.as_deref(),
            Some("r:15600:u156"),
            "and a cursor naming its oldest row: the byte it starts at, and its id",
        );

        // **A span that ran out is not the end of the history.** A page cut
        // from a span holding fewer turns than were asked for still carries
        // the row it stopped at; only a page that reached the file's own first
        // row leaves the cursor `None`.
        let short = forge_primitives::TranscriptSpan {
            messages: transcript[100..106].to_vec(),
            offsets: (100_u64..106).map(|at| at * 100).collect(),
            exhausted: false,
        };
        let short_page = page_of_span(&short, 8, false, usize::MAX, None);
        assert_eq!(short_page.turns.len(), 6, "precondition: the span holds six turns");
        assert_eq!(
            short_page.cursor.as_deref(),
            Some("r:10000:u100"),
            "a short span's page carries on from the row the span began with",
        );
        let ended = forge_primitives::TranscriptSpan { exhausted: true, ..short };
        assert!(
            page_of_span(&ended, 8, false, usize::MAX, None).cursor.is_none(),
            "and only a page reaching the transcript's first row ends the walk",
        );
    }

    /// **A page below the floor is held to the `more` byte budget too.** The
    /// transcript path answers through the same cut the held window does, so
    /// one large turn below the floor cannot cross whole either.
    #[test]
    fn a_transcript_page_is_held_to_the_byte_budget() {
        let transcript = transcript_frames(8);
        let span = forge_primitives::TranscriptSpan {
            messages: transcript,
            offsets: (0u64..8).map(|at| at * 100).collect(),
            exhausted: true,
        };
        let unbounded = page_of_span(&span, 8, false, usize::MAX, None);
        assert_eq!(unbounded.turns.len(), 8, "precondition: the span holds eight turns");

        let bounded = page_of_span(&span, 8, false, 1, None);
        assert!(
            !bounded.turns.is_empty() && bounded.turns.len() < 8,
            "a 1-byte budget keeps some of eight turns and not all: {}",
            bounded.turns.len(),
        );
        assert_eq!(
            turn_texts(&bounded).last().map(String::as_str),
            Some("turn 7"),
            "the newest turn is served even when it alone is over the budget",
        );
        assert!(
            bounded.cursor.is_some(),
            "and the row it stopped at is what the walk above continues from",
        );
    }

    /// A page below the window's floor is read from the session's transcript,
    /// and the cases the transcript cannot answer are the empty page rather
    /// than an error a client cannot draw.
    #[tokio::test]
    async fn a_page_below_the_floor_comes_from_the_transcript() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let rows = transcript_rows(80);
        fleet
            .seed_transcript(
                "TestOrg",
                "proj",
                "orchestrator",
                &rows.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .expect("the session's transcript");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            heartbeat: Heartbeat::default(),
        };
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let cwd = state.surface.roster().cwd_for(&seat).expect("the seat's own directory");

        // The row the page above stopped at, by id alone: what a walk hands
        // over on its first ask below the floor.
        let below = forge_primitives::TranscriptAnchor { row: "u40".to_owned(), offset: None };
        let BelowFloor::Page(page) = rows_below_floor(&state, &seat, &cwd, Some(below), 4).await
        else {
            panic!("the transcript answers a page below the floor")
        };
        assert_eq!(
            turn_texts(&page),
            vec!["turn 36", "turn 37", "turn 38", "turn 39"],
            "the newest turns below the row the walk stopped at",
        );

        // **The walk continues from the cursor it was handed**, which carries
        // the row's own byte: the page below it is the one directly above.
        let cursor = page.cursor.clone().expect("a cursor the client asks below with");
        let anchor = row_cursor(&cursor).expect("a row cursor, which is what a page below mints");
        assert_eq!(anchor.row, "u36", "naming the page's own oldest row");
        assert!(anchor.offset.is_some(), "with the byte that row starts at");
        let BelowFloor::Page(below_page) =
            rows_below_floor(&state, &seat, &cwd, Some(anchor), 4).await
        else {
            panic!("the walk answers the page below the one it served")
        };
        assert_eq!(
            turn_texts(&below_page),
            vec!["turn 32", "turn 33", "turn 34", "turn 35"],
            "the turns directly above the page before it",
        );

        // A row the file does not carry: there is no page to cut, so the
        // client is told the history ends there.
        let stranger =
            forge_primitives::TranscriptAnchor { row: "nowhere".to_owned(), offset: None };
        assert!(
            matches!(
                rows_below_floor(&state, &seat, &cwd, Some(stranger), 4).await,
                BelowFloor::Empty
            ),
            "an anchor the file does not carry is the empty page",
        );

        // And a session whose file is gone.
        let key = forge_workspace::userdata::catalog::scan::project_key_for_directory(cwd.to_str());
        let transcript = std::fs::read_dir(dir.path().join("projects").join(key))
            .expect("the project's transcript dir")
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
            .expect("the session's transcript");
        std::fs::remove_file(transcript).expect("the file goes");
        assert!(
            matches!(rows_below_floor(&state, &seat, &cwd, None, 4).await, BelowFloor::Empty),
            "a session whose file is gone is the empty page too",
        );
    }

    /// **A walk whose boundaries all miss is served the transcript's newest
    /// page, not the end of the history.** The held window can name rows the
    /// file never wrote - a producer whose wire ids diverge from its row ids,
    /// or a transcript rewritten under a live window - so every boundary
    /// candidate misses. Answering that ask `Page { turns: [], cursor: None }`
    /// reads to a client as the history's end: it keeps its cursor and retries
    /// forever, and everything above the window stays unreachable. The walk
    /// falls back to the no-anchor read - the file's own newest rows, which
    /// overlap the window rather than leaving a gap - and the next ask, on a
    /// cursor the transcript minted, resolves and pages back to the file's
    /// start.
    #[tokio::test]
    async fn a_below_floor_walk_whose_boundaries_all_miss_serves_the_newest_page() {
        const TURNS: usize = 12;
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let rows = transcript_rows(TURNS);
        fleet
            .seed_transcript(
                "TestOrg",
                "proj",
                "orchestrator",
                &rows.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .expect("the session's transcript");
        let state = Arc::new(a_transport(&fleet.workspace()));
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        // The window's rows carry ids the file never wrote, which is the
        // divergence this walk must cross rather than stop at.
        let wire_rows: Vec<forge_primitives::Message> = (0..TURNS)
            .map(|at| {
                serde_json::from_value(serde_json::json!({
                    "type": "user",
                    "uuid": format!("w{at}"),
                    "message": {"role": "user", "content": format!("gone {at}")},
                    "session_id": "s1",
                }))
                .expect("a user frame")
            })
            .collect();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(wire_rows, 0, 0));
        // Precondition: the window DOES name candidates, and every one of
        // them is a row the file does not carry - the all-miss branch, not
        // the rowless one.
        let held = state.conversations.get(&seat).expect("the seat is held");
        {
            let window = held.lock();
            let named = super::boundary_candidates(&window);
            assert!(!named.is_empty(), "precondition: the window names rows to try");
            assert!(
                named.iter().all(|row| row.row.starts_with('w')),
                "precondition: every named row is one the file never wrote: {named:?}",
            );
        }

        // A frame cursor at a window whose floor is zero: every candidate the
        // window names is a row the file does not carry.
        let answered = more_page(&state, seat.clone(), Some("0".to_owned()), 4).await;
        let ServerMessage::Page { turns, cursor, .. } = answered else {
            panic!("a walk whose candidates all miss is still answered with a page")
        };
        assert_eq!(
            turn_texts(&crate::transport::wire::Page {
                turns: turns.clone(),
                cursor: cursor.clone()
            }),
            vec!["turn 8", "turn 9", "turn 10", "turn 11"],
            "the no-anchor read overlaps the window instead of a gap",
        );
        let mut cursor = cursor.expect("a page served below the floor names its own oldest row");

        // The page's cursor is a row the transcript minted, so the walk
        // resolves from it and pages back; the file's start is the one stop.
        // The walk is bounded so an echoed cursor fails here rather than
        // stalling a mutant: the file's twelve turns take two pages.
        let mut walked = Vec::new();
        let mut pages = 0usize;
        loop {
            pages += 1;
            assert!(pages <= 4, "the walk reaches the file's first row in a page or two");
            let answered = more_page(&state, seat.clone(), Some(cursor.clone()), 4).await;
            let ServerMessage::Page { turns, cursor: next, .. } = answered else {
                panic!("the walk below a served page is answered with a page")
            };
            walked.push(turn_texts(&crate::transport::wire::Page {
                turns: turns.clone(),
                cursor: next.clone(),
            }));
            match next {
                Some(next) => cursor = next,
                None => break,
            }
        }
        assert_eq!(
            walked,
            vec![
                vec!["turn 4", "turn 5", "turn 6", "turn 7"],
                vec!["turn 0", "turn 1", "turn 2", "turn 3"],
            ],
            "the walk crosses the overlap and stops at the transcript's first row",
        );

        // A row cursor whose row the file does not carry - a transcript
        // rewritten under a live window - takes the same fallback.
        let answered = more_page(&state, seat.clone(), Some("r:0:nowhere".to_owned()), 4).await;
        let ServerMessage::Page { turns, cursor, .. } = answered else {
            panic!("a row cursor the file cannot place is answered with a page")
        };
        assert_eq!(
            turn_texts(&crate::transport::wire::Page { turns, cursor }),
            vec!["turn 8", "turn 9", "turn 10", "turn 11"],
            "the newest page rather than the end of the history",
        );

        // A seat whose transcript is gone is the one honest empty page: the
        // fallback reads nothing, and `cursor: null` says the history truly
        // ends rather than that a walk gave up.
        let cwd = state.surface.roster().cwd_for(&seat).expect("the seat's own directory");
        let key = forge_workspace::userdata::catalog::scan::project_key_for_directory(cwd.to_str());
        let transcript = std::fs::read_dir(dir.path().join("projects").join(key))
            .expect("the project's transcript dir")
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
            .expect("the session's transcript");
        std::fs::remove_file(transcript).expect("the file goes");
        let answered = more_page(&state, seat.clone(), Some("0".to_owned()), 4).await;
        let ServerMessage::Page { turns, cursor, .. } = answered else {
            panic!("a seat whose transcript is gone is answered with the empty page")
        };
        assert!(
            turns.is_empty() && cursor.is_none(),
            "the honest end of the history, not an error and not a repeat",
        );
    }

    /// **A window holding no row the file can be named by is not the end of
    /// the history either.** `boundary_candidates` naming nothing seeds the
    /// walk with the no-anchor read alone; a seed that treated "no stops" as
    /// "nothing to ask" would answer `cursor: null` for a window of
    /// sub-agent frames - the same class this cut repairs, one branch over.
    #[tokio::test]
    async fn a_rowless_below_floor_window_serves_the_transcript_end() {
        const TURNS: usize = 12;
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let rows = transcript_rows(TURNS);
        fleet
            .seed_transcript(
                "TestOrg",
                "proj",
                "orchestrator",
                &rows.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .expect("the session's transcript");
        let state = Arc::new(a_transport(&fleet.workspace()));
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        // A window whose count cut landed inside a sub-agent run: no row the
        // file can be asked by is left turning, so nothing is named.
        let mut frames = live_frames(2_600);
        frames.extend((0..5_400).map(subagent_frame));
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(frames, 0, 0));
        // Precondition: the window names nothing the file could be asked by,
        // so the walk's stop list is the no-anchor read alone.
        let held = state.conversations.get(&seat).expect("the seat is held");
        {
            let window = held.lock();
            assert!(
                boundary_of(&window).is_none(),
                "precondition: a window of sub-agent frames names no row: {:?}",
                boundary_of(&window),
            );
        }

        let answered = more_page(&state, seat.clone(), Some("0".to_owned()), 4).await;
        let ServerMessage::Page { turns, cursor, .. } = answered else {
            panic!("a rowless below-floor window is answered with a page")
        };
        assert_eq!(
            turn_texts(&crate::transport::wire::Page { turns, cursor }),
            vec!["turn 8", "turn 9", "turn 10", "turn 11"],
            "the transcript's own newest rows rather than the end of the history",
        );
    }

    /// **A rebuilt window's front cursor is answered from the transcript.**
    ///
    /// An evicted seat's copy is rebuilt from the ring with its front marked
    /// as a cut, so the page reaching the front hands `1` rather than the
    /// `null` a client reads as the conversation's first page. That cursor
    /// must cross into the transcript: the walk below the floor resolves the
    /// window's own oldest row in the file and serves the rows beneath it.
    /// A `<=` loosened to `<` here routes the cursor back to the window,
    /// which serves no turns and hands `1` again - the client's
    /// `cursor === askedBefore` rule then stops the walk, and the history
    /// above the window is unreachable with the page's own test still green.
    #[tokio::test]
    async fn a_rebuilt_window_front_cursor_is_answered_from_the_transcript() {
        const TURNS: usize = 6;
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let rows = transcript_rows(TURNS);
        fleet
            .seed_transcript(
                "TestOrg",
                "proj",
                "orchestrator",
                &rows.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .expect("the session's transcript");
        let state = Arc::new(a_transport(&fleet.workspace()));
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        // The rebuilt window: the file's newest row alone, its front a cut.
        let newest: forge_primitives::Message = serde_json::from_value(serde_json::json!({
            "type": "user",
            "uuid": "u5",
            "session_id": "s1",
            "message": {"role": "user", "content": "turn 5"},
        }))
        .expect("a user frame");
        let mut rebuilt = crate::transport::conversation::Conversation::tail();
        rebuilt.append(newest);
        state.conversations.insert(&seat, rebuilt);

        let answered = more_page(&state, seat.clone(), Some("1".to_owned()), 4).await;
        let ServerMessage::Page { turns, cursor, .. } = answered else {
            panic!("the front cursor is answered with a page")
        };
        assert_eq!(
            turn_texts(&crate::transport::wire::Page { turns, cursor }),
            vec!["turn 1", "turn 2", "turn 3", "turn 4"],
            "the transcript answers the rows below the window's front",
        );
    }

    /// **A `more` reaching the window's front hands the copy's base.**
    ///
    /// The Held arm resolves a cursor inside the window; at the front the
    /// floor is the cursor the transcript answers below, minted by the same
    /// `floor_cursor` the record applies. Dropping it there hands `null`, and
    /// a client reads the window's front as the end of the history - the
    /// blank band, one layer under the record's own path.
    #[tokio::test]
    async fn a_more_reaching_the_window_front_hands_the_base() {
        const TURNS: usize = 6;
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let rows = transcript_rows(TURNS);
        fleet
            .seed_transcript(
                "TestOrg",
                "proj",
                "orchestrator",
                &rows.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .expect("the session's transcript");
        let state = Arc::new(a_transport(&fleet.workspace()));
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        // A tail copy holding the file's six turns: its base is one, so a
        // cursor of three is the Held arm's and resolves inside the window.
        let mut rebuilt = crate::transport::conversation::Conversation::tail();
        for frame in transcript_frames(TURNS) {
            rebuilt.append(frame);
        }
        state.conversations.insert(&seat, rebuilt);

        let answered = more_page(&state, seat.clone(), Some("3".to_owned()), 4).await;
        let ServerMessage::Page { turns, cursor, .. } = answered else {
            panic!("a cursor inside the window is answered with a page")
        };
        assert_eq!(
            turn_texts(&crate::transport::wire::Page { turns, cursor: cursor.clone() }),
            vec!["turn 0", "turn 1"],
            "the window's rows below the cursor",
        );
        assert_eq!(
            cursor.as_deref(),
            Some("1"),
            "and the front's cursor is the base the transcript answers below",
        );
    }

    /// **The transcript path is held to `more_page_cap_kb` too** (#2538).
    /// Without the budget wired here, a page below the floor is cut by its
    /// turn count alone and eight large turns cross whole.
    #[tokio::test]
    async fn a_page_below_the_floor_is_held_to_the_more_page_budget() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet = crate::testing::Fleet::in_dir_with_server(
            dir.path(),
            &[("TestOrg", &["proj"])],
            "[server]\nmore_page_cap_kb = 1\n",
        )
        .expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let rows: Vec<String> = (0..12)
            .map(|at| {
                format!(
                    "{{\"type\":\"user\",\"uuid\":\"u{at}\",\"session_id\":\"s1\",\
                     \"message\":{{\"role\":\"user\",\"content\":\"turn {at} {}\"}}}}",
                    "x".repeat(2_000),
                )
            })
            .collect();
        fleet
            .seed_transcript(
                "TestOrg",
                "proj",
                "orchestrator",
                &rows.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .expect("the session's transcript");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            heartbeat: Heartbeat::default(),
        };
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let cwd = state.surface.roster().cwd_for(&seat).expect("the seat's own directory");
        let below = forge_primitives::TranscriptAnchor { row: "u8".to_owned(), offset: None };
        let BelowFloor::Page(page) = rows_below_floor(&state, &seat, &cwd, Some(below), 8).await
        else {
            panic!("the transcript answers a page below the floor")
        };
        let texts = turn_texts(&page);
        assert_eq!(
            texts.len(),
            1,
            "a 1 KB budget keeps the newest turn of eight large ones and not the rest: {texts:?}",
        );
        assert!(
            texts[0].starts_with("turn 7"),
            "and it is the newest row below the anchor: {:?}",
            texts[0],
        );
        assert!(
            page.cursor.is_some(),
            "and the walk above it continues from the row it stopped at",
        );
    }

    /// **A 0 `more` budget still caps the records the transcript serves**
    /// (#2374): the below-floor path is one of the three places an uncut page
    /// reaches the record cap, and without this the cap could be deleted here
    /// with the suite green.
    #[tokio::test]
    async fn a_zero_more_page_cap_caps_the_records_below_the_floor() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet = crate::testing::Fleet::in_dir_with_server(
            dir.path(),
            &[("TestOrg", &["proj"])],
            "[server]\nmore_page_cap_kb = 0\ntool_record_cap_kb = 1\n",
        )
        .expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let mut rows = transcript_rows(80);
        // Turn 23 carries a record past the 1 KB cap, inside the page below
        // the anchor.
        let big = [
            "{\"type\":\"user\",\"uuid\":\"u23\",\"session_id\":\"s1\",\
             \"message\":{\"role\":\"user\",\"content\":\"turn 23\"}}"
                .to_owned(),
            "{\"type\":\"assistant\",\"uuid\":\"a23\",\
             \"message\":{\"id\":\"m23\",\"role\":\"assistant\",\
             \"model\":\"claude-opus-5\",\
             \"content\":[{\"type\":\"text\",\"text\":\"reply 23\"}]}}"
                .to_owned(),
            format!(
                "{{\"type\":\"user\",\"uuid\":\"t23\",\"session_id\":\"s1\",\
                 \"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"tool_result\",\
                 \"tool_use_id\":\"call-23\",\"content\":\"ok\"}}]}},\
                 \"toolUseResult\":{{\"payload\":\"{}\"}}}}",
                "x".repeat(20_000),
            ),
            "{\"type\":\"result\",\"uuid\":\"r23\",\"subtype\":\"success\",\
             \"duration_ms\":1,\"duration_api_ms\":1,\"is_error\":false,\
             \"num_turns\":1,\"session_id\":\"s1\"}"
                .to_owned(),
        ];
        rows.splice(23..24, big);
        fleet
            .seed_transcript(
                "TestOrg",
                "proj",
                "orchestrator",
                &rows.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .expect("the session's transcript");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            heartbeat: Heartbeat::default(),
        };
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let cwd = state.surface.roster().cwd_for(&seat).expect("the seat's own directory");
        let below = forge_primitives::TranscriptAnchor { row: "u25".to_owned(), offset: None };
        let BelowFloor::Page(page) = rows_below_floor(&state, &seat, &cwd, Some(below), 4).await
        else {
            panic!("the transcript answers a page below the floor")
        };
        assert_eq!(
            turn_texts(&page),
            vec!["turn 21", "turn 22", "turn 23", "turn 24"],
            "the newest turns below the anchor",
        );
        let record = page
            .turns
            .iter()
            .flat_map(|turn| turn.messages.iter())
            .find(|frame| frame["uuid"] == "t23")
            .expect("the record's frame is in the page");
        assert_eq!(
            record["tool_use_result"]["omitted"], true,
            "the record is capped below the floor: {record}",
        );
    }

    /// **A page below a window whose front is a rowless frame starts at the
    /// window's oldest row.** A live conversation counts every frame the
    /// session emitted - a turn's `Result` among them - and the file counts
    /// only rows, so the window's front can sit among frames no transcript
    /// has. The walk starts from the oldest ROW the window still carries and
    /// serves the rows strictly beneath it: no row is stepped over, and a
    /// frame the file never wrote costs the walk nothing.
    #[tokio::test]
    async fn a_page_below_a_rowless_window_serves_the_rows_beneath_it() {
        // A transcript of 2,600 turns, and the live conversation of the same
        // session: every turn's row, then the `Result` frame the CLI sent and
        // never wrote.
        const TURNS: usize = 2_600;
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let rows = transcript_rows(TURNS);
        fleet
            .seed_transcript(
                "TestOrg",
                "proj",
                "orchestrator",
                &rows.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .expect("the session's transcript");
        let held = crate::transport::conversation::Held::new(
            crate::transport::conversation::Conversation::new(live_frames(TURNS), 0, 0),
        );
        assert!(
            held.lock().dropped() > 0,
            "precondition: the live conversation outgrew its window"
        );
        assert!(
            held.lock()
                .messages()
                .iter()
                .any(|message| !forge_workspace::has_a_transcript_row(message)),
            "precondition: the conversation carries frames no transcript row has",
        );
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            heartbeat: Heartbeat::default(),
        };
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let cwd = state.surface.roster().cwd_for(&seat).expect("the seat's own directory");

        let boundary = boundary_of(&held.lock()).expect("the window carries rows");
        let oldest =
            boundary.row.trim_start_matches('u').parse::<usize>().expect("a row id names its turn");
        assert!(boundary.offset.is_none(), "named by id alone, which is what the search is for");
        let BelowFloor::Page(page) = rows_below_floor(&state, &seat, &cwd, Some(boundary), 4).await
        else {
            panic!("the transcript answers a page below the window's oldest row")
        };
        assert_eq!(
            turn_texts(&page),
            (oldest - 4..oldest).map(|at| format!("turn {at}")).collect::<Vec<_>>(),
            "the rows directly beneath the window's oldest row, with no row stepped over for the \
             result frames in between",
        );
    }

    /// **A stop never lands on a result without its call.** The page below a
    /// stop serves the rows strictly older than it, so the row just beneath
    /// one is that page's newest - and a result there, with its call beneath
    /// it, would reach the fold without its call, drawn with its output
    /// nowhere. The stop steps to the next row instead, which puts that result
    /// inside the page: an overlap a client reconciles, never a cut pair.
    #[test]
    fn a_stop_never_lands_on_a_result_without_its_call() {
        // A conversation of calls and their results, one frame longer than the
        // window's cap so the drop runs and its count cut lands on a result.
        let mut frames: Vec<forge_primitives::Message> = Vec::new();
        for at in 0..4_001 {
            frames.push(calling_row(at));
            frames.push(resulting_row(at));
        }
        // One frame past the cap's edge, so the drop runs - and none of these
        // rows opens a turn, so the cut lands where the count says rather than
        // on a turn's first frame.
        frames.push(calling_row(9_999));
        let held = crate::transport::conversation::Held::new(
            crate::transport::conversation::Conversation::new(frames, 0, 0),
        );
        let window = held.lock();
        assert!(window.dropped() > 0, "precondition: the conversation outgrew its window");
        assert!(
            carries_a_result(window.messages().first().expect("a window")),
            "precondition: the count cut landed on a result row",
        );

        let boundary = boundary_of(&window).expect("the window carries rows");

        assert_eq!(
            boundary.row, "call2002",
            "the stop stepped past the result the cut landed on, so the page below carries it \
             with the call that produced it",
        );
    }

    /// **A page read from the middle of a large transcript seeks by its
    /// cursor.** The read's window reaches back a bounded number of bytes, so
    /// the span it hands back begins part-way in - and its cursor is the byte
    /// of the row it stopped at, which the page below seeks to rather than
    /// searching from the file's end again.
    #[tokio::test]
    async fn a_page_from_the_middle_of_a_large_transcript_seeks_by_its_cursor() {
        const ROWS: usize = 13_000;
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let rows = transcript_rows(ROWS);
        fleet
            .seed_transcript(
                "TestOrg",
                "proj",
                "orchestrator",
                &rows.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .expect("the session's transcript");
        let held = crate::transport::conversation::Held::new(
            crate::transport::conversation::Conversation::new(transcript_frames(ROWS), 0, 0),
        );
        assert!(held.lock().dropped() > 0, "precondition: the copy outgrew its window");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            heartbeat: Heartbeat::default(),
        };
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let cwd = state.surface.roster().cwd_for(&seat).expect("the seat's own directory");

        let boundary = boundary_of(&held.lock()).expect("the window carries rows");
        let BelowFloor::Page(page) = rows_below_floor(&state, &seat, &cwd, Some(boundary), 4).await
        else {
            panic!("a page below the floor is answered")
        };
        let cursor = page.cursor.clone().expect("a cursor the client asks below with");
        let anchor = row_cursor(&cursor).expect("a row cursor");
        assert!(anchor.offset.is_some(), "carrying the byte that row starts at, for the seek");
        let oldest =
            anchor.row.trim_start_matches('u').parse::<usize>().expect("a row id names its turn");
        assert_eq!(
            turn_texts(&page).first().map(String::as_str),
            Some(format!("turn {oldest}").as_str()),
            "the page begins at the row its cursor names",
        );

        let BelowFloor::Page(below) = rows_below_floor(&state, &seat, &cwd, Some(anchor), 4).await
        else {
            panic!("the page below it is answered too")
        };
        assert_eq!(
            turn_texts(&below).last().map(String::as_str),
            Some(format!("turn {}", oldest - 1).as_str()),
            "and the page below ends on the turn directly beneath where the first began",
        );
    }

    /// A sub-agent's frame: a row inside a `Task` call, which the file counts
    /// no row for and the row rule drops.
    fn subagent_frame(at: usize) -> forge_primitives::Message {
        serde_json::from_value(serde_json::json!({
            "type": "assistant",
            "uuid": format!("sub{at}"),
            "parent_tool_use_id": "toolu_dispatch",
            "session_id": "s1",
            "message": {
                "id": format!("msub{at}"),
                "role": "assistant",
                "model": "claude-opus-5",
                "content": [{"type": "text", "text": format!("inside the sub-agent {at}")}],
            },
        }))
        .expect("an assistant frame")
    }

    /// **A window front the file cannot name still pages.**
    ///
    /// The walk names the file one row - its boundary - and two kinds of frame
    /// carry an id the file has no row for: a row the transport FORGED for
    /// display (the delivery-failure notice), and a sub-agent's frame, which
    /// the row rule drops at the read. Naming either used to answer the read
    /// nothing, and nothing reads as the end of the history: a silent gap, on
    /// exactly the windows this walk exists for - a forged notice row IS a
    /// turn opener, so the count cut lands on one, and a running turn
    /// streaming sub-agent work leaves sub-agent frames at its front.
    #[tokio::test]
    async fn a_window_front_the_file_cannot_name_still_pages() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let seat = SessionSlot::orchestrator("TestOrg", "proj");

        // **Arm one: a forged row at the front, and a real row just under it.**
        // The seed is sized so the count cut's next landing is the frame right
        // after it (measured: the cut parks on the newest turn, then steps in
        // thousands), and the forged row is appended onto that landing - what
        // a delivery arriving mid-turn does in production.
        let mut frames = live_frames(2_600);
        frames.extend((0..999).map(result_frame));
        let conversations = crate::transport::conversation::Conversations::new();
        conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(frames, 0, 0));
        conversations.apply(
            &SessionUpdate::PeerEnvelopeAppended {
                key: seat.clone(),
                uuid: "cap-notice".to_owned(),
                wrapped: forge_workspace::WrappedPrompt {
                    id: forge_workspace::MessageId("m-1".to_owned()),
                    kind: forge_workspace::WrappedKind::DeliveryFailureNotice,
                    sender_name: "companies".to_owned(),
                    sender_org: "Busytools".to_owned(),
                    body: "target session connection lost".to_owned(),
                },
            },
            None,
        );
        let following = resulting_row(9_999);
        conversations.apply(
            &SessionUpdate::ChatAppended {
                key: seat.clone(),
                msg: following.clone(),
                source: None,
            },
            None,
        );
        for at in 0..5_000_usize {
            let window = conversations.get(&seat).expect("the seat is held");
            if row_id(window.lock().messages().first().expect("a front")).as_deref()
                == Some("cap-notice")
            {
                break;
            }
            drop(window);
            conversations.apply(
                &SessionUpdate::ChatAppended {
                    key: seat.clone(),
                    msg: result_frame(at),
                    source: None,
                },
                None,
            );
        }
        let held = conversations.get(&seat).expect("the seat is held");
        let boundary = {
            let window = held.lock();
            assert_eq!(
                row_id(window.messages().first().expect("a front")).as_deref(),
                Some("cap-notice"),
                "precondition: the count cut landed on the forged row",
            );
            boundary_of(&window).expect("the window carries a row the file has")
        };
        assert_eq!(
            boundary.row, "result9999",
            "the forged row is passed over for the first row under it the file carries",
        );

        // And the read answers a page from that boundary rather than the empty
        // one: the walk does not end where the file simply could not be asked.
        let rows = transcript_rows(2_600);
        let mut rows = rows;
        rows.push(serde_json::to_string(&following).expect("the following row as a line"));
        fleet
            .seed_transcript(
                "TestOrg",
                "proj",
                "orchestrator",
                &rows.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .expect("the session's transcript");
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(conversations),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            heartbeat: Heartbeat::default(),
        };
        let cwd = state.surface.roster().cwd_for(&seat).expect("the seat's own directory");
        let BelowFloor::Page(page) = rows_below_floor(&state, &seat, &cwd, Some(boundary), 4).await
        else {
            panic!("the transcript answers a page below a front it was named a real row for")
        };
        assert!(!page.turns.is_empty(), "and the page is not the empty one");

        // **Arm two: a sub-agent frame at the front, the running turn's own
        // shape.** A window holding no row the file carries names nothing, and
        // the read answers with the file's own newest rows - not the empty
        // page a failed search would hand back as the end of the history.
        let mut frames = live_frames(2_600);
        frames.extend((0..5_400).map(subagent_frame));
        let held = crate::transport::conversation::Held::new(
            crate::transport::conversation::Conversation::new(frames, 0, 0),
        );
        let window = held.lock();
        let front = window.messages().first().expect("a front");
        assert!(
            row_id(front).is_some_and(|id| id.starts_with("sub")),
            "precondition: the count cut landed inside the sub-agent run",
        );
        assert!(
            !forge_workspace::has_a_transcript_row(front),
            "precondition: which the file counts no row for",
        );
        assert!(
            boundary_of(&window).is_none(),
            "and the boundary passes over every such frame, naming nothing to the file: {:?}",
            boundary_of(&window),
        );
    }

    /// A row with no id at all: a user frame the wire carries without a uuid
    /// (the queued-prompt/typed-prompt shape), which no transcript row can be
    /// named by.
    fn unnameable_row() -> forge_primitives::Message {
        serde_json::from_value(serde_json::json!({
            "type": "user",
            "session_id": "s1",
            "message": {"role": "user", "content": "no id on this row"},
        }))
        .expect("a user frame")
    }

    /// Whether a frame is the fixture's uuid-less row.
    fn is_unnameable(message: &forge_primitives::Message) -> bool {
        serde_json::to_value(message)
            .ok()
            .and_then(|value| value["message"]["content"][0]["text"].as_str().map(str::to_owned))
            .as_deref()
            == Some("no id on this row")
    }

    /// **A front the file cannot be NAMED still pages to the row behind it.**
    ///
    /// A frame the file carries can still be one the file cannot be asked for:
    /// a user row the wire sent without a uuid (`row_id` is `None`) is a row
    /// the read has nothing to search by, so naming it answers nothing - and
    /// nothing reads as the end of the history. The boundary must step past it
    /// to the first row that is both carried AND namable, rather than falling
    /// all the way to the file's newest rows - which a client already holds,
    /// so the answer is a redundant page instead of the one under the front.
    #[tokio::test]
    async fn a_front_the_file_cannot_be_named_by_still_pages_to_the_row_behind_it() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let seat = SessionSlot::orchestrator("TestOrg", "proj");

        // The seed sizes the count cut's next landing for the first append,
        // the same construction the forged-row arm uses.
        let mut frames = live_frames(2_600);
        frames.extend((0..999).map(result_frame));
        let conversations = crate::transport::conversation::Conversations::new();
        conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(frames, 0, 0));
        conversations.apply(
            &SessionUpdate::ChatAppended { key: seat.clone(), msg: unnameable_row(), source: None },
            None,
        );
        conversations.apply(
            &SessionUpdate::ChatAppended {
                key: seat.clone(),
                msg: resulting_row(9_999),
                source: None,
            },
            None,
        );
        for at in 0..5_000_usize {
            let window = conversations.get(&seat).expect("the seat is held");
            let front = window.lock().messages().first().cloned().expect("a front");
            if is_unnameable(&front) {
                break;
            }
            conversations.apply(
                &SessionUpdate::ChatAppended {
                    key: seat.clone(),
                    msg: result_frame(at),
                    source: None,
                },
                None,
            );
        }
        let held = conversations.get(&seat).expect("the seat is held");
        let window = held.lock();
        let front = window.messages().first().expect("a front");
        assert!(
            is_unnameable(front),
            "precondition: the count cut landed on the row with no id ({:?})",
            row_id(front),
        );
        let boundary = boundary_of(&window);
        assert_eq!(
            boundary.as_ref().map(|anchor| anchor.row.as_str()),
            Some("result9999"),
            "the boundary names the first row behind the front that the file both carries and can \
             be asked for: {boundary:?}",
        );
    }

    /// **A walk down a transcript holds the paging contract.** Each page's
    /// cursor is the byte of the row it stopped at, the page below seeks to
    /// it, and the walk keeps descending through the result frames the file
    /// never wrote until the transcript's own first row ends it.
    ///
    /// **Support rather than a regression pin**: the wire contract allows
    /// adjacent pages to overlap, so the assertions here are order, descent
    /// and coverage - and they pass against the shape this replaced. What a
    /// regression in the numbering would break is a page served above its own
    /// floor or a gap between pages, and both show here.
    #[tokio::test]
    async fn a_walk_below_the_floor_reaches_the_transcripts_start() {
        const TURNS: usize = 2_600;
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet =
            crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])]).expect("a fleet");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        let rows = transcript_rows(TURNS);
        fleet
            .seed_transcript(
                "TestOrg",
                "proj",
                "orchestrator",
                &rows.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .expect("the session's transcript");
        let held = crate::transport::conversation::Held::new(
            crate::transport::conversation::Conversation::new(live_frames(TURNS), 0, 0),
        );
        assert!(
            held.lock()
                .messages()
                .iter()
                .any(|message| !forge_workspace::has_a_transcript_row(message)),
            "precondition: the walk crosses frames with no row",
        );
        let state = TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::new()),
            live: Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            heartbeat: Heartbeat::default(),
        };
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let cwd = state.surface.roster().cwd_for(&seat).expect("the seat's own directory");

        let mut below = Some(boundary_of(&held.lock()).expect("the window carries rows"));
        let mut pages = 0_usize;
        // **Every page, kept in the order the walk served them** (newest
        // first). The wire contract lets adjacent pages OVERLAP - a page may
        // repeat a turn the one above it drew - but never leave a hole, so the
        // walk is checked on order, descent and coverage rather than on a
        // turn appearing exactly once.
        let mut served: Vec<Vec<usize>> = Vec::new();
        loop {
            let BelowFloor::Page(page) = rows_below_floor(&state, &seat, &cwd, below, 20).await
            else {
                panic!("the walk's page {pages} is answered from the transcript");
            };
            let texts = turn_texts(&page);
            assert!(!texts.is_empty(), "the walk's page {pages} holds turns");
            // **Each page reads in conversation order.** A page whose turns
            // arrived out of order shows here.
            let numbers: Vec<usize> = texts
                .iter()
                .map(|text| text.trim_start_matches("turn ").parse().expect("a turn's own number"))
                .collect();
            assert!(
                numbers.windows(2).all(|pair| pair[0] < pair[1]),
                "the walk's page {pages} ascends: {numbers:?}",
            );
            // **No hole between one page and the page below it**: the next
            // page's newest turn is at or above the one this page drew, and
            // its oldest is below it - overlap is allowed, a gap is not.
            if let Some(previous) = served.last() {
                // Within a page the turns ascend: its first is the oldest.
                let prev_oldest = *previous.first().unwrap_or(&0);
                let next_newest = *numbers.last().unwrap_or(&0);
                assert!(
                    next_newest + 1 >= prev_oldest,
                    "page {pages} leaves no hole below the page above: {previous:?} then \
                     {numbers:?}",
                );
                assert!(
                    next_newest < prev_oldest,
                    "page {pages} sits below the page above: {previous:?} then {numbers:?}",
                );
            }
            pages += 1;
            assert!(pages < 200, "the walk reached the transcript's beginning");
            served.push(numbers);
            match page.cursor.as_deref().and_then(row_cursor) {
                Some(next) => below = Some(next),
                None => break,
            }
        }
        assert_eq!(
            served.last().and_then(|page| page.first()).copied(),
            Some(0),
            "and the last page it served runs down to the transcript's own first turn",
        );
        // **The window and the pages together cover the transcript's turns.**
        // Every turn the file holds appears in the walk at least once; a turn
        // never served is the hole this test exists for.
        let messages = state.surface.conversation(&seat, &cwd).messages;
        let rendered = crate::transcript::render(&messages, false);
        let expected: Vec<usize> = turn_texts(&crate::transport::wire::Page {
            turns: crate::transport::wire::all_turns(&messages, &rendered),
            cursor: None,
        })
        .iter()
        .map(|text| text.trim_start_matches("turn ").parse().expect("a turn's own number"))
        .collect();
        let window = held.lock();
        let window_numbers: Vec<usize> = turn_texts(&crate::transport::wire::Page {
            turns: crate::transport::wire::all_turns(
                window.messages(),
                &crate::transcript::render(window.messages(), false),
            ),
            cursor: None,
        })
        .iter()
        .map(|text| text.trim_start_matches("turn ").parse().expect("a turn's own number"))
        .collect();
        drop(window);
        let served: std::collections::HashSet<usize> =
            served.into_iter().flatten().chain(window_numbers).collect();
        for turn in &expected {
            assert!(served.contains(turn), "the walk serves turn {turn}");
        }
    }

    /// A connection's far end over two channels: what the test sends, and
    /// what the server writes back.
    struct Peer {
        inbound: mpsc::UnboundedReceiver<Message>,
        outbound: mpsc::UnboundedSender<Message>,
    }

    impl futures_util::Stream for Peer {
        type Item = Result<Message, axum::Error>;
        fn poll_next(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            self.inbound.poll_recv(cx).map(|item| item.map(Ok))
        }
    }

    impl futures_util::Sink<Message> for Peer {
        type Error = axum::Error;
        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn start_send(self: std::pin::Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
            let _ = self.outbound.send(item);
            Ok(())
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// One connection driven over channels: what the test sends, the frames
    /// the server wrote, and the driver's own handle.
    struct Driven {
        to_server: mpsc::UnboundedSender<Message>,
        written: Arc<Mutex<Vec<ServerMessage>>>,
        driven: tokio::task::JoinHandle<anyhow::Result<()>>,
        /// The watchdog's clock this connection runs against, so a test can
        /// read what a wedge would report without capturing the log.
        progress: Arc<Progress>,
    }

    fn connection(state: &Arc<TransportState>) -> Driven {
        let (to_server, inbound) = mpsc::unbounded_channel();
        let (outbound, mut from_server) = mpsc::unbounded_channel();
        // **The clock is made here, not in the task**, so a test can read what
        // a wedge would report without capturing the log.
        let progress = Arc::new(Progress::new());
        let peer = ClientSocket::new(Peer { inbound, outbound }, false, Arc::clone(&progress));
        let written = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&written);
        // The frames are recorded rather than dropped, so a test can wait on
        // the answer a message actually produces.
        tokio::spawn(async move {
            while let Some(Message::Text(text)) = from_server.recv().await {
                if let Ok(message) = serde_json::from_str::<ServerMessage>(&text) {
                    seen.lock().expect("the frame log").push(message);
                }
            }
        });
        let state = Arc::clone(state);
        // **The transport's own settings channel, as production wires it**: a
        // reload publishes a document and the connection hears it here. A
        // private channel would make every settings-driven path untestable.
        let sent_settings = state.settings.borrow().clone();
        let watched_progress = Arc::clone(&progress);
        // The production path rather than `drive` alone: the teardown these
        // tests assert on runs in `finish`, which a bare `drive` never calls.
        let driven = tokio::spawn(async move {
            let receiver = state.settings.subscribe();
            let mut peer = peer;
            supervise(
                &mut peer,
                &state,
                attached_from(),
                mint_connection_id(),
                receiver,
                sent_settings,
                &watched_progress,
            )
            .await
        });
        Driven { to_server, written, driven, progress }
    }

    /// Move the paused clock on and let the tasks take what it fired.
    /// **`tokio::time::advance` moves the clock without yielding**, so a
    /// timer left unpolled would collapse into the next task run and a
    /// heartbeat mid-stall would never be seen on its own.
    async fn advance_and_settle(by: Duration) {
        tokio::time::advance(by).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    }

    /// Wait until `condition` holds, or fail the test with `why`.
    ///
    /// **The deadline is the wall clock, not tokio's.** A paused runtime does
    /// not advance its own clock while the loop is always ready, so a
    /// `tokio::time::timeout` here never fires and a condition that never
    /// holds hangs to the runner's kill. Five wall-clock seconds is the bound
    /// the non-paused tests always had, and it holds under the paused clock
    /// too.
    async fn until(condition: impl Fn() -> bool, why: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(std::time::Instant::now() < deadline, "{why}");
            tokio::task::yield_now().await;
        }
    }

    fn home_snapshots(written: &Arc<Mutex<Vec<ServerMessage>>>) -> usize {
        written
            .lock()
            .expect("the frame log")
            .iter()
            .filter(|frame| matches!(frame, ServerMessage::Snapshot { subject: Subject::Home, .. }))
            .count()
    }

    /// Subscribe the home and wait for its first read.
    async fn subscribed_home(
        to_server: &mpsc::UnboundedSender<Message>,
        written: &Arc<Mutex<Vec<ServerMessage>>>,
    ) {
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Home,
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the message goes");
        until(|| home_snapshots(written) == 1, "the home's first read").await;
    }

    /// Subscribe the home AGAIN as an ordering barrier: one socket is handled
    /// in order, so any frame written before this ask is written before its
    /// answer - which lets a test assert an ABSENCE without a sleep.
    async fn subscribed_home_again(
        to_server: &mpsc::UnboundedSender<Message>,
        written: &Arc<Mutex<Vec<ServerMessage>>>,
    ) -> serde_json::Value {
        let before = home_snapshots(written);
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Home,
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the message goes");
        until(|| home_snapshots(written) == before + 1, "the barrier home read").await;
        // **The barrier's own snapshot is the state to assert from**: the
        // frame count can catch an intermediate read, the answer cannot.
        written
            .lock()
            .expect("the frame log")
            .iter()
            .rev()
            .find_map(|frame| match frame {
                ServerMessage::Snapshot { subject: Subject::Home, data, .. } => Some(data.clone()),
                _ => None,
            })
            .expect("the barrier's home snapshot")
    }

    /// Whether a seat's snapshot has been written.
    fn seat_read(written: &Arc<Mutex<Vec<ServerMessage>>>) -> bool {
        written.lock().expect("the frame log").iter().any(|frame| {
            matches!(frame, ServerMessage::Snapshot { subject: Subject::Session(_), .. })
        })
    }

    /// A turn finished on a seat nothing is attached to: the diamond.
    fn arm_diamond(state: &Arc<TransportState>, slot: &SessionSlot) {
        let result = serde_json::from_value(serde_json::json!({
            "type": "result",
            "subtype": "success",
            "duration_ms": 1,
            "duration_api_ms": 1,
            "is_error": false,
            "num_turns": 1,
            "session_id": "s",
        }))
        .expect("a result message");
        Live::lock(&state.live).apply(&SessionUpdate::ChatAppended {
            key: slot.clone(),
            msg: result,
            source: None,
        });
    }

    fn showing(to_server: &mpsc::UnboundedSender<Message>, seat: Option<SessionSlot>) {
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Showing { seat })
                    .expect("the showing encodes")
                    .into(),
            ))
            .expect("the message goes");
    }

    fn subscribed(to_server: &mpsc::UnboundedSender<Message>, slot: &SessionSlot) {
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Session(slot.clone()),
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the message goes");
    }

    fn orchestrator() -> SessionSlot {
        SessionSlot::orchestrator("TestOrg", "proj")
    }

    /// **A reloaded cron row carries its block, not just the prompt.** A
    /// fired prompt's row is replayed from a transcript after a reload, where
    /// the delivery frame is long gone - so the row itself carries the
    /// schedule the dispatch recorded, and every read that serves it says so:
    /// the subscribe's record, a `more` page cut from the window, and a page
    /// below the window's floor cut from the file (#3001).
    #[tokio::test]
    async fn a_seat_read_carries_the_cron_block_its_row_drew() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        // The pairing is written before the fleet opens the store, as a fire
        // would have left it while this seat ran.
        let app_support = dir.path().join("app-support");
        std::fs::create_dir_all(&app_support).expect("app-support");
        {
            // The fleet opens this config dir's own store; seed the same path.
            let db_path = forge_workspace::store::path_for(&app_support, dir.path());
            std::fs::create_dir_all(db_path.parent().expect("stores/")).expect("stores/");
            let db = forge_workspace::store::Db::open(&db_path).expect("open db");
            forge_workspace::store::cron_names::put(
                &db,
                "p-cron",
                &forge_primitives::cron::CronName {
                    cron_id: "c1".to_owned(),
                    description: Some("Morning summary".to_owned()),
                },
                std::time::SystemTime::now(),
            )
            .expect("write the pairing");
        }
        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        // Two rows, so a walk can ask BELOW the second and get a page whose
        // span holds the fired prompt: the below-floor answer is its own read
        // site and carries the block too. The prose is the RAW prompt, which
        // is what the transcript records.
        let cron_row = r#"{"type":"user","uuid":"p-cron","message":{"role":"user","content":[{"type":"text","text":"summarise overnight CI"}]}}"#;
        let after_row = r#"{"type":"assistant","uuid":"a-after","message":{"id":"m-after","role":"assistant","model":"claude-opus-5","content":[{"type":"text","text":"done"}]}}"#;
        fleet
            .seed_transcript("TestOrg", "proj", "orchestrator", &[cron_row, after_row])
            .expect("the fired prompt's row and the one after it");
        // The byte the second row starts at: the first row and its newline.
        let below_the_second_row = format!("r:{}:a-after", cron_row.len() + 1);
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        // **No held copy is pre-inserted.** The subscribe's record seeds
        // through `seed_from_transcript` -> `ViewSurface::conversation`, which
        // is the production read this case exists for: a test that inserted
        // the copy itself would pass with the production attach deleted.
        let slot = orchestrator();
        let Driven { to_server, written, driven, .. } = connection(&state);

        subscribed(&to_server, &slot);
        until(
            || {
                written.lock().expect("the frame log").iter().any(|frame| {
                    let ServerMessage::Snapshot { subject: Subject::Session(read), data, .. } =
                        frame
                    else {
                        return false;
                    };
                    read == &slot
                        && data.pointer("/conversation/turns/0/messages/0/cron")
                            == Some(&serde_json::json!({
                                "cron_id": "c1",
                                "description": "Morning summary",
                            }))
                        && data
                            .pointer("/conversation/turns/0/messages/0/message/content/0/text")
                            .and_then(serde_json::Value::as_str)
                            == Some("summarise overnight CI")
                })
            },
            "the record carrying the block on its fired prompt's row",
        )
        .await;

        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::More {
                    conversation: slot.clone(),
                    before: None,
                    turns: 5,
                })
                .expect("the ask encodes")
                .into(),
            ))
            .expect("the ask goes");
        until(
            || {
                written.lock().expect("the frame log").iter().any(|frame| {
                    matches!(
                        frame,
                        ServerMessage::Page { turns, .. }
                            if turns.iter().flat_map(|turn| turn.messages.iter()).any(|frame| {
                                frame.get("uuid").and_then(serde_json::Value::as_str)
                                    == Some("p-cron")
                                    && frame.get("cron")
                                        == Some(&serde_json::json!({
                                            "cron_id": "c1",
                                            "description": "Morning summary",
                                        }))
                            })
                    )
                })
            },
            "the page carrying the block on its fired prompt's row",
        )
        .await;

        // **The below-floor answer is its own read site.** A walk past the
        // held window is cut from the transcript, and the block rides that
        // row the same way (#3001).
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::More {
                    conversation: slot.clone(),
                    before: Some(below_the_second_row),
                    turns: 5,
                })
                .expect("the ask encodes")
                .into(),
            ))
            .expect("the walk's ask goes");
        until(
            || {
                let frames = written.lock().expect("the frame log");
                let pages: Vec<&ServerMessage> = frames
                    .iter()
                    .filter(|frame| matches!(frame, ServerMessage::Page { .. }))
                    .collect();
                pages.len() >= 2
                    && matches!(
                        pages.last(),
                        Some(ServerMessage::Page { turns, .. })
                            if turns.iter().flat_map(|turn| turn.messages.iter()).any(|frame| {
                                frame.get("uuid").and_then(serde_json::Value::as_str)
                                    == Some("p-cron")
                                    && frame.get("cron")
                                        == Some(&serde_json::json!({
                                            "cron_id": "c1",
                                            "description": "Morning summary",
                                        }))
                            })
                    )
            },
            "the below-floor page carrying the block, with the fired row in its span",
        )
        .await;

        drop(to_server);
        let _ = driven.await;
    }

    /// **The re-key and the attach agree on the id.** A prompt the CLI pressed
    /// into a running turn replays under an id the CLI minted; the read
    /// re-keys it to the prompt's own id and the attach then finds the block.
    /// The two steps run in that order on the production seed, so a skipped
    /// re-key or an attach ahead of it loses the row.
    #[tokio::test]
    async fn a_rekeyed_row_keeps_its_cron_block() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let app_support = dir.path().join("app-support");
        std::fs::create_dir_all(&app_support).expect("app-support");
        {
            let db_path = forge_workspace::store::path_for(&app_support, dir.path());
            std::fs::create_dir_all(db_path.parent().expect("stores/")).expect("stores/");
            let db = forge_workspace::store::Db::open(&db_path).expect("open db");
            forge_workspace::store::cron_names::put(
                &db,
                "forge_prompt_cron_2",
                &forge_primitives::cron::CronName {
                    cron_id: "c2".to_owned(),
                    description: Some("Nightly sweep".to_owned()),
                },
                std::time::SystemTime::now(),
            )
            .expect("write the pairing");
        }
        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        // The row the CLI persisted: its own id, the prompt's words.
        let cli_row = r#"{"type":"user","uuid":"cli-own-id","message":{"role":"user","content":[{"type":"text","text":"the absorbed sweep"}]}}"#;
        fleet
            .seed_transcript("TestOrg", "proj", "orchestrator", &[cli_row])
            .expect("the CLI's own row");
        // This process drew the prompt under its own id, so the read re-keys
        // the row before the attach looks it up.
        fleet.workspace().seed_test_delivered_prompts(
            &orchestrator(),
            &[("forge_prompt_cron_2", "the absorbed sweep")],
        );
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let slot = orchestrator();
        let Driven { to_server, written, driven, .. } = connection(&state);

        subscribed(&to_server, &slot);
        until(
            || {
                written.lock().expect("the frame log").iter().any(|frame| {
                    let ServerMessage::Snapshot { subject: Subject::Session(read), data, .. } =
                        frame
                    else {
                        return false;
                    };
                    read == &slot
                        && data.pointer("/conversation/turns/0/messages/0/uuid")
                            == Some(&serde_json::json!("forge_prompt_cron_2"))
                        && data.pointer("/conversation/turns/0/messages/0/cron")
                            == Some(&serde_json::json!({
                                "cron_id": "c2",
                                "description": "Nightly sweep",
                            }))
                })
            },
            "the re-keyed row carrying the block its prompt id names",
        )
        .await;

        drop(to_server);
        let _ = driven.await;
    }

    /// **An absorbed fire's queued row carries the block too.** The CLI writes
    /// the prompt as an `attachment`/`queued_command` row under an id it
    /// minted, with the prompt forge sent kept in `source_uuid`, and serves it
    /// at the `queue-operation remove` row that says the turn took it. No
    /// re-key applies, so the attach must read `source_uuid` or this row loses
    /// its block on every read once the delivery log no longer reaches it.
    #[tokio::test]
    async fn a_queued_row_carries_its_cron_block() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let app_support = dir.path().join("app-support");
        std::fs::create_dir_all(&app_support).expect("app-support");
        {
            let db_path = forge_workspace::store::path_for(&app_support, dir.path());
            std::fs::create_dir_all(db_path.parent().expect("stores/")).expect("stores/");
            let db = forge_workspace::store::Db::open(&db_path).expect("open db");
            forge_workspace::store::cron_names::put(
                &db,
                "forge_prompt_cron_3",
                &forge_primitives::cron::CronName {
                    cron_id: "c3".to_owned(),
                    description: Some("Morning summary".to_owned()),
                },
                std::time::SystemTime::now(),
            )
            .expect("write the pairing");
        }
        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        let queued_row = r#"{"type":"attachment","uuid":"cli-queued-row","attachment":{"type":"queued_command","prompt":"the absorbed sweep","commandMode":"prompt","source_uuid":"forge_prompt_cron_3"}}"#;
        let taken_row = r#"{"type":"queue-operation","operation":"remove","reason":"absorbed_mid_turn","timestamp":"2026-11-29T03:00:10.000Z","sessionId":"s1","content":"the absorbed sweep"}"#;
        fleet
            .seed_transcript("TestOrg", "proj", "orchestrator", &[queued_row, taken_row])
            .expect("the queued attachment row and the start that serves it");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let slot = orchestrator();
        let Driven { to_server, written, driven, .. } = connection(&state);

        subscribed(&to_server, &slot);
        until(
            || {
                written.lock().expect("the frame log").iter().any(|frame| {
                    let ServerMessage::Snapshot { subject: Subject::Session(read), data, .. } =
                        frame
                    else {
                        return false;
                    };
                    read == &slot
                        && data.pointer("/conversation/turns/0/messages/0/cron")
                            == Some(&serde_json::json!({
                                "cron_id": "c3",
                                "description": "Morning summary",
                            }))
                        && data.pointer("/conversation/turns/0/messages/0/message/content/0/type")
                            == Some(&serde_json::json!("queued_command"))
                })
            },
            "the queued row carrying the block its source_uuid names",
        )
        .await;

        drop(to_server);
        let _ = driven.await;
    }

    /// **The subscription is not the showing.** A seat a client merely listens
    /// to spends nothing; the reader opening it is what spends.
    #[tokio::test]
    async fn subscribing_a_seat_does_not_attach_it_and_showing_it_does() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let slot = orchestrator();
        let Driven { to_server, written, driven, .. } = connection(&state);

        subscribed(&to_server, &slot);
        until(
            || {
                written
                    .lock()
                    .expect("the frame log")
                    .iter()
                    .any(|frame| matches!(frame, ServerMessage::Snapshot { .. }))
            },
            "the subscribe's snapshot",
        )
        .await;
        assert!(
            !Live::lock(&state.live).is_attached(&slot),
            "a subscribe attached the seat, so it spends marks nobody looked at",
        );

        showing(&to_server, Some(slot.clone()));
        until(|| Live::lock(&state.live).is_attached(&slot), "showing the seat to attach it").await;

        showing(&to_server, None);
        until(|| !Live::lock(&state.live).is_attached(&slot), "showing nothing to detach it").await;

        drop(to_server);
        let _ = driven.await;
    }

    /// **The same showing twice is a no-op.** It is a state assertion, not an
    /// event: the second frame must not spend a second mark nor re-encode
    /// the home a connection already holds.
    #[tokio::test]
    async fn showing_the_same_seat_twice_is_a_no_op() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let slot = orchestrator();
        let Driven { to_server, written, driven, .. } = connection(&state);
        subscribed_home(&to_server, &written).await;
        subscribed(&to_server, &slot);
        until(|| seat_read(&written), "the seat's snapshot").await;

        showing(&to_server, Some(slot.clone()));
        until(
            || Live::lock(&state.live).is_attached(&slot),
            "the first showing to attach the seat",
        )
        .await;

        // **A DEATH armed BETWEEN the two showings is what makes this
        // discriminating.** `failed_turn_at` cannot: `detach` stamps
        // `seen_failed` itself, wiping the failure a re-spend would read, so
        // the repeat would find nothing either way. A death is spent only by
        // `seat_shown`, which `detach` leaves alone - so with the early
        // return deleted the repeat attaches, spends the death and re-encodes
        // the home.
        fleet.workspace().record_death_for_test(
            &slot,
            "dead-occupant",
            "the claude subprocess closed its output stream",
        );

        showing(&to_server, Some(slot.clone()));
        // A second home read is the barrier: one socket is handled in order,
        // so a home frame the repeat produced would be written before this
        // answer. The count is the initial read plus the barrier's own.
        subscribed_home_again(&to_server, &written).await;
        assert_eq!(
            home_snapshots(&written),
            2,
            "a repeat showing spent the failure mark and re-encoded the home",
        );
        assert!(Live::lock(&state.live).is_attached(&slot), "the seat was detached");

        drop(to_server);
        let _ = driven.await;
    }

    /// **A showing with no subscribe to pair it with spends nothing.** A page
    /// whose route effect runs before its mount sends `showing` first, so the
    /// showing is remembered; the subscribe that completes the pair is what
    /// attaches, once.
    #[tokio::test]
    async fn a_showing_before_its_subscribe_spends_when_the_subscribe_lands() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let slot = orchestrator();
        // **A mark is drawn on a row**, so the seat needs an agent: the home
        // lists a project's agents, and a seat nothing has started is not
        // among them - its diamond would have nowhere to appear.
        fleet.install_agent("TestOrg", "proj", "orchestrator");
        let Driven { to_server, written, driven, .. } = connection(&state);
        subscribed_home(&to_server, &written).await;
        arm_diamond(&state, &slot);

        showing(&to_server, Some(slot.clone()));
        // The barrier proves the showing spent nothing BEFORE the seat's own
        // subscribe completes the pair: a home frame it produced would be
        // written ahead of this answer on the same socket, and the answer's
        // own `unseen` says whether the diamond is still armed.
        let barrier = subscribed_home_again(&to_server, &written).await;
        assert!(
            !Live::lock(&state.live).is_attached(&slot),
            "a showing for an unwatched seat attached it",
        );
        assert!(
            barrier["unseen"].as_array().is_some_and(|unseen| {
                unseen
                    .iter()
                    .any(|held| held["label"] == "orchestrator" && held["project"] == "proj")
            }),
            "a showing with no read served spent the diamond: {barrier}",
        );

        subscribed(&to_server, &slot);
        until(|| seat_read(&written), "the seat's snapshot").await;
        until(
            || Live::lock(&state.live).is_attached(&slot),
            "the subscribe completing the pair to attach it",
        )
        .await;
        // **The spent mark crosses as a patch, not a re-sent home.** The
        // barrier's own answer is the base; what follows it is the diff.
        until(
            || !patches_of(&written, &Subject::Home).is_empty(),
            "the home patch a spent mark owes",
        )
        .await;
        let patches = patches_of(&written, &Subject::Home);
        assert_eq!(
            patches[0].1.get("unseen"),
            Some(&serde_json::json!([])),
            "the patch carries the diamond's clearing",
        );
        assert_eq!(home_snapshots(&written), 2, "and no third whole home record followed it");

        drop(to_server);
        let _ = driven.await;
    }

    /// **A connection closing lets go of what it SHOWED, and only that.** Two
    /// connections on one seat: one shows it, the other merely subscribes.
    /// The subscriber's close must not detach the seat the first is watching.
    #[tokio::test]
    async fn a_close_detaches_only_the_seat_that_connection_showed() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let slot = orchestrator();

        let Driven { to_server: first, written: first_written, driven: first_driven, .. } =
            connection(&state);
        // A page subscribes the seat it draws and says it is showing it: the
        // pair is what spends, and only the connection holding both attaches.
        subscribed(&first, &slot);
        until(
            || {
                first_written
                    .lock()
                    .expect("the frame log")
                    .iter()
                    .any(|frame| matches!(frame, ServerMessage::Snapshot { .. }))
            },
            "the first connection's snapshot",
        )
        .await;
        showing(&first, Some(slot.clone()));
        until(
            || Live::lock(&state.live).is_attached(&slot),
            "the first connection to show the seat",
        )
        .await;

        let Driven { to_server: second, written: second_written, driven: second_driven, .. } =
            connection(&state);
        subscribed(&second, &slot);
        until(
            || {
                second_written
                    .lock()
                    .expect("the frame log")
                    .iter()
                    .any(|frame| matches!(frame, ServerMessage::Snapshot { .. }))
            },
            "the second connection's snapshot",
        )
        .await;

        drop(second);
        let _ = second_driven.await;
        assert!(
            Live::lock(&state.live).is_attached(&slot),
            "a subscriber's close detached a seat another connection is showing",
        );

        drop(first);
        let _ = first_driven.await;
        assert!(
            !Live::lock(&state.live).is_attached(&slot),
            "the showing connection's close did not let the seat go",
        );
    }

    /// **A connection that switched seats lets each go once.** Two
    /// connections show one seat, one switches away and then closes: the
    /// seat is still the other's, so the switch's detach must not be
    /// repeated at teardown.
    #[tokio::test]
    async fn a_connection_that_switched_seats_does_not_detach_the_old_one_twice() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let first = orchestrator();
        let second = SessionSlot::thread("TestOrg", "proj", "w1");
        // Both seats have to be answerable, because a showing only spends
        // once its seat is actually watched - and a refused subscribe never
        // watches one. A thread needs its fleet row as well as an agent: the
        // roster resolves its cwd from the live thread entry.
        fleet.install_agent("TestOrg", "proj", "orchestrator");
        fleet.add_worker("TestOrg", "proj", "w1").expect("the thread row");
        fleet.install_agent("TestOrg", "proj", "w1");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));

        let Driven { to_server, written, driven, .. } = connection(&state);
        let Driven { to_server: other, written: other_written, driven: other_driven, .. } =
            connection(&state);
        // Each page watches the seat it draws; the showing is the other half.
        subscribed(&to_server, &first);
        subscribed(&other, &first);
        until(
            || {
                [&written, &other_written].iter().all(|log| {
                    log.lock()
                        .expect("the frame log")
                        .iter()
                        .any(|frame| matches!(frame, ServerMessage::Snapshot { .. }))
                })
            },
            "both connections' snapshots",
        )
        .await;
        showing(&to_server, Some(first.clone()));
        showing(&other, Some(first.clone()));
        until(
            || Live::lock(&state.live).is_attached(&first),
            "both connections to show the first seat",
        )
        .await;

        subscribed(&to_server, &second);
        showing(&to_server, Some(second.clone()));
        until(
            || Live::lock(&state.live).is_attached(&second),
            "the switch to show the second seat",
        )
        .await;
        assert!(
            Live::lock(&state.live).is_attached(&first),
            "the switch detached the seat the other connection still shows",
        );

        drop(to_server);
        let _ = driven.await;
        assert!(
            Live::lock(&state.live).is_attached(&first),
            "the close detached the seat the connection had already left",
        );
        assert!(
            !Live::lock(&state.live).is_attached(&second),
            "the close did not let go of the seat the connection showed",
        );

        drop(other);
        let _ = other_driven.await;
    }

    /// A fleet that never answers: an attach parks (the wedge) and a detach
    /// parks (the teardown's own hang).
    #[derive(Default)]
    struct StalledDetach {
        detaches: std::sync::atomic::AtomicUsize,
        /// Set once an attach has parked, so the test knows the connection is
        /// wedged in it.
        attach_entered: std::sync::atomic::AtomicBool,
        /// Lets a test release a parked attach. Nothing notifies it in the
        /// wedge tests, so a park there stands for ever.
        released: tokio::sync::Notify,
        /// Whether a detach answers instead of parking. The wedge tests need
        /// it to park; a test that releases an attach needs the refusal's own
        /// detach to return so the read half comes back.
        detach_answers: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl forge_workspace::browser::BrowserHost for StalledDetach {
        async fn call(
            &self,
            _seat: &SessionSlot,
            _tool: &str,
            _args: serde_json::Value,
        ) -> Result<Vec<forge_primitives::browser::BrowserPart>, String> {
            Err("no fleet here".to_owned())
        }

        async fn attach(
            &self,
            _viewer: u64,
            _seat: &SessionSlot,
            _tab: Option<u16>,
        ) -> Result<BrowserAttachment, String> {
            self.attach_entered.store(true, Ordering::Relaxed);
            self.released.notified().await;
            Err("no fleet here".to_owned())
        }

        async fn detach(&self, _viewer: u64) {
            self.detaches.fetch_add(1, Ordering::Relaxed);
            if self.detach_answers.load(Ordering::Relaxed) {
                return;
            }
            // A host whose driver is gone never answers, and the connection
            // must not wait on it for ever.
            std::future::pending::<()>().await;
        }

        async fn input(
            &self,
            _profile: &str,
            _tab: u16,
            _viewer: u64,
            _seq: u64,
            _event: &forge_primitives::browser::BrowserInputEvent,
        ) -> Result<(), String> {
            Err("no fleet here".to_owned())
        }

        async fn answer_files(
            &self,
            _profile: &str,
            _tab: u16,
            _id: u64,
            _files: Vec<forge_primitives::browser::BrowserUpload>,
        ) -> Result<(), String> {
            Err("no fleet here".to_owned())
        }

        async fn take_control(
            &self,
            _profile: &str,
            _tab: u16,
            _viewer: u64,
        ) -> Result<(), String> {
            Err("no fleet here".to_owned())
        }

        async fn resize(
            &self,
            _profile: &str,
            _tab: u16,
            _viewer: u64,
            _width: u32,
            _height: u32,
            _scale: f64,
        ) {
        }

        async fn release_control(&self, _profile: &str, _tab: u16, _viewer: u64) {}

        async fn nav(
            &self,
            _profile: &str,
            _tab: u16,
            _viewer: u64,
            _back: bool,
        ) -> Result<forge_primitives::browser::BrowserNavState, String> {
            Err("no fleet here".to_owned())
        }

        async fn nav_state(
            &self,
            _profile: &str,
            _tab: u16,
        ) -> Option<forge_primitives::browser::BrowserNavState> {
            None
        }

        async fn tabs(
            &self,
            _seat: &SessionSlot,
        ) -> Result<forge_primitives::browser::BrowserTabList, String> {
            Err("no fleet here".to_owned())
        }

        async fn tab_stream(
            &self,
            _seat: &SessionSlot,
        ) -> Result<tokio::sync::watch::Receiver<forge_primitives::browser::BrowserTabList>, String>
        {
            Err("no fleet here".to_owned())
        }

        async fn sweep_sessions(&self, _seats: &[SessionSlot], _generation: u64) {}

        async fn replace_seat(&self, _seat: &SessionSlot) {}

        fn session_ended(&self, _seat: &SessionSlot) {}

        async fn hand_off_started(
            &self,
            _seat: &SessionSlot,
            _target: &str,
        ) -> Result<u16, String> {
            Err("no fleet here".to_owned())
        }

        async fn hand_off_finished(&self, _seat: &SessionSlot, _tab: u16) {}

        async fn warm(&self, _seat: &SessionSlot) {}

        async fn stop(&self) -> Vec<String> {
            Vec::new()
        }
    }

    /// **An ending names how the connection went**, so a teardown record can
    /// say whether it ran for a wedge, a vanished peer or a clean close. A
    /// reap reported as `closed` hid every vanished peer behind an ordinary
    /// goodbye.
    #[test]
    fn an_ending_names_how_the_connection_went() {
        assert_eq!(ending(&Ok(())), "closed");
        assert_eq!(ending(&Err(anyhow::Error::new(PeerVanished))), "vanished");
        assert_eq!(
            ending(&Err(anyhow::Error::new(WedgeStalled {
                bound: WRITE_BOUND,
                silent: WRITE_BOUND,
            }))),
            "wedged",
        );
        assert_eq!(ending(&Err(anyhow::anyhow!("a socket error"))), "error");
    }

    /// **A wedge cannot be undone by its own teardown.** The host that wedges
    /// the connection is the one whose detach can stall, and the detach runs
    /// in `finish` after the future is gone: unbounded, the task would
    /// outlive the reap and hold every mark the teardown releases. This is
    /// that intersection - a wedge whose detach also stalls - and the
    /// connection task must still end inside two write bounds: one for the
    /// wedge, one for the detach.
    #[tokio::test(start_paused = true)]
    async fn a_wedged_connection_whose_detach_stalls_still_ends() {
        let (written, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let host = Arc::new(StalledDetach::default());
        fleet.workspace().install_browser_host(
            Arc::clone(&host) as Arc<dyn forge_workspace::browser::BrowserHost>
        );
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()).with_heartbeat(
            crate::transport::Heartbeat {
                every: Duration::from_millis(20),
                dead: Duration::from_secs(30),
                wedge: Duration::from_millis(200),
            },
        ));
        let Driven { to_server, driven, progress, .. } = connection(&state);

        // The seat on screen before the wedge, so the record can be held to
        // naming it: a wedge that named no seat would leave a reader with a
        // connection number and nothing to act on.
        let slot = orchestrator();
        showing(&to_server, Some(slot.clone()));
        until(
            || progress.showing_seat().as_ref() == Some(&slot),
            "the showing reached the wedge record",
        )
        .await;

        // A browser attach that parks: the connection wedges inside the call.
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::BrowserView {
                    seat: orchestrator(),
                    tab: None,
                    reply_to: None,
                })
                .expect("the attach encodes")
                .into(),
            ))
            .expect("the message goes");
        let mut turns = 0;
        while !host.attach_entered.load(Ordering::Relaxed) {
            assert!(turns < 100_000, "the attach never parked");
            turns += 1;
            tokio::task::yield_now().await;
        }
        drop(to_server);

        let ended = tokio::time::timeout(WRITE_BOUND * 2, driven)
            .await
            .expect("a stalled detach held a wedged connection open past its bound")
            .expect("the connection task joins");
        let error = ended.expect_err("a wedged connection did not end cleanly");
        assert!(
            error.downcast_ref::<WedgeStalled>().is_some(),
            "the connection ended for another reason: {error:?}",
        );
        assert_eq!(
            host.detaches.load(Ordering::Relaxed),
            1,
            "the teardown never attempted the detach",
        );

        let line = record(&written, "connection_wedged");
        assert_eq!(line["level"], "WARN", "a wedge is forge's own problem: {line}");
        assert_eq!(line["slot"], slot.display(), "the wedge names the seat on screen: {line}");
        assert_eq!(line["peer"], attached_from().to_string(), "the wedge names the client: {line}");
    }

    /// **A stalled detach with nothing on screen names no seat.** The detach
    /// record is read beside the wedge that caused it, and an empty `slot`
    /// would read as a seat with no name rather than as no seat at all.
    #[tokio::test(start_paused = true)]
    async fn a_stalled_detach_with_nothing_shown_names_no_seat() {
        let (written, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let host = Arc::new(StalledDetach::default());
        fleet.workspace().install_browser_host(
            Arc::clone(&host) as Arc<dyn forge_workspace::browser::BrowserHost>
        );
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()).with_heartbeat(
            crate::transport::Heartbeat {
                every: Duration::from_millis(20),
                dead: Duration::from_secs(30),
                wedge: Duration::from_millis(200),
            },
        ));
        let Driven { to_server, driven, .. } = connection(&state);

        // A browser attach that parks: the connection wedges inside the call.
        // No showing was sent, so nothing is on screen.
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::BrowserView {
                    seat: orchestrator(),
                    tab: None,
                    reply_to: None,
                })
                .expect("the attach encodes")
                .into(),
            ))
            .expect("the message goes");
        let mut turns = 0;
        while !host.attach_entered.load(Ordering::Relaxed) {
            assert!(turns < 100_000, "the attach never parked");
            turns += 1;
            tokio::task::yield_now().await;
        }
        drop(to_server);

        let ended = tokio::time::timeout(WRITE_BOUND * 2, driven)
            .await
            .expect("a stalled detach held a wedged connection open past its bound")
            .expect("the connection task joins");
        assert!(
            ended
                .expect_err("a wedged connection did not end cleanly")
                .downcast_ref::<WedgeStalled>()
                .is_some(),
            "the connection ended for a reason other than the wedge it faked",
        );

        let line = record(&written, "browser_detach_stalled");
        assert_eq!(line["level"], "WARN", "a stale viewer is forge's problem: {line}");
        assert_eq!(line["slot"], "<none>", "a detach with nothing on screen names no seat: {line}");
    }

    /// **Only a completed flush is progress.** A frame handed to a writer
    /// whose flush never completes is not, and a loop turn is not either: the
    /// bound would otherwise claim bytes that never landed, and a slow but
    /// healthy connection would be reaped mid-write - the false positive the
    /// watchdog exists to prevent.
    #[tokio::test(start_paused = true)]
    async fn only_a_completed_flush_moves_the_watchdog_clock() {
        let progress = Arc::new(Progress::new());
        let (_from_test, inbound) = mpsc::unbounded_channel();
        let (writing, stalled) = oneshot::channel();
        let mut socket = ClientSocket::new(
            StoppedReading { inbound, writing: Some(writing) },
            false,
            Arc::clone(&progress),
        );

        tokio::time::advance(Duration::from_secs(10)).await;
        let parked = progress.silent_for(tokio::time::Instant::now());
        assert_eq!(parked, Duration::from_secs(10), "nothing has flushed yet");

        socket.send(Message::Text("a frame".into())).await.expect("the frame queues");
        stalled.await.expect("the writer reached the flush it cannot complete");
        assert_eq!(
            progress.silent_for(tokio::time::Instant::now()),
            parked,
            "a flush that has not completed is not progress",
        );

        // The control: the same handoff to a socket whose flush completes.
        let mut healthy = ClientSocket::new(NullSink, false, Arc::clone(&progress));
        healthy.send(Message::Text("a frame".into())).await.expect("the frame queues");
        healthy.settle().await;
        assert_eq!(
            progress.silent_for(tokio::time::Instant::now()),
            Duration::ZERO,
            "a completed flush is progress",
        );
    }

    /// **A whole send stamps the watchdog clock, and only once written.**
    /// After the split every answer, snapshot, viewer frame and keepalive
    /// ping is one `Write::Send`, so a quiet connection's only progress is
    /// its ping: a send that never stamps would wedge-reap every healthy
    /// idle client at `WEDGE_DEAD` with a false record.
    #[tokio::test(start_paused = true)]
    async fn a_whole_send_moves_the_watchdog_clock_only_once_written() {
        let progress = Arc::new(Progress::new());
        // A send in flight is not progress.
        let (_from_test, inbound) = mpsc::unbounded_channel();
        let (writing, stalled) = oneshot::channel();
        let stuck = ClientSocket::new(
            StoppedReading { inbound, writing: Some(writing) },
            false,
            Arc::clone(&progress),
        );
        stuck.write(Message::Text("a frame".into()));
        stalled.await.expect("the writer reached the flush it cannot complete");
        tokio::time::advance(Duration::from_secs(10)).await;
        assert_eq!(
            progress.silent_for(tokio::time::Instant::now()),
            Duration::from_secs(10),
            "a whole send in flight is not progress",
        );

        // One that is written stamps, and the ping is what carries a quiet
        // connection's clock.
        let socket = ClientSocket::new(NullSink, false, Arc::clone(&progress));
        let (done, written) = oneshot::channel();
        socket.ping(done);
        written.await.expect("the writer reported the ping written");
        until(
            || progress.silent_for(tokio::time::Instant::now()) == Duration::ZERO,
            "a written whole send is progress",
        )
        .await;
    }

    /// **The seat on screen reaches the wedge record.** A connection can watch
    /// several seats; without this stamp a wedge names a connection and
    /// nothing a person can act on, and an empty slot would go unnoticed.
    #[tokio::test]
    async fn showing_a_seat_reaches_the_wedge_record() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let slot = orchestrator();
        let Driven { to_server, progress, .. } = connection(&state);

        subscribed(&to_server, &slot);
        showing(&to_server, Some(slot.clone()));
        until(
            || progress.showing_seat().as_ref() == Some(&slot),
            "the showing reached the wedge record",
        )
        .await;
    }

    /// The home a connection holds is re-encoded when a showing spends a mark
    /// - and a subscribe spends nothing, so it re-encodes nothing.
    #[tokio::test]
    async fn showing_a_spent_seat_refreshes_the_home_and_subscribing_does_not() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let slot = orchestrator();
        // **A mark is drawn on a row**, so the seat needs an agent: the home's
        // `unseen` is filtered by the roster, and a diamond with no row to sit
        // on is not in the record at all.
        fleet.install_agent("TestOrg", "proj", "orchestrator");
        let Driven { to_server, written, driven, .. } = connection(&state);

        // A turn finished on a seat nothing is attached to: the diamond.
        let result = serde_json::from_value(serde_json::json!({
            "type": "result",
            "subtype": "success",
            "duration_ms": 1,
            "duration_api_ms": 1,
            "is_error": false,
            "num_turns": 1,
            "session_id": "s",
        }))
        .expect("a result message");
        Live::lock(&state.live).apply(&SessionUpdate::ChatAppended {
            key: slot.clone(),
            msg: result,
            source: None,
        });

        // The read AFTER the diamond exists, so the mark is in its base.
        subscribed_home(&to_server, &written).await;

        subscribed(&to_server, &slot);
        until(
            || {
                written
                    .lock()
                    .expect("the frame log")
                    .iter()
                    .any(|frame| matches!(frame, ServerMessage::Snapshot { .. }))
            },
            "the seat's snapshot",
        )
        .await;
        assert_eq!(home_snapshots(&written), 1, "a subscribe refreshed the home");

        showing(&to_server, Some(slot.clone()));
        until(
            || !patches_of(&written, &Subject::Home).is_empty(),
            "the home patch a spent mark owes",
        )
        .await;
        let patches = patches_of(&written, &Subject::Home);
        assert_eq!(
            patches[0].1.get("unseen"),
            Some(&serde_json::json!([])),
            "the spent diamond is the patch's own field",
        );
        assert_eq!(home_snapshots(&written), 1, "and no whole home record followed it");

        drop(to_server);
        let _ = driven.await;
    }

    /// **A closed tab names itself, not the browser.** The tab's own state
    /// and history end with it; a viewer told "the browser was closed"
    /// lowered the whole surface instead of that tab.
    #[tokio::test]
    async fn a_closed_tab_names_itself_in_the_failure() {
        use forge_primitives::browser::{BrowserTabList, BrowserViewState};

        let (_frames, frames_rx) = tokio::sync::watch::channel(None);
        let (view, view_rx) = tokio::sync::watch::channel(BrowserViewState::default());
        drop(view);
        let (_nav, nav_rx) = tokio::sync::watch::channel(None);
        let (_failures, failures_rx) = tokio::sync::watch::channel(None::<String>);
        let (_files, files_rx) = tokio::sync::watch::channel(None);
        let (_downloads, downloads_rx) = tokio::sync::broadcast::channel(4);
        let (_audio, audio_rx) = tokio::sync::broadcast::channel(4);
        let (_tabs, tabs_rx) = tokio::sync::watch::channel(BrowserTabList {
            profile: "O/default".to_owned(),
            id: 1,
            up: true,
            connected: true,
            closing_at_ms: None,
            rows: Vec::new(),
        });
        let attachment = forge_workspace::browser::BrowserAttachment {
            key: "O/default".to_owned(),
            id: 1,
            tab: 3,
            frames: frames_rx,
            view: view_rx,
            tabs: tabs_rx,
            nav: nav_rx,
            failures: failures_rx,
            files: files_rx,
            downloads: downloads_rx,
            audio: audio_rx,
        };
        let mut viewing = Some(Viewing::new(attachment));

        match next_view_event(&mut viewing).await {
            ViewEvent::Failed(reason) => assert_eq!(reason, "tab 3 was closed"),
            _ => panic!("the tab's own end is the surface's refusal"),
        }
    }

    /// **A viewer that fell behind the download backlog is told why.**
    ///
    /// The offer is gone, so the save door hears a download whose own error
    /// names the loss rather than a write failure. **The loss is the
    /// profile's**: the broadcast carries every tab's offers, so the notice
    /// names no tab and carries the count. This is the one branch
    /// the browser retention drops a person can feel, and it is driven here
    /// rather than left to the constants' own tests.
    #[tokio::test]
    async fn a_viewer_that_fell_behind_the_downloads_is_told() {
        use forge_primitives::browser::{BrowserDownload, BrowserTabList, BrowserViewState};

        let (downloads, downloads_rx) = tokio::sync::broadcast::channel(1);
        let (_frames, frames_rx) = tokio::sync::watch::channel(None);
        let (_view, view_rx) = tokio::sync::watch::channel(BrowserViewState::default());
        let (_nav, nav_rx) = tokio::sync::watch::channel(None);
        let (_failures, failures_rx) = tokio::sync::watch::channel(None::<String>);
        let (_files, files_rx) = tokio::sync::watch::channel(None);
        let (_audio, audio_rx) = tokio::sync::broadcast::channel(4);
        let (_tabs, tabs_rx) = tokio::sync::watch::channel(BrowserTabList {
            profile: "O/default".to_owned(),
            id: 1,
            up: true,
            connected: true,
            closing_at_ms: None,
            rows: Vec::new(),
        });
        let attachment = forge_workspace::browser::BrowserAttachment {
            key: "O/default".to_owned(),
            id: 1,
            tab: 3,
            frames: frames_rx,
            view: view_rx,
            tabs: tabs_rx,
            nav: nav_rx,
            failures: failures_rx,
            files: files_rx,
            downloads: downloads_rx,
            audio: audio_rx,
        };
        let mut viewing = Some(Viewing::new(attachment));
        // Two offers land while the viewer reads none: the first is evicted.
        for n in 0..2 {
            let offer = BrowserDownload {
                tab: Some(3),
                name: format!("file-{n}"),
                bytes: Vec::new(),
                error: None,
            };
            downloads.send(offer).expect("the viewer is attached");
        }

        match next_view_event(&mut viewing).await {
            ViewEvent::Download { download, dropped, lost } => {
                assert!(
                    dropped,
                    "the shell is told this is a dropped offer, so it can title it as a loss",
                );
                assert_eq!(
                    download.tab, None,
                    "the loss is the profile's, so the notice names no tab",
                );
                assert_eq!(lost, Some(1), "and the count the title is read from");
                let why = download.error.expect("a lag is answered with its own reason");
                assert_eq!(
                    why,
                    "a finished download was dropped before this viewer read it: the profile's \
                     backlog holds at most four finished downloads at a time",
                    "the words name one profile-level loss in plain words",
                );
                assert!(download.bytes.is_empty(), "there are no bytes to save");
            }
            _ => panic!("a lagged download is answered as a download with a reason"),
        }
    }

    /// **A viewer further behind hears the count in words**: the title the
    /// shell draws is pluralized from it, so the body has to say the same
    /// number, and the backlog sentence has to name the real ceiling.
    #[tokio::test]
    async fn a_viewer_two_offers_behind_hears_the_count() {
        use forge_primitives::browser::{BrowserDownload, BrowserTabList, BrowserViewState};

        let (downloads, downloads_rx) = tokio::sync::broadcast::channel(1);
        let (_frames, frames_rx) = tokio::sync::watch::channel(None);
        let (_view, view_rx) = tokio::sync::watch::channel(BrowserViewState::default());
        let (_nav, nav_rx) = tokio::sync::watch::channel(None);
        let (_failures, failures_rx) = tokio::sync::watch::channel(None::<String>);
        let (_files, files_rx) = tokio::sync::watch::channel(None);
        let (_audio, audio_rx) = tokio::sync::broadcast::channel(4);
        let (_tabs, tabs_rx) = tokio::sync::watch::channel(BrowserTabList {
            profile: "O/default".to_owned(),
            id: 1,
            up: true,
            connected: true,
            closing_at_ms: None,
            rows: Vec::new(),
        });
        let attachment = forge_workspace::browser::BrowserAttachment {
            key: "O/default".to_owned(),
            id: 1,
            tab: 3,
            frames: frames_rx,
            view: view_rx,
            tabs: tabs_rx,
            nav: nav_rx,
            failures: failures_rx,
            files: files_rx,
            downloads: downloads_rx,
            audio: audio_rx,
        };
        let mut viewing = Some(Viewing::new(attachment));
        for n in 0..3 {
            let offer = BrowserDownload {
                tab: Some(3),
                name: format!("file-{n}"),
                bytes: Vec::new(),
                error: None,
            };
            downloads.send(offer).expect("the viewer is attached");
        }

        match next_view_event(&mut viewing).await {
            ViewEvent::Download { download, lost, .. } => {
                assert_eq!(lost, Some(2), "two offers went before the viewer read one");
                assert_eq!(
                    download.error.as_deref(),
                    Some(
                        "2 finished downloads were dropped before this viewer read them: the \
                         profile's backlog holds at most four finished downloads at a time"
                    ),
                    "the counted body says the same number and the same ceiling",
                );
            }
            _ => panic!("a lagged download is answered as a download with a reason"),
        }
    }

    fn patches_of(
        written: &Arc<Mutex<Vec<ServerMessage>>>,
        subject: &Subject,
    ) -> Vec<(Option<u64>, serde_json::Value)> {
        written
            .lock()
            .expect("the frame log")
            .iter()
            .filter_map(|frame| match frame {
                ServerMessage::Patch { subject: holding, version, data } if holding == subject => {
                    Some((version.map(|version| version.0), data.clone()))
                }
                _ => None,
            })
            .collect()
    }

    /// **A real change crosses as a patch with the next number, and no whole
    /// record follows it.** The task write moves the home's fleet row and the
    /// board's row: one patch each, carrying only what moved, and the snapshot
    /// count stays at the subscribe answer.
    #[tokio::test]
    async fn a_covering_change_crosses_as_a_patch_not_a_read() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let Driven { to_server, written, driven, .. } = connection(&state);
        let board = Subject::Board { org: "TestOrg".to_owned(), name: "proj".to_owned() };

        for subject in [Subject::Home, board.clone()] {
            to_server
                .send(Message::Text(
                    serde_json::to_string(&ClientMessage::Subscribe {
                        what: subject,
                        answering: false,
                        review: false,
                    })
                    .expect("the subscribe encodes")
                    .into(),
                ))
                .expect("the message goes");
        }
        until(
            || {
                let frames = written.lock().expect("the frame log");
                [Subject::Home, board.clone()].iter().all(|subject| {
                    frames.iter().any(|frame| {
                        matches!(frame, ServerMessage::Snapshot { subject: held, .. } if held == subject)
                    })
                })
            },
            "both subscribe answers",
        )
        .await;
        for (subject, version) in [Subject::Home, board.clone()].iter().zip([1, 1]) {
            let frames = written.lock().expect("the frame log");
            let answer = frames.iter().find_map(|frame| match frame {
                ServerMessage::Snapshot { subject: held, version, .. } if held == subject => {
                    Some(version.0)
                }
                _ => None,
            });
            assert_eq!(answer, Some(version), "the first read of {subject:?} is version {version}");
        }

        fleet.add_task("TestOrg", "proj", "a live row", "w1", None).expect("the task is seeded");
        fleet.emit(SessionUpdate::TasksChanged { key: orchestrator(), tasks: Vec::new() });

        until(
            || {
                !patches_of(&written, &Subject::Home).is_empty()
                    && !patches_of(&written, &board).is_empty()
            },
            "a patch for both subjects",
        )
        .await;

        let home = patches_of(&written, &Subject::Home);
        assert_eq!(home.len(), 1, "one change, one home patch");
        assert_eq!(home[0].0, Some(2), "the patch advances the version");
        let fleet_rows = home[0].1["fleet"].as_array().expect("the fleet's entry");
        assert_eq!(fleet_rows.len(), 1, "only the moved project crosses");
        assert_eq!(fleet_rows[0]["op"], "set");
        assert_eq!(fleet_rows[0]["id"], "proj");
        assert_eq!(fleet_rows[0]["record"]["rows"], 1, "the project's count moved");

        let board_patches = patches_of(&written, &board);
        assert_eq!(board_patches.len(), 1, "one change, one board patch");
        assert_eq!(board_patches[0].0, Some(2));
        let projects = board_patches[0].1["projects"].as_array().expect("the project entry");
        assert_eq!(projects[0]["op"], "set");
        assert_eq!(projects[0]["identity"]["name"], "proj");
        let rows = projects[0]["board"]["rows"].as_array().expect("the row entry");
        assert_eq!(rows[0]["op"], "set", "the new row is a set");
        assert_eq!(rows[0]["id"], "a live row");
        assert_eq!(rows[0]["record"]["task"]["subject"], "a live row");

        assert_eq!(home_snapshots(&written), 1, "no whole home record followed the patch");
        let board_snapshots = written
            .lock()
            .expect("the frame log")
            .iter()
            .filter(|frame| {
                matches!(frame, ServerMessage::Snapshot { subject: Subject::Board { .. }, .. })
            })
            .count();
        assert_eq!(board_snapshots, 1, "no whole board record followed the patch");

        drop(to_server);
        let _ = driven.await;
    }

    /// The permission request the seeded ask is about: the prompt a fixture
    /// parks carries `test-tool`, so the update names the same call rather
    /// than a fictional one.
    fn permission_request() -> forge_primitives::PermissionRequest {
        forge_primitives::PermissionRequest {
            tool_call: forge_primitives::ToolCall {
                tool_call_id: "test-tool".to_owned(),
                title: "Bash".to_owned(),
                kind: forge_primitives::ToolKind::Execute,
                status: forge_primitives::ToolCallStatus::InProgress,
                content: Vec::new(),
                raw_input: None,
                raw_output: None,
                locations: Vec::new(),
                meta: None,
            },
            options: Vec::new(),
            display: None,
        }
    }

    /// One row parked on the user's decision, as the wait rides the fleet.
    fn waited_task(project: &str, id: &str, words: &str) -> forge_primitives::tasks::Task {
        forge_primitives::tasks::Task {
            id: id.into(),
            project_name: project.to_owned(),
            subject: "the parser".to_owned(),
            active_form: None,
            detail: None,
            status: forge_primitives::tasks::TaskStatus::Waiting,
            kind: forge_primitives::tasks::TaskKind::Finite,
            owner: Some(SessionSlot::thread("TestOrg", project, "w1")),
            parent: None,
            waiting_on: Some(forge_primitives::tasks::Waiting {
                kind: Some(forge_primitives::tasks::WaitingKind::User),
                detail: Some(words.to_owned()),
                on: None,
                verification: false,
                parked: false,
                replan: false,
                question: None,
                due: None,
                acknowledged_at: None,
                snoozed: None,
                expired_at: None,
                since: Some(std::time::SystemTime::UNIX_EPOCH),
            }),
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
            created_at: std::time::SystemTime::UNIX_EPOCH,
            updated_at: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    /// **An ask's arrival crosses the home as an agents patch**, and the row
    /// it carries is the whole guarantee a parked client's banner rests on:
    /// `pending`, `pending_depth` and `pending_seq` all ride the entry. A
    /// regression that left the ask's update out of the home's marks would
    /// keep the server green and silently kill the notification.
    #[tokio::test]
    async fn a_permission_request_crosses_the_home_as_an_agents_patch() {
        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["proj", "proj-two"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let Driven { to_server, written, driven, .. } = connection(&state);
        // **A second seat is on the base**, so "only the moved one crosses"
        // is a claim the fixture can fail: this orchestrator holds no ask and is
        // registered before the first read.
        fleet.workspace().seed_test_prompt_queue(
            &SessionSlot::orchestrator("TestOrg", "proj-two"),
            forge_workspace::PendingInteractionKind::Permission,
            0,
        );
        subscribed_home(&to_server, &written).await;

        // The parking is the seat's own state, and the update is what marks
        // the home; the orchestrator's row appears with it because the seat now holds
        // an ask.
        let seat = orchestrator();
        fleet.workspace().seed_test_prompt_queue(
            &seat,
            forge_workspace::PendingInteractionKind::Permission,
            1,
        );
        fleet.emit(SessionUpdate::PermissionRequest {
            key: seat.clone(),
            tool_id: "test-tool".to_owned(),
            request: permission_request(),
        });

        until(|| !patches_of(&written, &Subject::Home).is_empty(), "the home patch an ask owes")
            .await;
        let patches = patches_of(&written, &Subject::Home);
        assert_eq!(patches.len(), 1, "one ask, one home patch");
        let agents = patches[0].1["agents"].as_array().expect("the agents' entries");
        assert_eq!(agents.len(), 1, "only the moved seat crosses");
        assert_eq!(agents[0]["op"], "set");
        assert_eq!(agents[0]["id"]["project"], "proj", "the seat's slot is the entry's id");
        assert_eq!(agents[0]["id"]["label"], "orchestrator");
        assert_eq!(agents[0]["record"]["pending"], json!("permission"));
        assert_eq!(agents[0]["record"]["pending_depth"], json!(1));
        assert_eq!(agents[0]["record"]["pending_seq"], json!(1));
        // The barrier is the ordering proof: a whole read written before it
        // would be on the wire ahead of its answer. Its own record also says
        // the fixture held both seats, so the entry count above is a claim
        // that could have failed.
        let barrier = subscribed_home_again(&to_server, &written).await;
        assert_eq!(
            barrier["agents"].as_array().map(Vec::len),
            Some(2),
            "precondition: both seats were on the roster",
        );
        assert_eq!(home_snapshots(&written), 2, "no whole home record followed the patch");

        drop(to_server);
        let _ = driven.await;
    }

    /// **A task write crosses the home's fleet row, and the wait rides it.**
    /// `attention` is what a parked client announces from, and the entry
    /// carries the whole row rather than the counts alone - the other half of
    /// the guarantee the ask patch pins.
    #[tokio::test]
    async fn a_tasks_changed_crosses_the_home_as_a_fleet_patch_carrying_the_wait() {
        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["proj", "proj-two"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let Driven { to_server, written, driven, .. } = connection(&state);
        subscribed_home(&to_server, &written).await;

        // One project's row moves and the other's does not, so the entry
        // count is a claim the fixture can fail.
        fleet.seed_task(waited_task("proj", "t-wait", "sign this off"));
        fleet.emit(SessionUpdate::TasksChanged { key: orchestrator(), tasks: Vec::new() });

        until(
            || !patches_of(&written, &Subject::Home).is_empty(),
            "the home patch a task write owes",
        )
        .await;
        let patches = patches_of(&written, &Subject::Home);
        let rows = patches[0].1["fleet"].as_array().expect("the fleet's entries");
        assert_eq!(rows.len(), 1, "only the moved project crosses");
        assert_eq!(rows[0]["op"], "set");
        assert_eq!(rows[0]["id"], "proj");
        let attention = rows[0]["record"]["attention"].as_array().expect("the wait");
        assert_eq!(attention[0]["task"], "t-wait");
        assert_eq!(attention[0]["owner"], "w1");
        assert_eq!(attention[0]["words"], "sign this off");
        // The barrier's own record is the fixture's proof: both projects
        // were on the roster, so the one-entry patch above is a claim that
        // could have failed.
        let barrier = subscribed_home_again(&to_server, &written).await;
        assert_eq!(
            barrier["fleet"].as_array().map(Vec::len),
            Some(2),
            "precondition: both projects were on the roster",
        );
        assert_eq!(home_snapshots(&written), 2, "no whole home record followed the patch");

        drop(to_server);
        let _ = driven.await;
    }

    /// **A config reload moves the home and announces no update.** The roster
    /// comes off the loaded document, so the settings push is what has to mark
    /// the records a reload can move; the diff drops the ones it did not.
    #[tokio::test]
    async fn a_config_reload_patches_the_home_it_moved() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet = crate::testing::Fleet::in_dir(dir.path(), &[("TestOrg", &["proj"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let Driven { to_server, written, driven, .. } = connection(&state);
        subscribed_home(&to_server, &written).await;

        // A second project in the file, then the reload the watcher would run.
        let path = dir.path().join("forge").join("forge.toml");
        let text = std::fs::read_to_string(&path).expect("the config");
        let addition = format!(
            "[[orgs.projects]]\nname = \"proj-two\"\npath = \"{}\"\n\n",
            dir.path().join("proj-two").display(),
        );
        std::fs::write(&path, text.replace("[[accounts]]", &format!("{addition}[[accounts]]")))
            .expect("the config is rewritten");
        let reload = fleet.workspace().reload_config().expect("the reload");
        // **The reload's own frame is the trigger this test is about.** The
        // harness sends no greeting, so the reload's is the first `Settings`
        // frame the connection writes.
        until(
            || {
                written
                    .lock()
                    .expect("the frame log")
                    .iter()
                    .any(|frame| matches!(frame, ServerMessage::Settings { .. }))
            },
            &format!("the reload's settings frame (changed: {:?})", reload.changed),
        )
        .await;

        until(
            || {
                patches_of(&written, &Subject::Home)
                    .iter()
                    .any(|(_, patch)| patch["projects"].is_array())
            },
            "the home patch a reload owes",
        )
        .await;
        let patches = patches_of(&written, &Subject::Home);
        let projects = patches[0].1["projects"].as_array().expect("the project entries");
        assert!(
            projects.iter().any(|entry| entry["op"] == "set"
                && entry["id"]["name"] == "proj-two"
                && entry["record"]["project"]["name"] == "proj-two"),
            "the added project did not cross: {projects:?}",
        );
        let fleet_rows = patches[0].1["fleet"].as_array().expect("the fleet entries");
        assert!(
            fleet_rows.iter().any(|entry| entry["op"] == "set" && entry["id"] == "proj-two"),
            "the added project's fleet row did not cross: {fleet_rows:?}",
        );

        drop(to_server);
        let _ = driven.await;
    }

    /// **A subject released before its patch is due sends nothing.** The base
    /// and the pending mark go with the last subscription, or a connection
    /// that let a seat go could still be handed a patch for it.
    #[tokio::test]
    async fn an_unsubscribed_subject_is_not_patched() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let Driven { to_server, written, driven, .. } = connection(&state);
        subscribed_home(&to_server, &written).await;

        fleet.add_task("TestOrg", "proj", "a row", "w1", None).expect("the task is seeded");
        fleet.emit(SessionUpdate::TasksChanged { key: orchestrator(), tasks: Vec::new() });
        // The mark is set by the frame above; the release lands before the
        // coalescing window closes.
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Unsubscribe { what: Subject::Home })
                    .expect("the unsubscribe encodes")
                    .into(),
            ))
            .expect("the message goes");
        // Past the coalescing window, and nothing may have been written.
        tokio::time::sleep(PATCH_COALESCE + Duration::from_millis(150)).await;

        assert!(
            patches_of(&written, &Subject::Home).is_empty(),
            "a released subject was patched: {:?}",
            patches_of(&written, &Subject::Home),
        );
        assert_eq!(home_snapshots(&written), 1, "the release sent a record too");

        drop(to_server);
        let _ = driven.await;
    }

    /// **A usage probe settlement moves the account figures, and that
    /// crosses as a patch** - not a re-read and not a queued whole record.
    #[tokio::test]
    async fn a_usage_probe_settlement_patches_the_account_figures() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.workspace().seed_test_ready_account("Acct");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let Driven { to_server, written, driven, .. } = connection(&state);
        subscribed_home(&to_server, &written).await;

        fleet.workspace().seed_test_usage(
            "Acct",
            forge_primitives::usage::UsageSnapshot {
                source: forge_primitives::usage::UsageSourceKind::Oauth,
                fetched_at: std::time::SystemTime::now(),
                five_hour: None,
                seven_day: None,
                seven_day_opus: None,
                seven_day_sonnet: None,
                extra_usage: None,
                spend: None,
                balance: Some(12.5),
            },
        );
        fleet.emit(SessionUpdate::AccountsChanged {
            accounts: fleet.workspace().account_pool_view(),
        });

        until(
            || {
                patches_of(&written, &Subject::Home)
                    .iter()
                    .any(|(_, patch)| patch["accounts"].is_object())
            },
            "the accounts patch",
        )
        .await;
        let patches = patches_of(&written, &Subject::Home);
        let usage = patches[0].1["accounts"]["usage"].as_array().expect("the usage rows");
        assert_eq!(usage[0]["display_name"], "Acct");
        assert_eq!(usage[0]["snapshot"]["balance"], 12.5, "the settled figure did not cross");
        assert_eq!(home_snapshots(&written), 1, "a whole home record followed the probe");

        drop(to_server);
        let _ = driven.await;
    }

    /// A pool move patches a home project with only the fields that moved. A
    /// hidden page stays subscribed, so it still receives the patches; before
    /// this fix a moved home project entry re-sent its whole record, catalog
    /// included, on each flip of the account pool's cooldown/cooling state
    /// (governed by the gateway rotation; 233 KB per flip).
    #[tokio::test]
    async fn a_home_project_patch_carries_only_the_fields_the_account_pool_moved() {
        let fleet = crate::testing::Fleet::new_with_project_model(
            &[("TestOrg", &["proj", "next"])],
            "claude-sonnet-5",
        )
        .expect("the fleet builds");
        fleet.workspace().seed_test_ready_account("Acct");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let Driven { to_server, written, driven, .. } = connection(&state);
        subscribed_home(&to_server, &written).await;

        // **Loading, not Bailed**: selection skips a loading account, so both the
        // binding answer and the chip move; a bailed account stays selectable as
        // the degraded last resort and `would_bind` would not move.
        fleet.workspace().seed_test_account_state("Acct", forge_gateway::LoadingState::Loading);
        fleet.emit(SessionUpdate::AccountsChanged {
            accounts: fleet.workspace().account_pool_view(),
        });

        until(
            || {
                patches_of(&written, &Subject::Home)
                    .iter()
                    .any(|(_, patch)| patch["projects"].is_array())
            },
            "the projects patch",
        )
        .await;
        let patches = patches_of(&written, &Subject::Home);
        let patch = &patches[0].1;
        let entries = patch["projects"].as_array().expect("the project entries");
        assert_eq!(entries.len(), 1, "only the modelled project moved: {patch}");
        let entry = &entries[0];
        assert_eq!(entry["op"], "set");
        assert_eq!(
            entry["id"],
            serde_json::json!({ "org": "TestOrg", "name": "proj" }),
            "the modelled project is the one that crossed",
        );
        assert!(
            entries.iter().all(|held| held["id"]["name"] != "next"),
            "the unmodelled sibling did not move and must not cross: {patch}",
        );
        let record = entry["record"].as_object().expect("a partial project record");
        assert_eq!(
            record.get("chip"),
            Some(&serde_json::Value::Null),
            "the cleared chip crosses as a present null: {entry}",
        );
        assert_eq!(
            record.get("would_bind"),
            Some(&serde_json::json!(false)),
            "the moved binding answer crosses: {entry}",
        );
        assert!(!record.contains_key("project"), "an unchanged project view crossed: {entry}");
        assert!(!record.contains_key("work"), "an unchanged tree crossed: {entry}");
        let projects_bytes =
            serde_json::to_vec(&patch["projects"]).expect("projects serialize").len();
        assert!(
            projects_bytes < 1_000,
            "the projects patch is {projects_bytes} bytes, not a whole entry: {patch}"
        );
        let total_bytes = serde_json::to_vec(patch).expect("patch serializes").len();
        assert!(
            total_bytes < 6_000,
            "the home patch is {total_bytes} bytes, not the old ~233 KB: {patch}"
        );
        // The barrier's own record is the fixture's proof: both projects
        // were on the roster, so the one-entry patch above is a claim that
        // could have failed.
        let barrier = subscribed_home_again(&to_server, &written).await;
        let projects = barrier["projects"].as_array().expect("the barrier's projects");
        assert_eq!(
            projects.len(),
            2,
            "precondition: both projects were on the roster: {projects:?}",
        );
        for name in ["proj", "next"] {
            assert!(
                projects.iter().any(|row| row["project"]["name"] == name),
                "precondition: {name} was on the roster: {projects:?}",
            );
        }
        assert_eq!(home_snapshots(&written), 2, "only the barrier's own read followed the patch");

        drop(to_server);
        let _ = driven.await;
    }

    /// **An unchanged subject sends nothing, ever.** No beat, no re-send, no
    /// number advancing: half an hour of a watched, untouched subject is its
    /// first read and nothing else.
    #[tokio::test(start_paused = true)]
    async fn a_watched_subject_that_does_not_move_sends_nothing() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let Driven { to_server, written, driven, .. } = connection(&state);
        subscribed_home(&to_server, &written).await;

        // Half an hour in thirty-second hops, each with a ping so the
        // keepalive sees a live peer rather than reaping the connection.
        for _ in 0..60 {
            to_server
                .send(Message::Text(
                    serde_json::to_string(&ClientMessage::Ping).expect("the ping encodes").into(),
                ))
                .expect("the ping goes");
            advance_and_settle(Duration::from_secs(30)).await;
        }

        assert_eq!(home_snapshots(&written), 1, "the home re-sent itself");
        assert!(patches_of(&written, &Subject::Home).is_empty(), "an unchanged home sent a patch");
        drop(to_server);
        let _ = driven.await;
    }

    /// **A frame the home only forwards must not buy a home re-encode.**
    /// The two vault frames are still delivered to a home subscriber - the
    /// vault consumer reads them on its own - but the enrolment list and
    /// the lock state left the home read, so the mark would re-encode an
    /// answer that cannot differ.
    #[test]
    fn the_vault_frames_the_home_no_longer_carries_dirty_nothing() {
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = crate::surface::ViewSurface::new(workspace);
        let mut watching = Watching::default();
        watching.subjects.push(Subject::Home);
        // A mark needs a base to diff against; without one `mark_dirty`
        // drops it and every assertion here would pass vacuously.
        watching.seed(&Subject::Home, &serde_json::json!({}));

        mark_patches(
            &surface,
            &mut watching,
            &SessionUpdate::BiometricEnrolmentsChanged { enrolments: Vec::new() },
            Instant::now(),
        );
        assert!(
            !watching.dirty.contains(&Subject::Home),
            "the enrolments frame moves no home field",
        );

        mark_patches(
            &surface,
            &mut watching,
            &SessionUpdate::VaultLockChanged { locked: true },
            Instant::now(),
        );
        assert!(!watching.dirty.contains(&Subject::Home), "the lock frame moves no home field");

        // A frame the home read does carry still dirties it.
        mark_patches(
            &surface,
            &mut watching,
            &SessionUpdate::ServiceStatus {
                severity: forge_primitives::cloud::service_status::ServiceSeverity::Warning,
                message: "the core is down".to_owned(),
            },
            Instant::now(),
        );
        assert!(watching.dirty.contains(&Subject::Home), "a home field's own frame still marks it");
    }

    /// **A seat's record is dirtied only by what its frames do not carry.**
    /// A `WorkChanged` that moves the branch layer, the uncommitted tree or
    /// a base measurement leaves the `diff` and review slices stale; one
    /// that moves only the PR row crosses as the frame it is.
    #[test]
    fn only_the_unframed_notices_dirty_a_seat() {
        let slot = orchestrator();
        let (workspace, _dir) = crate::surface::testing::workspace();
        let surface = crate::surface::ViewSurface::new(workspace);
        let mut watching = Watching::default();
        watching.subjects.push(Subject::Session(slot.clone()));
        let ahead = |count| {
            Some(forge_primitives::git_diff::GitBranchAhead {
                commit_count: count,
                stats: forge_primitives::git_diff::GitDiffStats::default(),
                commits: Vec::new(),
            })
        };
        let stats = |files: usize| {
            Some(forge_primitives::git_diff::GitDiffStats {
                files: Vec::new(),
                total_files: files,
                total_added: 0,
                total_removed: 0,
            })
        };
        let stamp = BranchStamp {
            branch: Some("feat".to_owned()),
            default_branch: Some("origin/main".to_owned()),
            ahead: ahead(2),
            worktree: stats(1),
            base: Some(forge_primitives::git_diff::BaseState::Current),
            base_error: None,
        };
        let work = |changed: usize| crate::work::WorkState {
            branch: Some("feat".to_owned()),
            changed: Some(changed),
            ..Default::default()
        };
        let git = |count: u32, worktree| forge_primitives::git_diff::GitWorkView {
            default_branch: Some("origin/main".to_owned()),
            worktree,
            ahead: ahead(count),
            base: Some(forge_primitives::git_diff::BaseState::Current),
            base_error: None,
        };
        watching.streams.insert(
            Subject::Session(slot.clone()),
            StreamRecord {
                version: StreamVersion(1),
                projection: serde_json::Value::Null,
                stamp: Some(stamp),
            },
        );

        // The row's PR changed and nothing a slice is drawn from did: the
        // frame carries that change itself. A turn ending on the seat moves
        // none of its slices either.
        for quiet in [
            SessionUpdate::TurnCancelled { key: slot.clone() },
            SessionUpdate::WorkChanged {
                key: slot.clone(),
                work: work(1),
                git: git(2, stats(1)),
                pr: Some(forge_primitives::git::GitPrInfo {
                    number: 7,
                    url: "https://example.test/pr/7".to_owned(),
                    draft: false,
                }),
                closes: Vec::new(),
            },
        ] {
            mark_patches(&surface, &mut watching, &quiet, Instant::now());
            assert!(
                !watching.dirty.contains(&Subject::Session(slot.clone())),
                "{quiet:?} dirtied the seat, but its frame already carries the change",
            );
        }
        assert!(watching.patches_due.is_none(), "and nothing was scheduled");

        for noticed in [
            // The uncommitted tree moved: the tree placements are read
            // against the working files, so this re-reads the seat.
            SessionUpdate::WorkChanged {
                key: slot.clone(),
                work: work(2),
                git: git(2, stats(2)),
                pr: None,
                closes: Vec::new(),
            },
            // The branch's chain moved.
            SessionUpdate::WorkChanged {
                key: slot.clone(),
                work: work(1),
                git: git(3, stats(1)),
                pr: None,
                closes: Vec::new(),
            },
            // **The base alone moved**, which no count and no chain would say.
            SessionUpdate::WorkChanged {
                key: slot.clone(),
                work: work(1),
                git: forge_primitives::git_diff::GitWorkView {
                    base: Some(forge_primitives::git_diff::BaseState::Behind { behind: 1 }),
                    ..git(2, stats(1))
                },
                pr: None,
                closes: Vec::new(),
            },
            SessionUpdate::MachineTurn { key: slot.clone(), machine: None },
            SessionUpdate::ReviewActivityNotice {
                key: slot.clone(),
                branch: "b".to_owned(),
                waiting: 0,
                message: "a review".to_owned(),
            },
        ] {
            mark_patches(&surface, &mut watching, &noticed, Instant::now());
            assert!(
                watching.dirty.contains(&Subject::Session(slot.clone())),
                "{noticed:?} left the seat's record stale",
            );
            watching.dirty.clear();
        }
        assert!(watching.patches_due.is_some(), "the re-read is scheduled");
    }

    /// **`/resume`'s list moves on the boot scan landing, for an orchestrator only.**
    /// An orchestrator's list is the project's catalog group; a thread's is its own
    /// directory, which no catalog fills.
    #[tokio::test]
    async fn the_boot_catalogs_landing_dirts_an_orchestrator_seat_and_not_a_thread() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("the project starts");
        let surface = fleet.surface();
        let mut watching = Watching::default();
        let thread = SessionSlot::thread("TestOrg", "proj", "w");
        for seat in [&orchestrator(), &thread] {
            watching.subjects.push(Subject::Session(seat.clone()));
            watching.streams.insert(
                Subject::Session(seat.clone()),
                StreamRecord {
                    version: StreamVersion(1),
                    projection: serde_json::Value::Null,
                    stamp: None,
                },
            );
        }

        mark_patches(&surface, &mut watching, &SessionUpdate::CatalogLoaded, Instant::now());

        assert!(
            watching.dirty.contains(&Subject::Session(orchestrator())),
            "the boot catalog's landing left the orchestrator's resume list stale",
        );
        assert!(
            !watching.dirty.contains(&Subject::Session(thread)),
            "a thread's resume list is its own directory, which no catalog fills",
        );
    }

    /// **Another session's turn moves an orchestrator's `/resume` list.** A fresh
    /// session's catalog row is filtered out until its transcript is on disk,
    /// so the row appears at its first turn - and a turn on the seat itself
    /// moves none of the four slices.
    #[tokio::test]
    async fn another_sessions_turn_dirts_the_orchestrator_in_the_same_tree() {
        // Two projects declared on ONE directory: the second seat stands in
        // for another client's session in the same tree, which is what the
        // resume catalogue groups by.
        let dir = tempfile::tempdir().expect("tempdir");
        let tree = dir.path().join("tree");
        let forge = dir.path().join("forge");
        std::fs::create_dir_all(&forge).expect("the config dir");
        std::fs::write(
            forge.join("forge.toml"),
            format!(
                "[[orgs]]\nname = \"TestOrg\"\naccounts = [\"Acct\"]\n\n\
                 [[orgs.projects]]\nname = \"proj\"\npath = \"{tree}\"\n\n\
                 [[orgs]]\nname = \"OtherOrg\"\naccounts = [\"Acct\"]\n\n\
                 [[orgs.projects]]\nname = \"other\"\npath = \"{tree}\"\n\n\
                 [[accounts]]\ndisplay_name = \"Acct\"\ntoken = \"t\"\n\
                 models = [\"claude-sonnet-5\"]\nprovider = \"anthropic\"\n",
                tree = tree.display(),
            ),
        )
        .expect("the config");
        let workspace = Arc::new(
            forge_workspace::Workspace::new_for_test(dir.path().to_owned()).expect("the workspace"),
        );
        let surface = crate::surface::ViewSurface::new(workspace);
        let mut watching = Watching::default();
        watching.subjects.push(Subject::Session(orchestrator()));
        watching.streams.insert(
            Subject::Session(orchestrator()),
            StreamRecord {
                version: StreamVersion(1),
                projection: serde_json::Value::Null,
                stamp: None,
            },
        );

        // The other project's orchestrator finishing a turn: the same tree, so the
        // list gains its session's row.
        mark_patches(
            &surface,
            &mut watching,
            &SessionUpdate::TurnComplete {
                key: SessionSlot::orchestrator("OtherOrg", "other"),
                terminal_reason: None,
            },
            Instant::now(),
        );
        assert!(
            watching.dirty.contains(&Subject::Session(orchestrator())),
            "another session's first turn left the orchestrator's resume list stale",
        );
        watching.dirty.clear();

        // A turn on the seat itself moves none of its own slices: its own
        // occupant is the one its `/resume` list excludes.
        mark_patches(
            &surface,
            &mut watching,
            &SessionUpdate::TurnComplete { key: orchestrator(), terminal_reason: None },
            Instant::now(),
        );
        assert!(
            !watching.dirty.contains(&Subject::Session(orchestrator())),
            "a turn on the seat itself dirtied it",
        );
    }

    /// **A mark taken while a read is in flight is kept, and a mark with
    /// neither a base nor a read is dropped.** The off-loop answer replaces
    /// the base, so a patch fired now would be reverted by it; the mark waits
    /// in `dirty` while `reading` holds `emit_patches` back, and it crosses
    /// once the seed has landed.
    #[test]
    fn a_mark_during_a_read_is_kept_for_the_seed() {
        let slot = orchestrator();
        let subject = Subject::Session(slot.clone());
        let at = Instant::now();

        // Nothing has read the subject and no read is running: there is no
        // base to diff against and no answer coming, so the mark is dropped
        // rather than re-read forever.
        let mut idle = Watching::default();
        idle.mark_dirty(subject.clone(), at);
        assert!(idle.dirty.is_empty(), "a mark with no base and no read was kept");

        // A read in flight: the mark is kept, and schedules the patch that
        // will be deferred until the answer seeds the base.
        let mut held = Watching::default();
        held.reading.insert(subject.clone());
        held.mark_dirty(subject.clone(), at);
        assert!(held.dirty.contains(&subject), "a mark taken during a read was dropped");
        assert!(held.patches_due.is_some(), "no patch was scheduled");

        // The seed lands; the deferred mark is still there to be diffed
        // against it, and the base carries its own number.
        held.reading.remove(&subject);
        let version = held.seed(&subject, &serde_json::json!({ "composer": null }));
        assert_eq!(version, StreamVersion(1), "the first seed starts at one");
        assert!(held.dirty.contains(&subject), "the seed dropped the deferred mark");

        // **A seed with no mark schedules nothing**: an ordinary subscribe
        // pays no second encode for a window it did not have.
        let mut quiet = Watching::default();
        quiet.seed(&Subject::Session(slot), &serde_json::json!({}));
        assert!(quiet.dirty.is_empty(), "an unmarked subscribe was re-read");
        assert!(quiet.patches_due.is_none(), "an unmarked subscribe scheduled a patch");
    }

    /// A live assistant row saying `text`, for a turn the settled delta
    /// carries.
    fn a_said_row(uuid: &str, text: &str) -> forge_primitives::Message {
        serde_json::from_value(serde_json::json!({
            "type": "assistant",
            "uuid": uuid,
            "session_id": "s1",
            "timestamp": "2026-10-24T09:00:00.000000Z",
            "message": {
                "id": format!("m-{uuid}"),
                "role": "assistant",
                "model": "claude-opus-5",
                "content": [{"type": "text", "text": text}],
            },
        }))
        .expect("an assistant frame")
    }

    /// A thinking-token counter row, stamped so a run of them folds.
    fn a_thinking_row(uuid: &str, delta: i64, stamp: &str) -> forge_primitives::Message {
        serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "thinking_tokens",
            "estimated_tokens": delta,
            "estimated_tokens_delta": delta,
            "uuid": uuid,
            "session_id": "s1",
            "timestamp": stamp,
        }))
        .expect("a thinking-token frame")
    }

    fn a_chat_update(seat: &SessionSlot, msg: forge_primitives::Message) -> SessionUpdate {
        SessionUpdate::ChatAppended { key: seat.clone(), msg, source: None }
    }

    /// How many settled-turn deltas the connection has written.
    fn settled_turns_in(written: &Arc<Mutex<Vec<ServerMessage>>>) -> usize {
        written
            .lock()
            .expect("the frame log")
            .iter()
            .filter(|frame| matches!(frame, ServerMessage::SettledTurns { .. }))
            .count()
    }

    /// How many explicit reread cues the connection has written.
    fn settled_rereads_in(written: &Arc<Mutex<Vec<ServerMessage>>>) -> usize {
        written
            .lock()
            .expect("the frame log")
            .iter()
            .filter(|frame| matches!(frame, ServerMessage::SettledTurns { reread: true, .. }))
            .count()
    }

    /// The position of the first update frame for `seat` matching `wanted`.
    fn seat_update_at(
        frames: &[ServerMessage],
        seat: &SessionSlot,
        wanted: impl Fn(&SessionUpdate) -> bool,
    ) -> Option<usize> {
        frames.iter().position(|frame| match frame {
            ServerMessage::Update { update, .. } => update.slot() == Some(seat) && wanted(update),
            _ => false,
        })
    }

    /// The uuids a settled turn's frames carry, counters aside.
    fn settled_turn_uuids(turn: &crate::transport::wire::TurnWire) -> Vec<String> {
        turn.messages
            .iter()
            .filter(|frame| frame["subtype"] != "thinking_tokens")
            .filter_map(|frame| frame["uuid"].as_str().map(str::to_owned))
            .collect()
    }

    fn send_ping(to_server: &mpsc::UnboundedSender<Message>) {
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Ping).expect("the ping encodes").into(),
            ))
            .expect("the ping goes");
    }

    fn pongs_in(written: &Arc<Mutex<Vec<ServerMessage>>>) -> usize {
        written.lock().expect("the frame log").iter().filter(|frame| is_pong(frame)).count()
    }

    /// One connection subscribed to `seat`, waiting for its snapshot so the
    /// seat's watch is registered before any update is emitted.
    async fn subscribe_session_seat(
        state: &Arc<TransportState>,
        seat: &SessionSlot,
    ) -> (
        mpsc::UnboundedSender<Message>,
        Arc<Mutex<Vec<ServerMessage>>>,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    ) {
        let Driven { to_server, written, driven, .. } = connection(state);
        subscribed(&to_server, seat);
        until(|| seat_read(&written), "the seat's snapshot crossed").await;
        (to_server, written, driven)
    }

    /// The position of the `update` frame carrying `TurnComplete` for `seat`.
    fn turn_complete_at(frames: &[ServerMessage], seat: &SessionSlot) -> Option<usize> {
        frames.iter().position(|frame| {
            matches!(
                frame,
                ServerMessage::Update { update, .. }
                    if matches!(&**update, SessionUpdate::TurnComplete { key, .. } if key == seat)
            )
        })
    }

    /// **A session subscriber gets the settled rows right after the
    /// `TurnComplete` update**, folded as a page folds them.
    #[tokio::test]
    async fn a_session_subscriber_receives_settled_turns_after_turn_complete() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_thinking_row("t-1", 10, "2026-10-24T09:00:00.000001Z")));
        fleet.emit(a_chat_update(&seat, a_thinking_row("t-2", 20, "2026-10-24T09:00:00.000002Z")));
        fleet.emit(a_chat_update(&seat, a_thinking_row("t-3", 5, "2026-10-24T09:00:00.000003Z")));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });

        until(|| settled_turns_in(&written) == 1, "the settled delta crossed after the turn end")
            .await;
        {
            let frames = written.lock().expect("the frame log");
            let complete_at =
                turn_complete_at(&frames, &seat).expect("the turn-complete update crossed");
            let settled_at = frames
                .iter()
                .position(|frame| matches!(frame, ServerMessage::SettledTurns { .. }))
                .expect("the settled delta crossed");
            assert_eq!(
                settled_at,
                complete_at + 1,
                "the delta follows the turn-end update immediately",
            );
            let ServerMessage::Update { seq: Some(turn_end_seq), .. } = &frames[complete_at] else {
                panic!("the turn-end update carries its seat seq")
            };
            let ServerMessage::SettledTurns { slot, turns, seq, reread } = &frames[settled_at]
            else {
                panic!("the settled frame is a settled_turns message")
            };
            assert_eq!(slot, &seat, "the delta names the seat the turn ended on");
            assert_eq!(seq, turn_end_seq, "the delta carries the turn-end frame's own seq");
            assert!(!reread, "a delta carries reread false");
            assert_eq!(turns.len(), 1, "one settled turn");
            assert_eq!(
                settled_turn_uuids(&turns[0]),
                vec!["u1".to_owned(), "a-1".to_owned(), "r1".to_owned()],
                "the appended frames ride the settled turn in order",
            );
            let counters: Vec<&serde_json::Value> = turns[0]
                .messages
                .iter()
                .filter(|frame| frame["type"] == "system" && frame["subtype"] == "thinking_tokens")
                .collect();
            assert_eq!(counters.len(), 1, "the thinking run is folded to one frame");
            assert_eq!(counters[0]["estimated_tokens_delta"], serde_json::json!(35));
            assert_eq!(counters[0]["folded_frames"], serde_json::json!(3));
        }
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A `TurnCancelled` update carries its settled rows the same way.**
    #[tokio::test]
    async fn a_session_subscriber_receives_settled_turns_after_turn_cancelled() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "working")));
        // Production order: the cancelled turn's Result row is appended before
        // the TurnCancelled update derived from it.
        fleet.emit(a_chat_update(&seat, cancelled_result_frame(1)));
        fleet.emit(SessionUpdate::TurnCancelled { key: seat.clone() });

        until(
            || settled_turns_in(&written) == 1,
            "the settled delta crossed after the cancellation",
        )
        .await;
        {
            let frames = written.lock().expect("the frame log");
            let cancelled_at = frames
                .iter()
                .position(|frame| {
                    matches!(
                        frame,
                        ServerMessage::Update { update, .. }
                            if matches!(&**update, SessionUpdate::TurnCancelled { key } if key == &seat)
                    )
                })
                .expect("the cancellation update crossed");
            let settled_at = frames
                .iter()
                .position(|frame| matches!(frame, ServerMessage::SettledTurns { .. }))
                .expect("the settled delta crossed");
            assert_eq!(
                settled_at,
                cancelled_at + 1,
                "the delta follows the turn-cancelled update immediately",
            );
            let ServerMessage::Update { seq: Some(cancelled_seq), .. } = &frames[cancelled_at]
            else {
                panic!("the turn-cancelled update carries its seat seq")
            };
            let ServerMessage::SettledTurns { slot, turns, seq, reread } = &frames[settled_at]
            else {
                panic!("the settled frame is a settled_turns message")
            };
            assert_eq!(slot, &seat, "the delta names the seat the turn was cancelled on");
            assert_eq!(seq, cancelled_seq, "the delta carries the turn-cancelled frame's own seq");
            assert!(!reread, "a delta carries reread false");
            assert_eq!(
                settled_turn_uuids(&turns[0]),
                vec!["u1".to_owned(), "a-1".to_owned(), "r1".to_owned()],
                "the appended frames, including the Result row before the cancellation, ride \
                 the cancelled turn",
            );
        }
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A connection subscribed only to Home receives no settled delta**:
    /// the rows are the seat subscriber's delta and no one else's.
    #[tokio::test]
    async fn a_home_subscriber_receives_no_settled_turns() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let Driven { to_server, written, driven, .. } = connection(&state);
        subscribed_home(&to_server, &written).await;

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(SessionUpdate::TurnCancelled { key: seat.clone() });

        until(
            || {
                let frames = written.lock().expect("the frame log");
                frames.iter().any(|frame| {
                    matches!(
                        frame,
                        ServerMessage::Update { update, .. }
                            if matches!(&**update, SessionUpdate::TurnCancelled { key } if key == &seat)
                    )
                })
            },
            "the turn end reached the home subscriber",
        )
        .await;
        // A pong fence: the loop answered it only after the turn end's own
        // branch had finished, so nothing can still be on its way.
        let pongs = pongs_in(&written);
        send_ping(&to_server);
        until(|| pongs_in(&written) > pongs, "the ping was answered").await;
        assert_eq!(settled_turns_in(&written), 0, "a home subscriber receives no settled delta");
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A turn end that settled no new rows sends no delta.**
    ///
    /// The empty span's build is held until a later update for the seat is
    /// buffered behind it, then released: the later update crossing proves
    /// the outcome was delivered and any wrong delta would already be in the
    /// log, so the absence is fenced rather than a matter of timing.
    #[tokio::test]
    async fn a_turn_end_with_no_new_messages_sends_no_settled_turns() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));

        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the empty span's build reached its hold");
        until(
            || turn_complete_at(&written.lock().expect("the frame log"), &seat).is_some(),
            "the turn end crossed before its build released",
        )
        .await;
        // A later update for the seat buffers behind the in-flight outcome.
        fleet.emit(a_chat_update(&seat, a_said_row("after-empty", "later row")));
        hold.release.add_permits(1);
        until(
            || {
                let frames = written.lock().expect("the frame log");
                chat_update_at(&frames, &seat, "after-empty").is_some()
            },
            "the later update crossed once the empty outcome was released",
        )
        .await;
        assert_eq!(
            settled_turns_in(&written),
            0,
            "a turn end with no new rows sends no settled delta",
        );
        assert_eq!(settled_rereads_in(&written), 0, "nor a reread cue");
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **The delta's rows are the newest turn the same seat's `more` page
    /// serves** - the equivalence a client's settle relies on.
    #[tokio::test]
    async fn settled_turns_rows_equal_the_newest_more_page_for_the_seat() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });

        until(|| settled_turns_in(&written) == 1, "the settled delta crossed").await;
        let settled: Vec<crate::transport::wire::TurnWire> = {
            let frames = written.lock().expect("the frame log");
            let settled = frames
                .iter()
                .find(|frame| matches!(frame, ServerMessage::SettledTurns { .. }))
                .expect("the settled delta crossed");
            let ServerMessage::SettledTurns { turns, .. } = settled else {
                panic!("the settled frame is a settled_turns message")
            };
            turns.clone()
        };
        assert_eq!(settled.len(), 1, "one settled turn");
        let ServerMessage::Page { turns: page_turns, .. } =
            more_page(&state, seat.clone(), None, 20).await
        else {
            panic!("more answered the seat with a page")
        };
        let newest = page_turns.last().expect("the newest page carries turns");
        assert_eq!(
            serde_json::to_value(&settled[0]).expect("the settled turn encodes"),
            serde_json::to_value(newest).expect("the page's turn encodes"),
            "the settled delta's rows are the same fold the newest page serves",
        );
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A held copy behind the turn-end frame is caught up before the delta
    /// is built**, so the settled rows still cross when the fold loop lags.
    #[tokio::test]
    async fn a_behind_held_copy_is_caught_up_before_settled_turns() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;

        // Hold the fold loop: the connection's catch-up must fill the copy
        // from the seat's own ring to reach the turn-end frame.
        state.conversations.hold_the_fold(true);
        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });

        until(
            || settled_turns_in(&written) == 1,
            "the behind copy was caught up and the delta crossed",
        )
        .await;
        {
            let frames = written.lock().expect("the frame log");
            let settled = frames
                .iter()
                .find(|frame| matches!(frame, ServerMessage::SettledTurns { .. }))
                .expect("the settled delta crossed");
            let ServerMessage::SettledTurns { turns, .. } = settled else {
                panic!("the settled frame is a settled_turns message")
            };
            assert_eq!(
                settled_turn_uuids(&turns[0]),
                vec!["u1".to_owned(), "a-1".to_owned()],
                "the caught-up copy's rows ride the delta",
            );
        }
        state.conversations.hold_the_fold(false);
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// Whether a seat's own subscribe snapshot crossed the frame log.
    fn seat_snapshot_in(written: &Arc<Mutex<Vec<ServerMessage>>>, seat: &SessionSlot) -> bool {
        written.lock().expect("the frame log").iter().any(|frame| {
            matches!(
                frame,
                ServerMessage::Snapshot { subject: Subject::Session(read), .. } if read == seat
            )
        })
    }

    /// The positions of `seat`'s own snapshot frames.
    fn seat_snapshot_positions(frames: &[ServerMessage], seat: &SessionSlot) -> Vec<usize> {
        frames
            .iter()
            .enumerate()
            .filter_map(|(at, frame)| match frame {
                ServerMessage::Snapshot { subject: Subject::Session(read), .. } if read == seat => {
                    Some(at)
                }
                _ => None,
            })
            .collect()
    }

    /// The position of a chat update for `seat` carrying `uuid`.
    fn chat_update_at(frames: &[ServerMessage], seat: &SessionSlot, uuid: &str) -> Option<usize> {
        frames.iter().position(|frame| match frame {
            ServerMessage::Update { update, .. } => match &**update {
                SessionUpdate::ChatAppended { key, msg, .. } if key == seat => {
                    serde_json::to_value(msg)
                        .is_ok_and(|value| value["uuid"].as_str() == Some(uuid))
                }
                _ => false,
            },
            _ => false,
        })
    }

    /// The positions of every `TurnComplete` update for `seat`.
    fn turn_complete_positions(frames: &[ServerMessage], seat: &SessionSlot) -> Vec<usize> {
        frames
            .iter()
            .enumerate()
            .filter_map(|(at, frame)| match frame {
                ServerMessage::Update { update, .. }
                    if matches!(&**update, SessionUpdate::TurnComplete { key, .. } if key == seat) =>
                {
                    Some(at)
                }
                _ => None,
            })
            .collect()
    }

    /// The positions of every `SettledTurns` frame.
    fn settled_turns_positions(frames: &[ServerMessage]) -> Vec<usize> {
        frames
            .iter()
            .enumerate()
            .filter_map(|(at, frame)| {
                matches!(frame, ServerMessage::SettledTurns { .. }).then_some(at)
            })
            .collect()
    }

    /// The uuids one `SettledTurns` frame carries across all its turns.
    fn settled_frame_uuids(frame: &ServerMessage) -> Vec<String> {
        let ServerMessage::SettledTurns { turns, .. } = frame else {
            panic!("expected a settled_turns frame")
        };
        turns.iter().flat_map(settled_turn_uuids).collect()
    }

    /// A `SessionReplaced` update opening a new epoch for `seat`.
    fn a_session_replaced(seat: &SessionSlot, session_id: &str) -> SessionUpdate {
        SessionUpdate::SessionReplaced {
            key: seat.clone(),
            session_id: forge_primitives::SessionId::from(session_id),
            cwd: "/tmp".to_owned(),
            current_model: forge_primitives::runtime::CurrentModel::new(
                "claude-opus-5",
                "Opus",
                "Opus 5",
            ),
            available_models: Vec::new(),
            mode: None,
            history: Vec::new(),
            dropped: 0,
            compaction_count: 0,
        }
    }

    /// A tool-result row carrying a structured record of `payload` bytes.
    fn a_tool_record_row(uuid: &str, payload: usize) -> forge_primitives::Message {
        serde_json::from_value(serde_json::json!({
            "type": "user",
            "uuid": uuid,
            "session_id": "s1",
            "timestamp": "2026-10-24T09:00:00.000100Z",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "call-1", "content": "ok"}],
            },
            "tool_use_result": {"payload": "x".repeat(payload)},
        }))
        .expect("a tool-result row")
    }

    /// Subscribe two seats on one connection and wait for both snapshots.
    async fn subscribe_two_seats(
        state: &Arc<TransportState>,
        first: &SessionSlot,
        second: &SessionSlot,
    ) -> (
        mpsc::UnboundedSender<Message>,
        Arc<Mutex<Vec<ServerMessage>>>,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    ) {
        let Driven { to_server, written, driven, .. } = connection(state);
        subscribed(&to_server, first);
        subscribed(&to_server, second);
        until(
            || seat_snapshot_in(&written, first) && seat_snapshot_in(&written, second),
            "both seat snapshots crossed",
        )
        .await;
        (to_server, written, driven)
    }

    /// **A ping is answered while a settled-delta build is held off the
    /// loop**: the build's catch-up, fold and encode never park the
    /// connection's liveness.
    #[tokio::test]
    async fn a_ping_is_answered_while_a_settled_delta_build_is_held() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the settled-delta build reached its hold");
        until(
            || turn_complete_at(&written.lock().expect("the frame log"), &seat).is_some(),
            "the turn-end update crossed before the delta build finished",
        )
        .await;
        assert_eq!(settled_turns_in(&written), 0, "the held build has not sent a delta yet");
        let pongs = pongs_in(&written);
        send_ping(&to_server);
        until(
            || pongs_in(&written) > pongs,
            "a ping was answered while the settled-delta build was held",
        )
        .await;
        assert_eq!(settled_turns_in(&written), 0, "still no delta before the build is released");

        hold.release.add_permits(1);
        until(|| settled_turns_in(&written) == 1, "the delta crossed once the build was released")
            .await;
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A delta in flight holds later updates for its own seat behind it
    /// while other seats keep flowing**, so the wire order is turn end, then
    /// delta, then the later updates for that seat.
    #[tokio::test]
    async fn a_settled_delta_holds_later_updates_for_its_seat_and_lets_others_flow() {
        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["proj", "proj2"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat_a = orchestrator();
        let seat_b = SessionSlot::orchestrator("TestOrg", "proj2");
        for seat in [&seat_a, &seat_b] {
            state.conversations.insert(
                seat,
                crate::transport::conversation::Conversation::new(live_frames(1), 0, 0),
            );
        }
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_two_seats(&state, &seat_a, &seat_b).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));

        fleet.emit(a_chat_update(&seat_a, turn_row(1)));
        fleet.emit(a_chat_update(&seat_a, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat_a, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat_a.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the delta build reached its hold");

        // Another seat's update crosses while seat A's build is held.
        fleet.emit(a_chat_update(&seat_b, a_said_row("b-1", "from b")));
        until(
            || {
                let frames = written.lock().expect("the frame log");
                chat_update_at(&frames, &seat_b, "b-1").is_some()
            },
            "another seat's update crossed while A's delta build was held",
        )
        .await;

        // A later update for A is buffered behind the in-flight delta; the
        // second B update is the fence proving the connection processed it.
        fleet.emit(a_chat_update(&seat_a, a_said_row("a-2", "later a")));
        fleet.emit(a_chat_update(&seat_b, a_said_row("b-2", "second b")));
        until(
            || {
                let frames = written.lock().expect("the frame log");
                chat_update_at(&frames, &seat_b, "b-2").is_some()
            },
            "the fence update crossed",
        )
        .await;
        assert!(
            chat_update_at(&written.lock().expect("the frame log"), &seat_a, "a-2").is_none(),
            "a later update for the settling seat waits behind its delta",
        );

        hold.release.add_permits(1);
        until(
            || {
                let frames = written.lock().expect("the frame log");
                settled_turns_positions(&frames).len() == 1
                    && chat_update_at(&frames, &seat_a, "a-2").is_some()
            },
            "the delta and then the held update crossed",
        )
        .await;
        {
            let frames = written.lock().expect("the frame log");
            let complete_at = turn_complete_at(&frames, &seat_a).expect("the turn end crossed");
            let delta_at = settled_turns_positions(&frames)[0];
            let later_at =
                chat_update_at(&frames, &seat_a, "a-2").expect("the later update crossed");
            assert!(complete_at < delta_at, "the delta follows its turn-end update");
            assert!(delta_at < later_at, "the later update for the same seat follows its delta");
            assert_eq!(
                settled_frame_uuids(&frames[delta_at]),
                vec!["u1".to_owned(), "a-1".to_owned(), "r1".to_owned()],
                "and the delta carries the turn's settled rows",
            );
        }
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A second turn end inside the pending queue gets its own delta in
    /// order**: the first delta lands, then the buffered turn-end update, then
    /// its delta, with the second turn's updates between them as emitted.
    #[tokio::test]
    async fn a_second_turn_end_in_the_pending_queue_gets_its_own_delta_in_order() {
        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["proj", "proj2"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat_a = orchestrator();
        let seat_b = SessionSlot::orchestrator("TestOrg", "proj2");
        for seat in [&seat_a, &seat_b] {
            state.conversations.insert(
                seat,
                crate::transport::conversation::Conversation::new(live_frames(1), 0, 0),
            );
        }
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_two_seats(&state, &seat_a, &seat_b).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));

        fleet.emit(a_chat_update(&seat_a, turn_row(1)));
        fleet.emit(a_chat_update(&seat_a, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat_a, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat_a.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the first delta build reached its hold");

        // A second turn ends while the first delta is in flight: every frame
        // lands in the pending queue, including its TurnComplete.
        fleet.emit(a_chat_update(&seat_a, turn_row(2)));
        fleet.emit(a_chat_update(&seat_a, a_said_row("a-2b", "second reply")));
        fleet.emit(a_chat_update(&seat_a, result_frame(2)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat_a.clone(), terminal_reason: None });
        fleet.emit(a_chat_update(&seat_b, a_said_row("b-1", "fence")));
        until(
            || {
                let frames = written.lock().expect("the frame log");
                chat_update_at(&frames, &seat_b, "b-1").is_some()
            },
            "the fence update crossed after the second turn end was buffered",
        )
        .await;
        {
            let frames = written.lock().expect("the frame log");
            assert!(
                settled_turns_positions(&frames).is_empty(),
                "no delta crossed while the first build held",
            );
            assert!(
                chat_update_at(&frames, &seat_a, "u2").is_none(),
                "the second turn's own updates are held behind the first delta",
            );
        }

        hold.release.add_permits(1);
        until(
            || {
                let frames = written.lock().expect("the frame log");
                settled_turns_positions(&frames).len() == 2
                    && chat_update_at(&frames, &seat_a, "u2").is_some()
            },
            "both deltas and the second turn's updates crossed",
        )
        .await;
        {
            let frames = written.lock().expect("the frame log");
            let turns_end = turn_complete_positions(&frames, &seat_a);
            assert_eq!(
                turns_end.len(),
                2,
                "two turn-end updates crossed for the seat: {turns_end:?}"
            );
            let deltas_at = settled_turns_positions(&frames);
            assert_eq!(deltas_at.len(), 2, "each turn end got its own delta: {deltas_at:?}");
            let second_turn_at = chat_update_at(&frames, &seat_a, "u2")
                .expect("the second turn's opening row crossed");
            assert!(turns_end[0] < deltas_at[0], "first delta follows the first turn end");
            assert!(
                deltas_at[0] < second_turn_at,
                "the second turn's updates follow the first delta, not overtake it",
            );
            assert!(
                second_turn_at < turns_end[1] && turns_end[1] < deltas_at[1],
                "the second turn end is forwarded after its rows and its delta follows it",
            );
            assert_eq!(
                settled_frame_uuids(&frames[deltas_at[0]]),
                vec!["u1".to_owned(), "a-1".to_owned(), "r1".to_owned()],
                "the first delta carries the first turn",
            );
            assert_eq!(
                settled_frame_uuids(&frames[deltas_at[1]]),
                vec!["u2".to_owned(), "a-2b".to_owned(), "r2".to_owned()],
                "the second delta carries the second turn",
            );
        }
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A turn end during a fresh subscribe read crosses after the
    /// snapshot**: the frames are held for the read, the snapshot lands
    /// first, then the replay forwards the turn-end update and its delta.
    #[tokio::test]
    async fn a_turn_end_during_a_fresh_subscribe_read_crosses_after_the_snapshot() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_page(&seat, Arc::clone(&hold));
        let Driven { to_server, written, driven, .. } = connection(&state);
        subscribed(&to_server, &seat);
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the subscribe read reached its page hold");

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        for _ in 0..40 {
            tokio::task::yield_now().await;
        }
        {
            let frames = written.lock().expect("the frame log");
            assert!(
                seat_snapshot_positions(&frames, &seat).is_empty(),
                "the snapshot is still held"
            );
            assert!(
                turn_complete_at(&frames, &seat).is_none(),
                "no live turn-end update crossed ahead of the snapshot",
            );
            assert!(
                settled_turns_positions(&frames).is_empty(),
                "no delta crossed ahead of the snapshot",
            );
        }

        hold.release.add_permits(1);
        until(
            || {
                seat_snapshot_in(&written, &seat)
                    && settled_turns_in(&written) == 1
                    && turn_complete_at(&written.lock().expect("the frame log"), &seat).is_some()
            },
            "the snapshot, replayed turn end and delta all crossed",
        )
        .await;
        {
            let frames = written.lock().expect("the frame log");
            let snapshot_at = seat_snapshot_positions(&frames, &seat)[0];
            let complete_at = turn_complete_at(&frames, &seat).expect("the turn end crossed");
            let delta_at = settled_turns_positions(&frames)[0];
            assert!(
                snapshot_at < complete_at,
                "the snapshot precedes the replayed turn-end update"
            );
            assert!(complete_at < delta_at, "the delta follows the replayed turn-end update");
            assert_eq!(
                settled_frame_uuids(&frames[delta_at]),
                vec!["u1".to_owned(), "a-1".to_owned(), "r1".to_owned()],
                "and carries the settled rows",
            );
        }
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A turn end during a re-subscribe read does not cross ahead of the
    /// snapshot**, and the replayed update reaches the client once.
    #[tokio::test]
    async fn a_turn_end_during_a_resubscribe_read_does_not_precede_the_snapshot() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_page(&seat, Arc::clone(&hold));
        subscribed(&to_server, &seat);
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the re-subscribe read reached its page hold");

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        for _ in 0..40 {
            tokio::task::yield_now().await;
        }
        {
            let frames = written.lock().expect("the frame log");
            assert_eq!(seat_snapshot_positions(&frames, &seat).len(), 1, "only the first snapshot");
            assert!(
                turn_complete_at(&frames, &seat).is_none(),
                "the turn end did not cross ahead of the re-subscribe snapshot",
            );
            assert!(
                settled_turns_positions(&frames).is_empty(),
                "no delta crossed ahead of the snapshot",
            );
        }

        hold.release.add_permits(1);
        until(
            || {
                let frames = written.lock().expect("the frame log");
                seat_snapshot_positions(&frames, &seat).len() == 2
                    && settled_turns_positions(&frames).len() == 1
                    && turn_complete_at(&frames, &seat).is_some()
            },
            "the second snapshot, one replayed turn end and its delta crossed",
        )
        .await;
        {
            let frames = written.lock().expect("the frame log");
            let snapshots = seat_snapshot_positions(&frames, &seat);
            let complete_positions = turn_complete_positions(&frames, &seat);
            assert_eq!(complete_positions.len(), 1, "the replayed turn end crossed exactly once");
            let delta_at = settled_turns_positions(&frames)[0];
            assert!(
                snapshots[1] < complete_positions[0],
                "the re-subscribe snapshot precedes the turn-end update",
            );
            assert!(complete_positions[0] < delta_at, "and the turn-end update precedes its delta");
        }
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A previous epoch's queued turn end never reads the new occupant's
    /// copy**: SessionReplaced moves the seat to a new epoch, an old turn end
    /// queued behind the in-flight delta is skipped (no catch-up, no span
    /// lookup), and only the new epoch's turn end produces a delta.
    #[tokio::test]
    async fn a_superseded_epoch_turn_end_sends_no_delta_and_no_catch_up() {
        let (captured, _guard) = catch_records();
        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["proj", "proj2"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        let other = SessionSlot::orchestrator("TestOrg", "proj2");
        for slot in [&seat, &other] {
            state.conversations.insert(
                slot,
                crate::transport::conversation::Conversation::new(live_frames(1), 0, 0),
            );
        }
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_two_seats(&state, &seat, &other).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));

        // Old epoch: one turn end starts a delta that parks at the hold.
        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "old reply")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the first delta build reached its hold");

        // A previous-epoch TurnComplete queued behind it (seq 5), then the
        // seat's new epoch: SessionReplaced, frames numbered 1..4, and a new
        // turn end at seq 5 - the same seq the queued old frame carried.
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        fleet.emit(a_session_replaced(&seat, "6c2d3e4f-5a60-4b71-c829-0d1e2f3a4b5c"));
        fleet.emit(a_chat_update(&seat, turn_row(7)));
        fleet.emit(a_chat_update(&seat, a_said_row("n-a1", "new reply one")));
        fleet.emit(a_chat_update(&seat, a_said_row("n-a2", "new reply two")));
        fleet.emit(a_chat_update(&seat, result_frame(7)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        // The other seat's update is the fence: once it crosses, the
        // connection has processed every old/new seat update above.
        fleet.emit(a_chat_update(&other, a_said_row("o-1", "fence")));
        until(
            || {
                let frames = written.lock().expect("the frame log");
                chat_update_at(&frames, &other, "o-1").is_some()
            },
            "the fence update crossed after the epoch's updates were buffered",
        )
        .await;

        hold.release.add_permits(1);
        until(|| settled_turns_in(&written) == 1, "only the new epoch's turn-end delta crossed")
            .await;
        {
            let frames = written.lock().expect("the frame log");
            let completes = turn_complete_positions(&frames, &seat);
            assert_eq!(
                completes.len(),
                3,
                "two old turn ends and one new one crossed: {completes:?}"
            );
            let replaced_at = frames
                .iter()
                .position(|frame| {
                    matches!(
                        frame,
                        ServerMessage::Update { update, .. }
                            if matches!(&**update, SessionUpdate::SessionReplaced { key, .. } if key == &seat)
                    )
                })
                .expect("SessionReplaced crossed");
            assert!(completes[1] < replaced_at, "the queued old turn end crossed before the seal");
            assert!(replaced_at < completes[2], "the new epoch's turn end crossed after the seal");
            let deltas_at = settled_turns_positions(&frames);
            assert_eq!(deltas_at.len(), 1, "the stale turn ends produced no delta");
            assert!(
                !frames
                    .iter()
                    .any(|frame| matches!(frame, ServerMessage::SettledTurns { reread: true, .. })),
                "and no reread cue for a stale epoch",
            );
            assert!(completes[2] < deltas_at[0], "the delta follows the new epoch's turn end");
            let uuids = settled_frame_uuids(&frames[deltas_at[0]]);
            assert_eq!(
                uuids,
                vec!["u7".to_owned(), "n-a1".to_owned(), "n-a2".to_owned(), "r7".to_owned(),],
                "the delta carries the new occupant's rows, never the old turn's",
            );
            assert!(
                !uuids.iter().any(|uuid| uuid == "u1" || uuid == "a-1" || uuid == "r1"),
                "and none of the old epoch's rows",
            );
        }
        let stale_records = records(&captured, "settled_turns_stale_epoch");
        assert!(
            stale_records.iter().any(|record| record["seq"] == 5 && record["scheduled_epoch"] == 0),
            "the queued old turn end was skipped as stale before catch-up: {stale_records:?}",
        );
        assert!(
            records(&captured, "seat_copy_behind").is_empty(),
            "the stale turn end burned no catch-up behind its epoch: {:?}",
            records(&captured, "seat_copy_behind"),
        );
        assert!(
            records(&captured, "settled_turns_copy_behind").is_empty(),
            "and logged no copy-behind failure: {:?}",
            records(&captured, "settled_turns_copy_behind"),
        );
        assert!(
            records(&captured, "settled_turns_span_missing").is_empty(),
            "and never looked up a span for the old epoch's seq: {:?}",
            records(&captured, "settled_turns_span_missing"),
        );
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A subscriber to another seat receives no settled delta for seat A's
    /// turn end**, while seat A's own subscriber does.
    #[tokio::test]
    async fn another_seats_subscriber_receives_no_settled_turns() {
        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["proj", "proj2"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat_a = orchestrator();
        let seat_b = SessionSlot::orchestrator("TestOrg", "proj2");
        for seat in [&seat_a, &seat_b] {
            state.conversations.insert(
                seat,
                crate::transport::conversation::Conversation::new(live_frames(1), 0, 0),
            );
        }
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_a, written_a, driven_a) = subscribe_session_seat(&state, &seat_a).await;
        let (to_b, written_b, driven_b) = subscribe_session_seat(&state, &seat_b).await;

        fleet.emit(a_chat_update(&seat_a, turn_row(1)));
        fleet.emit(a_chat_update(&seat_a, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat_a, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat_a.clone(), terminal_reason: None });
        until(
            || settled_turns_in(&written_a) == 1,
            "seat A's subscriber received its settled delta",
        )
        .await;

        let pongs = pongs_in(&written_b);
        send_ping(&to_b);
        until(
            || pongs_in(&written_b) > pongs,
            "the other seat's connection answered a ping after seat A's turn end",
        )
        .await;
        assert_eq!(settled_turns_in(&written_b), 0, "no settled delta crossed to the other seat");
        assert!(
            turn_complete_at(&written_b.lock().expect("the frame log"), &seat_a).is_none(),
            "and no seat-A turn-end update reached it either",
        );
        drop(to_a);
        drop(to_b);
        let _ = driven_a.await;
        let _ = driven_b.await;
        drop(fold);
    }

    /// **The settled delta is bounded by the configured `more_page_cap_kb`
    /// and capped by `tool_record_cap_kb`** through the connection path, not
    /// only in a wire unit test.
    #[tokio::test]
    async fn settled_turns_are_bounded_by_the_configured_caps() {
        let dir = tempfile::tempdir().expect("a config dir of its own");
        let fleet = crate::testing::Fleet::in_dir_with_server(
            dir.path(),
            &[("TestOrg", &["proj"])],
            "[server]\nmore_page_cap_kb = 1\ntool_record_cap_kb = 1\n",
        )
        .expect("a fleet");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        for at in 1..=20u32 {
            fleet.emit(a_chat_update(
                &seat,
                a_said_row(&format!("l{at}"), &format!("long reply {at} {}", "y".repeat(200))),
            ));
        }
        fleet.emit(a_chat_update(&seat, a_tool_record_row("big-1", 20_000)));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        until(|| settled_turns_in(&written) == 1, "the capped, budgeted delta crossed").await;
        let turns = {
            let frames = written.lock().expect("the frame log");
            let settled = frames
                .iter()
                .find(|frame| matches!(frame, ServerMessage::SettledTurns { .. }))
                .expect("the delta crossed");
            let ServerMessage::SettledTurns { turns, .. } = settled else {
                panic!("the settled frame is a settled_turns message")
            };
            turns.clone()
        };
        assert!(!turns.is_empty(), "the delta serves at least its newest piece");
        let bytes: usize = turns
            .iter()
            .map(|turn| serde_json::to_string(turn).expect("the turn encodes").len() + 1)
            .sum();
        assert!(
            bytes <= 1_024,
            "the delta is held to the configured 1 KB more_page_cap_kb: {bytes} bytes",
        );
        let uuids: Vec<String> = turns.iter().flat_map(settled_turn_uuids).collect();
        assert!(
            !uuids.iter().any(|uuid| uuid == "l1"),
            "the oldest rows are cut by the configured budget, not re-sent: {uuids:?}",
        );
        let record = turns
            .iter()
            .flat_map(|turn| turn.messages.iter())
            .find(|frame| frame["uuid"] == "big-1")
            .and_then(|frame| frame.get("tool_use_result"))
            .cloned()
            .expect("the big row is kept as the newest rows and bounded");
        assert_eq!(record["omitted"], true, "the configured 1 KB record cap bounded it: {record}");
        assert!(
            record["bytes"].as_u64().is_some_and(|bytes| bytes > 20_000),
            "and the marker names how much it weighed: {record}",
        );
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **Two subscribers to the same seat receive the same settled delta**,
    /// built once: the first claims the build and parks at a hold while the
    /// second waits on the single flight, then shares the cached frame.
    #[tokio::test]
    async fn two_subscribers_share_one_settled_delta() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_a, written_a, driven_a) = subscribe_session_seat(&state, &seat).await;
        let (to_b, written_b, driven_b) = subscribe_session_seat(&state, &seat).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the first subscriber's build reached its hold");
        until(
            || state.conversations.settled_waiters() >= 1,
            "the second subscriber waited on the first subscriber's in-flight build",
        )
        .await;

        hold.release.add_permits(1);
        until(
            || settled_turns_in(&written_a) == 1 && settled_turns_in(&written_b) == 1,
            "both subscribers received their settled delta",
        )
        .await;
        let turns_of = |written: &Arc<Mutex<Vec<ServerMessage>>>| {
            let frames = written.lock().expect("the frame log");
            let frame = frames
                .iter()
                .find(|frame| matches!(frame, ServerMessage::SettledTurns { .. }))
                .expect("the settled delta crossed");
            settled_frame_uuids(frame)
        };
        let first = turns_of(&written_a);
        let second = turns_of(&written_b);
        assert_eq!(first, vec!["u1".to_owned(), "a-1".to_owned(), "r1".to_owned()]);
        assert_eq!(second, first, "both subscribers saw the same settled rows");
        assert_eq!(
            state.conversations.settled_builds(),
            1,
            "one build served both subscribers; the second reused the cached frame",
        );
        assert_eq!(state.conversations.settled_flights(), 0, "the claim was cleaned up");
        let epoch = state.conversations.stream_epoch(&seat);
        let key = SettledDeltaKey::new(
            &seat,
            4,
            epoch,
            None,
            state.surface.more_page_cap_bytes(),
            state.surface.tool_record_cap_bytes(),
        );
        assert!(
            matches!(state.conversations.cached_settled_delta(&key), SettledDeltaLookup::Frame(_)),
            "the built delta is cached under its budget and cap for the next subscriber",
        );
        drop(to_a);
        drop(to_b);
        let _ = driven_a.await;
        let _ = driven_b.await;
        drop(fold);
    }

    /// **A completed delta is served from the cache without rebuilding**, for
    /// both a built frame and an empty span (`Nothing`): the build count stays
    /// put on the second ask.
    #[tokio::test]
    async fn a_completed_delta_cache_is_hit_without_rebuilding() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        until(
            || {
                state
                    .conversations
                    .get(&seat)
                    .is_some_and(|held| held.lock().turn_end_span(4).is_some())
            },
            "the fold recorded the turn-end span",
        )
        .await;
        let epoch = state.conversations.stream_epoch(&seat);
        let epochs = Arc::new(std::sync::Mutex::new(HashMap::from([(seat.clone(), epoch)])));
        let first = build_settle_outcome(&state, Arc::clone(&epochs), &seat, 4, epoch, false).await;
        assert!(first.frame.is_some(), "the first build produces the delta frame");
        assert_eq!(state.conversations.settled_builds(), 1, "the first caller built the delta");
        let second =
            build_settle_outcome(&state, Arc::clone(&epochs), &seat, 4, epoch, false).await;
        assert!(second.frame.is_some(), "the second caller is served from the cache");
        assert_eq!(
            state.conversations.settled_builds(),
            1,
            "the completed delta was served from the cache without rebuilding",
        );

        // The `Nothing` entry: a second turn end whose span settled nothing.
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        until(
            || {
                state
                    .conversations
                    .get(&seat)
                    .is_some_and(|held| held.lock().turn_end_span(5).is_some())
            },
            "the second turn-end span was recorded",
        )
        .await;
        let empty = build_settle_outcome(&state, Arc::clone(&epochs), &seat, 5, epoch, false).await;
        assert!(empty.frame.is_none(), "an empty span sends no frame");
        assert_eq!(state.conversations.settled_builds(), 2, "the empty span was built once");
        let cached =
            build_settle_outcome(&state, Arc::clone(&epochs), &seat, 5, epoch, false).await;
        assert!(cached.frame.is_none(), "a cached empty span sends no frame either");
        assert_eq!(
            state.conversations.settled_builds(),
            2,
            "the Nothing entry was served from the cache without rebuilding",
        );
        let key = SettledDeltaKey::new(
            &seat,
            5,
            epoch,
            None,
            state.surface.more_page_cap_bytes(),
            state.surface.tool_record_cap_bytes(),
        );
        assert!(
            matches!(state.conversations.cached_settled_delta(&key), SettledDeltaLookup::Nothing),
            "the empty span is cached as Nothing",
        );
        drop(fold);
    }

    /// **A turn end whose copy lost its span logs the loss and sends the
    /// explicit reread cue**, while a genuinely empty span stays quiet.
    #[tokio::test]
    async fn a_turn_end_with_no_recorded_span_logs_and_answers_a_reread_cue() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        state.conversations.consumed(&seat, 42);
        let epochs = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let outcome = build_settle_outcome(&state, epochs, &seat, 42, 0, false).await;
        let Message::Text(text) = outcome.frame.expect("a missing span answers a reread cue")
        else {
            panic!("a plain connection receives a text frame")
        };
        let ServerMessage::SettledTurns { slot, turns, seq, reread } =
            serde_json::from_str(&text).expect("the cue decodes")
        else {
            panic!("the cue is a settled_turns frame")
        };
        assert_eq!(slot, seat, "the cue names the seat");
        assert!(turns.is_empty(), "a reread cue carries no turns");
        assert_eq!(seq, 42, "the cue carries the turn end's seq");
        assert!(reread, "the cue sets reread true");
        let missing = records(&captured, "settled_turns_span_missing");
        assert_eq!(missing.len(), 1, "the loss is logged once: {missing:?}");
        assert_eq!(missing[0]["seq"], 42);
        assert_eq!(missing[0]["slot"], seat.display());
    }

    /// A `Connected`/`SessionReplaced` seal with the given occupant and
    /// history, for the reseed tests.
    fn connected_seal(
        seat: &SessionSlot,
        session_id: &str,
        history: Vec<forge_primitives::Message>,
    ) -> SessionUpdate {
        SessionUpdate::Connected {
            key: seat.clone(),
            session_id: forge_primitives::SessionId::from(session_id),
            cwd: "/tmp".to_owned(),
            current_model: forge_primitives::runtime::CurrentModel::new(
                "claude-opus-5",
                "Opus",
                "Opus 5",
            ),
            available_models: Vec::new(),
            mode: None,
            history,
            dropped: 0,
            compaction_count: 0,
        }
    }

    /// **A same-session-id reseed refuses an old-epoch build that reached its
    /// write after the clear, and the new epoch's reused seq serves its own
    /// rows under its own epoch key.**
    #[tokio::test]
    async fn a_same_session_id_reseed_rejects_an_old_epoch_build_and_reuses_its_seq() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_write(Arc::clone(&hold));

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("old-1", "old reply")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the old-epoch build reached its write hold");
        assert_eq!(settled_turns_in(&written), 0, "the old build has not written its delta yet");

        // A same-session-id reseed: the fold reseeds the copy, bumping its
        // epoch and generation and clearing its cached deltas while the old
        // build is parked before its write; numbering restarts from 1.
        let session_id = "6c2d3e4f-5a60-4b71-c829-0d1e2f3a4b5c";
        fleet.emit(connected_seal(&seat, session_id, Vec::new()));
        until(
            || state.conversations.stream_epoch(&seat) == 1,
            "the fold applied the reseed to the copy",
        )
        .await;
        hold.release.add_permits(1);
        until(
            || {
                let frames = written.lock().expect("the frame log");
                frames.iter().any(|frame| {
                    matches!(
                        frame,
                        ServerMessage::Update { update, .. }
                            if matches!(&**update, SessionUpdate::Connected { key, .. } if key == &seat)
                    )
                })
            },
            "the reseed seal crossed once the old outcome released the seat",
        )
        .await;
        assert_eq!(
            settled_turns_in(&written),
            0,
            "the old-epoch build wrote no delta after the reseed cleared the cache",
        );
        let stale_records = records(&captured, "settled_turns_stale_epoch");
        assert!(
            stale_records.iter().any(|record| record["seq"] == 4 && record["scheduled_epoch"] == 0),
            "the old build was refused as stale: {stale_records:?}",
        );

        // The new epoch's own turn end reuses seq 4 (numbering restarted at
        // the seal) and gets its own rows under a new epoch key.
        fleet.emit(a_chat_update(&seat, turn_row(7)));
        fleet.emit(a_chat_update(&seat, a_said_row("new-1", "new reply")));
        fleet.emit(a_chat_update(&seat, result_frame(7)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        until(
            || settled_turns_in(&written) == 1,
            "the new epoch's turn end produced its own delta at the reused seq",
        )
        .await;
        {
            let frames = written.lock().expect("the frame log");
            let seal_at = frames
                .iter()
                .position(|frame| {
                    matches!(
                        frame,
                        ServerMessage::Update { update, .. }
                            if matches!(&**update, SessionUpdate::Connected { key, .. } if key == &seat)
                    )
                })
                .expect("the reseed seal crossed");
            let delta_at = settled_turns_positions(&frames)[0];
            assert!(seal_at < delta_at, "the new epoch's delta follows the reseed seal");
            assert_eq!(
                settled_frame_uuids(&frames[delta_at]),
                vec!["u7".to_owned(), "new-1".to_owned(), "r7".to_owned()],
                "the new epoch's same seq serves only its own rows",
            );
        }
        let epoch = state.conversations.stream_epoch(&seat);
        assert_eq!(epoch, 1);
        let key = SettledDeltaKey::new(
            &seat,
            4,
            epoch,
            None,
            state.surface.more_page_cap_bytes(),
            state.surface.tool_record_cap_bytes(),
        );
        assert!(
            matches!(state.conversations.cached_settled_delta(&key), SettledDeltaLookup::Frame(_)),
            "the new epoch's delta is cached under its epoch key",
        );
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A build whose copy generation moved before its cache write is
    /// refused and answers the reread cue**: the stale frame is neither cached
    /// nor sent, a generation-only move while the epoch stayed current is not
    /// silent, and the seat is released for later updates.
    #[tokio::test]
    async fn a_copy_generation_moved_under_a_build_refuses_its_cache_write() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_write(Arc::clone(&hold));

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("g-1", "reply")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the build parked before its cache write");
        // A fresh copy replaces the seat's copy in place: same epoch, new
        // generation.
        state.conversations.replace(
            &seat,
            crate::transport::conversation::Conversation::new(live_frames(1), 0, 0),
        );
        hold.release.add_permits(1);
        fleet.emit(a_chat_update(&seat, a_said_row("after-gen", "later")));
        until(
            || {
                let frames = written.lock().expect("the frame log");
                chat_update_at(&frames, &seat, "after-gen").is_some()
            },
            "the stale build released the seat for a later update",
        )
        .await;
        assert_eq!(
            settled_turns_in(&written),
            1,
            "one reread cue, no delta: the stale-generation write sent none",
        );
        assert_eq!(
            settled_rereads_in(&written),
            1,
            "a generation-only move answers the reread cue",
        );
        let rejected = records(&captured, "settled_turns_stale_generation");
        assert_eq!(
            rejected.len(),
            1,
            "the cache write was refused once the copy generation moved: {rejected:?}",
        );
        assert_eq!(rejected[0]["seq"], 4);
        assert_eq!(rejected[0]["level"], "DEBUG", "a same-epoch generation move is debug");
        let key = SettledDeltaKey::new(
            &seat,
            4,
            0,
            None,
            state.surface.more_page_cap_bytes(),
            state.surface.tool_record_cap_bytes(),
        );
        assert!(
            matches!(state.conversations.cached_settled_delta(&key), SettledDeltaLookup::Miss),
            "nothing stale was left in the cache",
        );
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **An old-epoch build running while the fold reseeds, before the
    /// connection loop has read any seal, is refused on the copy's epoch
    /// before catch-up**: it never burns a catch-up behind the new copy's
    /// seq and never sends the new occupant's rows ahead of the seal.
    #[tokio::test]
    async fn an_old_epoch_build_skips_catch_up_when_the_fold_reseeded_before_the_seal_was_read() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("old-1", "old reply")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the old build reached its hold");
        until(
            || {
                state
                    .conversations
                    .get(&seat)
                    .is_some_and(|held| held.lock().turn_end_span(4).is_some())
            },
            "the fold applied the old turn end before the manual reseed",
        )
        .await;
        // The fold reseeds the copy for a new run while this connection's loop
        // has read no seal: only the copy's epoch moves.
        let new_run = connected_seal(
            &seat,
            "6c2d3e4f-5a60-4b71-c829-0d1e2f3a4b5c",
            vec![turn_row(7), a_said_row("new-seed", "new occupant row")],
        );
        state.conversations.apply_at(&new_run, None, Some(1));
        assert_eq!(
            state.conversations.stream_epoch(&seat),
            1,
            "the fold's copy moved to the new epoch",
        );
        hold.release.add_permits(1);
        fleet.emit(a_chat_update(&seat, a_said_row("after-old", "later")));
        until(
            || {
                let frames = written.lock().expect("the frame log");
                chat_update_at(&frames, &seat, "after-old").is_some()
            },
            "the stale build released the seat for a later update",
        )
        .await;
        assert_eq!(
            settled_turns_in(&written),
            0,
            "the old-epoch build sent no delta, old rows or new occupant's",
        );
        assert_eq!(settled_rereads_in(&written), 0, "nor a reread cue for the stale epoch");
        let stale_records = records(&captured, "settled_turns_stale_epoch");
        assert!(
            stale_records.iter().any(|record| record["seq"] == 4
                && record["scheduled_epoch"] == 0
                && record["copy_epoch"] == 1),
            "the build was refused on the copy's epoch before catch-up: {stale_records:?}",
        );
        assert!(
            records(&captured, "seat_copy_behind").is_empty(),
            "the stale build ran no catch-up: {:?}",
            records(&captured, "seat_copy_behind"),
        );
        assert!(
            records(&captured, "settled_turns_copy_behind").is_empty(),
            "and logged no copy-behind failure: {:?}",
            records(&captured, "settled_turns_copy_behind"),
        );
        assert!(
            records(&captured, "settled_turns_span_missing").is_empty(),
            "and classified no lost span: {:?}",
            records(&captured, "settled_turns_span_missing"),
        );

        // The real seal crosses; a follow-up turn end settles after it, never
        // ahead of it, with the new run's rows only.
        fleet.emit(a_session_replaced(&seat, "6c2d3e4f-5a60-4b71-c829-0d1e2f3a4b5c"));
        until(
            || {
                let frames = written.lock().expect("the frame log");
                frames.iter().any(|frame| {
                    matches!(
                        frame,
                        ServerMessage::Update { update, .. }
                            if matches!(&**update, SessionUpdate::SessionReplaced { key, .. } if key == &seat)
                    )
                })
            },
            "the seal crossed",
        )
        .await;
        fleet.emit(a_chat_update(&seat, turn_row(7)));
        fleet.emit(a_chat_update(&seat, a_said_row("new-1", "new reply")));
        fleet.emit(a_chat_update(&seat, result_frame(7)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        until(|| settled_turns_in(&written) == 1, "the follow-up turn end settled after the seal")
            .await;
        {
            let frames = written.lock().expect("the frame log");
            let replaced_at = frames
                .iter()
                .position(|frame| {
                    matches!(
                        frame,
                        ServerMessage::Update { update, .. }
                            if matches!(&**update, SessionUpdate::SessionReplaced { key, .. } if key == &seat)
                    )
                })
                .expect("the seal crossed");
            let delta_at = settled_turns_positions(&frames)[0];
            assert!(
                replaced_at < delta_at,
                "the new occupant's rows never cross ahead of SessionReplaced",
            );
            assert_eq!(
                settled_frame_uuids(&frames[delta_at]),
                vec!["u7".to_owned(), "new-1".to_owned(), "r7".to_owned()],
                "and the delta carries only the new run's rows",
            );
        }
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A reseed race that leaves the span missing is classified as stale at
    /// debug**, not logged as a genuine `settled_turns_span_missing` loss.
    #[tokio::test]
    async fn a_reseed_race_missing_span_is_logged_as_stale_debug() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(Vec::new(), 0, 0));
        state.conversations.consumed(&seat, 42);
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_write(Arc::clone(&hold));
        let epochs = Arc::new(std::sync::Mutex::new(HashMap::from([(seat.clone(), 0)])));
        let driver_state = Arc::clone(&state);
        let driver_seat = seat.clone();
        let driver_hold = Arc::clone(&hold);
        let driver = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(10), driver_hold.entered.notified())
                .await
                .expect("the build reached its write hold");
            let new_run =
                connected_seal(&driver_seat, "6c2d3e4f-5a60-4b71-c829-0d1e2f3a4b5c", Vec::new());
            driver_state.conversations.apply_at(&new_run, None, Some(1));
            driver_hold.release.add_permits(1);
        });
        let outcome = build_settle_outcome(&state, epochs, &seat, 42, 0, false).await;
        driver.await.expect("the driver completed");
        assert!(outcome.frame.is_none(), "a stale missing span sends no delta");
        let missing = records(&captured, "settled_turns_span_missing");
        assert!(missing.is_empty(), "the reseed race is not a genuine missing span: {missing:?}");
        let stale_records = records(&captured, "settled_turns_stale_epoch");
        assert_eq!(stale_records.len(), 1, "the race is logged once as stale: {stale_records:?}");
        assert_eq!(stale_records[0]["seq"], 42);
        assert_eq!(stale_records[0]["scheduled_epoch"], 0);
        assert_eq!(stale_records[0]["copy_epoch"], 1);
        assert_eq!(stale_records[0]["level"], "DEBUG", "a reseed race is debug, not a warning");
    }

    /// **A rendered turn spanning two Results settles each TurnComplete with
    /// only the new suffix rows and the same key on both deltas.**
    #[tokio::test]
    async fn a_rendered_turn_spanning_two_results_settles_its_suffix_with_one_key() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(Vec::new(), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        until(|| settled_turns_in(&written) == 1, "the first turn end's delta crossed").await;
        fleet.emit(a_chat_update(&seat, a_said_row("a-2", "reply 2")));
        fleet.emit(a_chat_update(&seat, result_frame(2)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        until(|| settled_turns_in(&written) == 2, "the second turn end's delta crossed").await;

        {
            let frames = written.lock().expect("the frame log");
            let deltas = settled_turns_positions(&frames);
            assert_eq!(deltas.len(), 2, "each turn end sent one delta");
            assert_eq!(
                settled_frame_uuids(&frames[deltas[0]]),
                vec!["u1".to_owned(), "a-1".to_owned(), "r1".to_owned()],
                "the first delta serves the opening rows",
            );
            assert_eq!(
                settled_frame_uuids(&frames[deltas[1]]),
                vec!["a-2".to_owned(), "r2".to_owned()],
                "the second delta serves only the suffix rows",
            );
            let key_of = |frame: &ServerMessage| -> Option<String> {
                let ServerMessage::SettledTurns { turns, .. } = frame else {
                    panic!("expected a settled_turns frame")
                };
                turns.first().and_then(|turn| turn.key.clone())
            };
            let first_key = key_of(&frames[deltas[0]]);
            assert!(first_key.is_some(), "precondition: the first Result named the turn");
            assert_eq!(
                key_of(&frames[deltas[1]]),
                first_key,
                "both deltas name the rendered turn with the same stable key",
            );
            let completes = turn_complete_positions(&frames, &seat);
            assert!(completes[1] < deltas[1], "the second delta follows the second turn end");
        }
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A panicking build still releases the seat**: its guard sends a
    /// no-delta outcome, so updates buffered behind it cross and the seat is
    /// not wedged.
    #[tokio::test]
    async fn a_panicking_settled_build_releases_the_seat_for_later_updates() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));
        state.conversations.panic_the_next_settled_delta();

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the build reached its hold before panicking");
        fleet.emit(a_chat_update(&seat, a_said_row("after-panic", "later row")));
        hold.release.add_permits(1);
        until(
            || {
                let frames = written.lock().expect("the frame log");
                chat_update_at(&frames, &seat, "after-panic").is_some()
            },
            "a later update crossed after the panicked build released the seat",
        )
        .await;
        assert_eq!(settled_turns_in(&written), 1, "the panicked build sent a reread cue");
        {
            let frames = written.lock().expect("the frame log");
            let settled_at = settled_turns_positions(&frames)[0];
            let ServerMessage::SettledTurns { turns, seq, reread, .. } = &frames[settled_at] else {
                panic!("the settled frame is a settled_turns message")
            };
            assert!(turns.is_empty(), "a reread cue carries no turns");
            assert_eq!(*seq, 4, "the cue carries the turn end's seq");
            assert!(*reread, "the guard sends the explicit reread cue");
        }
        let panics = records(&captured, "settled_turns_task_panicked");
        assert_eq!(panics.len(), 1, "the panic guard logged once: {panics:?}");
        assert_eq!(panics[0]["slot"], seat.display());
        assert_eq!(panics[0]["seq"], 4);
        assert_eq!(panics[0]["level"], "ERROR", "a panicking build is forge's own error");
        assert_eq!(state.conversations.settled_flights(), 0, "the build claim was cleaned up");
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **The pending queue behind an in-flight delta is bounded**: the oldest
    /// held update is dropped with a warning naming the seat, and the newest
    /// held updates cross once the delta releases.
    #[tokio::test]
    async fn a_settled_pending_queue_is_bounded_and_logs_its_drops() {
        let (captured, _guard) = catch_records();
        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["proj", "proj2"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat_a = orchestrator();
        let seat_b = SessionSlot::orchestrator("TestOrg", "proj2");
        for seat in [&seat_a, &seat_b] {
            state.conversations.insert(
                seat,
                crate::transport::conversation::Conversation::new(live_frames(1), 0, 0),
            );
        }
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_two_seats(&state, &seat_a, &seat_b).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));

        fleet.emit(a_chat_update(&seat_a, turn_row(1)));
        fleet.emit(a_chat_update(&seat_a, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat_a, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat_a.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the delta build reached its hold");
        let cap = MAX_HELD_SETTLE_FRAMES;
        for at in 0..=cap {
            fleet.emit(a_chat_update(&seat_a, a_said_row(&format!("p{at}"), "held row")));
        }
        fleet.emit(a_chat_update(&seat_b, a_said_row("fence", "fence")));
        until(
            || {
                let frames = written.lock().expect("the frame log");
                chat_update_at(&frames, &seat_b, "fence").is_some()
            },
            "the fence crossed after the pending queue overflowed",
        )
        .await;
        let newest = format!("p{cap}");
        assert!(
            chat_update_at(&written.lock().expect("the frame log"), &seat_a, &newest).is_none(),
            "held updates do not cross while the build is in flight",
        );
        assert!(
            records(&captured, "settled_turns_pending_capped").is_empty(),
            "the cap warning is emitted once the queue drains, not per dropped frame",
        );
        hold.release.add_permits(1);
        until(
            || {
                let frames = written.lock().expect("the frame log");
                settled_turns_positions(&frames).len() == 1
                    && chat_update_at(&frames, &seat_a, &newest).is_some()
            },
            "the delta and the newest held update crossed",
        )
        .await;
        let drops = records(&captured, "settled_turns_pending_capped");
        assert_eq!(drops.len(), 1, "the overflow is logged once when the queue drains: {drops:?}");
        assert_eq!(drops[0]["slot"], seat_a.display());
        assert_eq!(drops[0]["cap"], cap as u64);
        assert_eq!(drops[0]["dropped"], 1, "one oldest ringed update was dropped");
        assert_eq!(drops[0]["variant"], "ChatAppended", "the drop names the frame's variant");
        assert_eq!(drops[0]["seq"], 5, "and its seq");
        {
            let frames = written.lock().expect("the frame log");
            assert!(
                chat_update_at(&frames, &seat_a, "p0").is_none(),
                "the oldest held update was dropped to keep the bound",
            );
        }
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **Unsubscribing a completed seat clears the updates buffered behind
    /// its in-flight delta**: after the outcome releases, none of them is
    /// written, and a later update still crosses once the seat is watched
    /// again.
    #[tokio::test]
    async fn an_unsubscribed_seat_keeps_no_buffered_updates_after_its_delta_releases() {
        let (captured, _guard) = catch_records();
        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["proj", "proj2"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat_a = orchestrator();
        let seat_b = SessionSlot::orchestrator("TestOrg", "proj2");
        for seat in [&seat_a, &seat_b] {
            state.conversations.insert(
                seat,
                crate::transport::conversation::Conversation::new(live_frames(1), 0, 0),
            );
        }
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_two_seats(&state, &seat_a, &seat_b).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));

        fleet.emit(a_chat_update(&seat_a, turn_row(1)));
        fleet.emit(a_chat_update(&seat_a, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat_a, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat_a.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the delta build reached its hold");
        fleet.emit(a_chat_update(&seat_a, a_said_row("buffered", "buffered row")));
        fleet.emit(a_chat_update(&seat_b, a_said_row("fence", "fence")));
        until(
            || {
                let frames = written.lock().expect("the frame log");
                chat_update_at(&frames, &seat_b, "fence").is_some()
            },
            "the buffered update was queued before the unsubscribe",
        )
        .await;
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Unsubscribe {
                    what: Subject::Session(seat_a.clone()),
                })
                .expect("the unsubscribe encodes")
                .into(),
            ))
            .expect("the unsubscribe goes");
        let pongs = pongs_in(&written);
        send_ping(&to_server);
        until(|| pongs_in(&written) > pongs, "the unsubscribe was handled").await;
        let dropped = records(&captured, "settled_turns_pending_dropped");
        assert!(
            dropped.iter().any(|record| record["slot"] == seat_a.display()),
            "the unsubscribe cleared the seat's pending queue: {dropped:?}",
        );
        hold.release.add_permits(1);
        until(
            || records(&captured, "settled_turns_unsubscribed").len() == 1,
            "the released outcome dropped the delta for the unsubscribed seat",
        )
        .await;
        assert_eq!(settled_turns_in(&written), 0, "no delta was sent to the unsubscribed seat");
        assert!(
            chat_update_at(&written.lock().expect("the frame log"), &seat_a, "buffered").is_none(),
            "the update buffered before the unsubscribe was not written after release",
        );
        // Re-subscribe and emit a later update: it crosses, proving the
        // outcome cleared its in-flight mark.
        subscribed(&to_server, &seat_a);
        fleet.emit(a_chat_update(&seat_a, a_said_row("fresh", "fresh row")));
        until(
            || {
                let frames = written.lock().expect("the frame log");
                chat_update_at(&frames, &seat_a, "fresh").is_some()
            },
            "a later update crossed after the released delta cleared its in-flight mark",
        )
        .await;
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **Releasing an in-flight session read still forwards the frames it
    /// captured when a remaining watched subject covers them**: Home keeps
    /// hearing a seat update the read had held.
    #[tokio::test]
    async fn a_released_read_replays_frames_a_remaining_subscription_covers() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        let other = SessionSlot::orchestrator("TestOrg", "proj2");
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(Vec::new(), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let Driven { to_server, written, driven, .. } = connection(&state);
        subscribed_home(&to_server, &written).await;
        let page_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_page(&seat, Arc::clone(&page_hold));
        subscribed(&to_server, &seat);
        tokio::time::timeout(Duration::from_secs(10), page_hold.entered.notified())
            .await
            .expect("the session read reached its page hold");

        let cancelled = |slot: &SessionSlot| SessionUpdate::TurnCancelled { key: slot.clone() };
        fleet.emit(cancelled(&seat));
        fleet.emit(cancelled(&other));
        let cancelled_update = |frames: &[ServerMessage], slot: &SessionSlot| {
            frames.iter().position(|frame| {
                matches!(
                    frame,
                    ServerMessage::Update { update, .. }
                        if matches!(&**update, SessionUpdate::TurnCancelled { key } if key == slot)
                )
            })
        };
        until(
            || {
                let frames = written.lock().expect("the frame log");
                cancelled_update(&frames, &other).is_some()
            },
            "the second update crossed, so the seat's update was captured by the read",
        )
        .await;
        assert!(
            cancelled_update(&written.lock().expect("the frame log"), &seat).is_none(),
            "the read's own seat update is held until the read is released",
        );
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Unsubscribe {
                    what: Subject::Session(seat.clone()),
                })
                .expect("the release encodes")
                .into(),
            ))
            .expect("the release goes");
        until(
            || {
                let frames = written.lock().expect("the frame log");
                cancelled_update(&frames, &seat).is_some()
            },
            "the released read replayed the update Home still covers",
        )
        .await;
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A delta finished during a re-subscribe read waits for the snapshot**:
    /// the outcome defers behind the in-flight read and crosses after the
    /// snapshot.
    #[tokio::test]
    async fn a_settled_delta_deferred_behind_a_resubscribe_read_crosses_after_the_snapshot() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;
        let settle_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&settle_hold));

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), settle_hold.entered.notified())
            .await
            .expect("the delta build reached its hold");
        let page_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_page(&seat, Arc::clone(&page_hold));
        subscribed(&to_server, &seat);
        tokio::time::timeout(Duration::from_secs(10), page_hold.entered.notified())
            .await
            .expect("the re-subscribe read reached its page hold");

        settle_hold.release.add_permits(1);
        until(
            || !records(&captured, "settled_turns_deferred").is_empty(),
            "the finished delta deferred behind the in-flight read",
        )
        .await;
        page_hold.release.add_permits(1);
        until(|| settled_turns_in(&written) == 1, "the deferred delta crossed after the snapshot")
            .await;
        {
            let frames = written.lock().expect("the frame log");
            let snapshots = seat_snapshot_positions(&frames, &seat);
            assert_eq!(snapshots.len(), 2, "the re-subscribe snapshot crossed");
            let delta_at = settled_turns_positions(&frames)[0];
            assert!(snapshots[1] < delta_at, "the snapshot crossed before the deferred delta");
        }
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A delta pending behind a fresh subscribe read (after the old
    /// subscription was released) still crosses after the snapshot.**
    #[tokio::test]
    async fn a_settled_delta_deferred_behind_a_fresh_subscribe_read_crosses_after_the_snapshot() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;
        let settle_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&settle_hold));

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), settle_hold.entered.notified())
            .await
            .expect("the delta build reached its hold");
        // Drop the completed subscription while the build is in flight.
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Unsubscribe {
                    what: Subject::Session(seat.clone()),
                })
                .expect("the unsubscribe encodes")
                .into(),
            ))
            .expect("the unsubscribe goes");
        let pongs = pongs_in(&written);
        send_ping(&to_server);
        until(|| pongs_in(&written) > pongs, "the unsubscribe was handled").await;
        let page_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_page(&seat, Arc::clone(&page_hold));
        subscribed(&to_server, &seat);
        tokio::time::timeout(Duration::from_secs(10), page_hold.entered.notified())
            .await
            .expect("the fresh subscribe read reached its page hold");

        settle_hold.release.add_permits(1);
        until(
            || !records(&captured, "settled_turns_deferred").is_empty(),
            "the finished delta deferred behind the fresh read",
        )
        .await;
        page_hold.release.add_permits(1);
        until(
            || settled_turns_in(&written) == 1,
            "the deferred delta crossed after the fresh snapshot",
        )
        .await;
        {
            let frames = written.lock().expect("the frame log");
            let snapshots = seat_snapshot_positions(&frames, &seat);
            assert_eq!(snapshots.len(), 2, "the fresh snapshot crossed");
            let delta_at = settled_turns_positions(&frames)[0];
            assert!(snapshots[1] < delta_at, "the fresh snapshot preceded the deferred delta");
        }
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **Releasing an in-flight read while a deferred delta is pending clears
    /// the seat's in-flight mark**: the dropped outcome does not wedge later
    /// updates.
    #[tokio::test]
    async fn a_released_read_while_a_deferred_delta_is_pending_still_clears_in_flight() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;
        let settle_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&settle_hold));

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), settle_hold.entered.notified())
            .await
            .expect("the delta build reached its hold");
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Unsubscribe {
                    what: Subject::Session(seat.clone()),
                })
                .expect("the unsubscribe encodes")
                .into(),
            ))
            .expect("the first unsubscribe goes");
        let pongs = pongs_in(&written);
        send_ping(&to_server);
        until(|| pongs_in(&written) > pongs, "the first unsubscribe was handled").await;
        let page_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_page(&seat, Arc::clone(&page_hold));
        subscribed(&to_server, &seat);
        tokio::time::timeout(Duration::from_secs(10), page_hold.entered.notified())
            .await
            .expect("the fresh read reached its page hold");
        settle_hold.release.add_permits(1);
        until(
            || !records(&captured, "settled_turns_deferred").is_empty(),
            "the finished delta deferred behind the in-flight read",
        )
        .await;
        // ReleaseSubscribe while the deferred outcome waits.
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Unsubscribe {
                    what: Subject::Session(seat.clone()),
                })
                .expect("the release encodes")
                .into(),
            ))
            .expect("the release goes");
        until(
            || records(&captured, "settled_turns_unsubscribed").len() == 1,
            "the deferred outcome was delivered and dropped on the release",
        )
        .await;
        assert_eq!(
            settled_turns_positions(&written.lock().expect("the frame log")).len(),
            0,
            "no delta crossed to the released seat",
        );
        // A later update after re-subscribing crosses, proving the seat's
        // in-flight mark was cleared by the deferred outcome.
        subscribed(&to_server, &seat);
        fleet.emit(a_chat_update(&seat, a_said_row("after-release", "later row")));
        until(
            || {
                let frames = written.lock().expect("the frame log");
                chat_update_at(&frames, &seat, "after-release").is_some()
            },
            "a later update crossed after the released read delivered the deferred outcome",
        )
        .await;
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A refused re-subscribe while a deferred delta is pending still
    /// delivers the outcome and clears the seat's in-flight mark**: a later
    /// update crosses.
    #[tokio::test]
    async fn a_refused_resubscribe_while_a_deferred_delta_is_pending_still_clears_in_flight() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let ((to_server, fed, driven), replies) = a_driven_connection_with_answers(&state);
        let parsed = |fed: &Arc<Mutex<Vec<Message>>>| -> Vec<ServerMessage> {
            fed.lock()
                .expect("the frame log")
                .iter()
                .filter_map(|frame| match frame {
                    Message::Text(text) => serde_json::from_str::<ServerMessage>(text).ok(),
                    _ => None,
                })
                .collect()
        };
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Session(seat.clone()),
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the first subscribe goes");
        until(
            || {
                parsed(&fed).iter().any(|frame| {
                    matches!(
                        frame,
                        ServerMessage::Snapshot { subject: Subject::Session(read), .. } if read == &seat
                    )
                })
            },
            "the first snapshot crossed",
        )
        .await;

        let settle_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&settle_hold));
        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), settle_hold.entered.notified())
            .await
            .expect("the delta build reached its hold");
        let page_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_page(&seat, Arc::clone(&page_hold));
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Session(seat.clone()),
                    answering: false,
                    review: false,
                })
                .expect("the re-subscribe encodes")
                .into(),
            ))
            .expect("the re-subscribe goes");
        tokio::time::timeout(Duration::from_secs(10), page_hold.entered.notified())
            .await
            .expect("the re-subscribe read reached its page hold");
        settle_hold.release.add_permits(1);
        until(
            || !records(&captured, "settled_turns_deferred").is_empty(),
            "the finished delta deferred behind the in-flight read",
        )
        .await;

        // Answer the in-flight re-subscribe read as a refusal (the first
        // subscribe used read generation 0, this one is generation 1).
        replies
            .send(Answer::Read(Box::new(ReadAnswer {
                generation: 1,
                subject: Subject::Session(seat.clone()),
                seat: Some(seat.clone()),
                peer: attached_from(),
                open_at: Instant::now(),
                queue_ms: 0.0,
                prelude_ms: 0.0,
                queued_ms: 0.0,
                hold_ms: 0.0,
                outcome: Err(anyhow::anyhow!("test refusal")),
            })))
            .expect("the refusal answer goes");
        until(
            || {
                parsed(&fed).iter().any(|frame| {
                    matches!(
                        frame,
                        ServerMessage::Error { what, why, seat: Some(refused), .. }
                            if what == "subscribe"
                                && refused == &seat
                                && why.contains("test refusal")
                    )
                })
            },
            "the refused re-subscribe crossed and delivered the deferred outcome",
        )
        .await;
        fleet.emit(a_chat_update(&seat, a_said_row("after-refusal", "later row")));
        until(
            || {
                parsed(&fed).iter().any(|frame| {
                    matches!(
                        frame,
                        ServerMessage::Update { update, .. }
                            if matches!(
                                &**update,
                                SessionUpdate::ChatAppended { key, msg, .. }
                                    if key == &seat
                                        && serde_json::to_value(msg)
                                            .is_ok_and(|value| value["uuid"] == "after-refusal")
                            )
                    )
                })
            },
            "a later update crossed after the refused read delivered the deferred outcome",
        )
        .await;
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A turn end whose span mark was evicted sends the explicit reread
    /// cue to its subscriber and releases the updates buffered behind the
    /// in-flight build**, with the cue crossing between the turn-end update
    /// and the later rows.
    #[tokio::test]
    async fn a_turn_end_with_a_lost_span_answers_a_reread_cue_and_releases_pending() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        until(
            || state.conversations.consumed_for(&seat) >= 3,
            "the three turn rows were folded into the copy",
        )
        .await;
        // A copy with no turn-end marks at all, while the consumed watermark
        // says the turn-end frame is in it: a genuine lost span.
        state.conversations.hold_the_fold(true);
        state.conversations.replace(
            &seat,
            crate::transport::conversation::Conversation::new(live_frames(1), 0, 0),
        );
        state.conversations.consumed(&seat, 4);
        let settle_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&settle_hold));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), settle_hold.entered.notified())
            .await
            .expect("the turn-end build reached its hold");
        fleet.emit(a_chat_update(&seat, a_said_row("after-reread", "later row")));
        settle_hold.release.add_permits(1);
        until(
            || {
                settled_rereads_in(&written) == 1
                    && chat_update_at(
                        &written.lock().expect("the frame log"),
                        &seat,
                        "after-reread",
                    )
                    .is_some()
            },
            "the reread cue and the buffered update crossed",
        )
        .await;
        {
            let frames = written.lock().expect("the frame log");
            let complete_at = turn_complete_at(&frames, &seat).expect("the turn end crossed");
            let reread_at = settled_turns_positions(&frames)[0];
            let later_at = chat_update_at(&frames, &seat, "after-reread")
                .expect("the buffered update crossed");
            let ServerMessage::SettledTurns { slot, turns, seq, reread } = &frames[reread_at]
            else {
                panic!("the settled frame is a settled_turns message")
            };
            assert_eq!(slot, &seat, "the cue names the seat");
            assert!(turns.is_empty(), "the cue carries no turns");
            assert_eq!(*seq, 4, "the cue carries the turn-end frame's seq");
            assert!(*reread, "the frame is the explicit reread cue");
            assert!(complete_at < reread_at, "the cue follows its turn-end update");
            assert!(reread_at < later_at, "the buffered update follows the cue");
        }
        let missing = records(&captured, "settled_turns_span_missing");
        assert_eq!(missing.len(), 1, "the lost span is logged once: {missing:?}");
        state.conversations.hold_the_fold(false);
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A reread cue finished while a subscribe read is in flight is deferred
    /// and crosses after the snapshot.**
    #[tokio::test]
    async fn a_reread_cue_deferred_behind_a_resubscribe_read_crosses_after_the_snapshot() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        until(
            || state.conversations.consumed_for(&seat) >= 3,
            "the three turn rows were folded into the copy",
        )
        .await;
        state.conversations.hold_the_fold(true);
        state.conversations.replace(
            &seat,
            crate::transport::conversation::Conversation::new(live_frames(1), 0, 0),
        );
        state.conversations.consumed(&seat, 4);
        let settle_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&settle_hold));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), settle_hold.entered.notified())
            .await
            .expect("the turn-end build reached its hold");
        let page_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_page(&seat, Arc::clone(&page_hold));
        subscribed(&to_server, &seat);
        tokio::time::timeout(Duration::from_secs(10), page_hold.entered.notified())
            .await
            .expect("the re-subscribe read reached its page hold");
        settle_hold.release.add_permits(1);
        until(
            || !records(&captured, "settled_turns_deferred").is_empty(),
            "the finished reread cue deferred behind the in-flight read",
        )
        .await;
        page_hold.release.add_permits(1);
        until(
            || settled_rereads_in(&written) == 1,
            "the deferred reread cue crossed after the snapshot",
        )
        .await;
        {
            let frames = written.lock().expect("the frame log");
            let snapshots = seat_snapshot_positions(&frames, &seat);
            assert_eq!(snapshots.len(), 2, "the re-subscribe snapshot crossed");
            let reread_at = settled_turns_positions(&frames)[0];
            assert!(snapshots[1] < reread_at, "the snapshot crossed before the reread cue");
            let ServerMessage::SettledTurns { turns, seq, reread, .. } = &frames[reread_at] else {
                panic!("the settled frame is a settled_turns message")
            };
            assert!(turns.is_empty(), "the cue carries no turns");
            assert_eq!(*seq, 4, "the cue carries the turn-end frame's seq");
            assert!(*reread, "the frame is the explicit reread cue");
        }
        state.conversations.hold_the_fold(false);
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A new-epoch turn end received while the fold lags across the seal
    /// still settles into the new epoch's delta**: the build waits bounded for
    /// the copy to reach the scheduled epoch rather than calling it stale or
    /// behind.
    #[tokio::test]
    async fn a_new_epoch_turn_end_reaches_a_fold_lagging_across_a_seal() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;

        // The fold is held while the seat opens a new epoch: the connection
        // sees the seal and the new run's frames, but the copy still stands at
        // the previous epoch when the turn end's build begins.
        state.conversations.hold_the_fold(true);
        fleet.emit(connected_seal(&seat, "6c2d3e4f-5a60-4b71-c829-0d1e2f3a4b5c", Vec::new()));
        fleet.emit(a_chat_update(&seat, turn_row(7)));
        fleet.emit(a_chat_update(&seat, a_said_row("new-1", "new reply")));
        fleet.emit(a_chat_update(&seat, result_frame(7)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        until(
            || turn_complete_at(&written.lock().expect("the frame log"), &seat).is_some(),
            "the new-epoch turn end crossed while the fold lagged",
        )
        .await;
        state.conversations.hold_the_fold(false);

        until(|| settled_turns_in(&written) == 1, "the new-epoch turn end produced its delta")
            .await;
        {
            let frames = written.lock().expect("the frame log");
            let delta_at = settled_turns_positions(&frames)[0];
            let ServerMessage::SettledTurns { slot, turns, seq, reread } = &frames[delta_at] else {
                panic!("the settled frame is a settled_turns message")
            };
            assert_eq!(slot, &seat, "the delta names the seat");
            assert_eq!(*seq, 4, "the delta carries the new run's turn-end seq");
            assert!(!*reread, "the frame is a delta, not a reread cue");
            assert_eq!(
                turns.iter().flat_map(settled_turn_uuids).collect::<Vec<_>>(),
                vec!["u7".to_owned(), "new-1".to_owned(), "r7".to_owned()],
                "the delta carries the new epoch's rows",
            );
        }
        assert!(
            records(&captured, "seat_copy_behind").is_empty(),
            "the lagging copy was not misclassified behind: {:?}",
            records(&captured, "seat_copy_behind"),
        );
        assert!(
            records(&captured, "settled_turns_copy_behind").is_empty(),
            "nor logged as a copy-behind failure: {:?}",
            records(&captured, "settled_turns_copy_behind"),
        );
        assert_eq!(settled_rereads_in(&written), 0, "no reread cue was sent");
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A seal buffered behind an in-flight delta survives the pending queue's
    /// drop-oldest cap and crosses before the new epoch's frames.**
    #[tokio::test]
    async fn a_seal_in_the_pending_queue_survives_overflow_and_crosses_before_new_epoch_frames() {
        let (captured, _guard) = catch_records();
        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["proj", "proj2"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat_a = orchestrator();
        let seat_b = SessionSlot::orchestrator("TestOrg", "proj2");
        for seat in [&seat_a, &seat_b] {
            state.conversations.insert(
                seat,
                crate::transport::conversation::Conversation::new(live_frames(1), 0, 0),
            );
        }
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_two_seats(&state, &seat_a, &seat_b).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));

        fleet.emit(a_chat_update(&seat_a, turn_row(1)));
        fleet.emit(a_chat_update(&seat_a, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat_a, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat_a.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the old-epoch delta build reached its hold");

        // The seal and the new run's frames buffer behind the in-flight build,
        // and the buffer overflows its frame cap.
        fleet.emit(a_session_replaced(&seat_a, "6c2d3e4f-5a60-4b71-c829-0d1e2f3a4b5c"));
        let cap = MAX_HELD_SETTLE_FRAMES;
        for at in 0..=cap {
            fleet.emit(a_chat_update(&seat_a, a_said_row(&format!("n{at}"), "new row")));
        }
        fleet.emit(a_chat_update(&seat_b, a_said_row("fence", "fence")));
        until(
            || {
                let frames = written.lock().expect("the frame log");
                chat_update_at(&frames, &seat_b, "fence").is_some()
            },
            "the fence crossed after the pending queue overflowed",
        )
        .await;
        hold.release.add_permits(1);
        let newest = format!("n{cap}");
        until(
            || {
                let frames = written.lock().expect("the frame log");
                seat_update_at(&frames, &seat_a, |update| {
                    matches!(update, SessionUpdate::SessionReplaced { .. })
                })
                .is_some()
                    && chat_update_at(&frames, &seat_a, &newest).is_some()
            },
            "the seal and the newest new-epoch frame crossed",
        )
        .await;
        {
            let frames = written.lock().expect("the frame log");
            let seal_at = seat_update_at(&frames, &seat_a, |update| {
                matches!(update, SessionUpdate::SessionReplaced { .. })
            })
            .expect("the seal crossed");
            let newest_at = chat_update_at(&frames, &seat_a, &newest)
                .expect("the newest new-epoch frame crossed");
            assert!(seal_at < newest_at, "the seal crossed before the new epoch's frames");
            assert!(
                chat_update_at(&frames, &seat_a, "n0").is_none(),
                "the oldest ringed update was dropped instead of the seal",
            );
        }
        let capped = records(&captured, "settled_turns_pending_capped");
        assert_eq!(capped.len(), 1, "the overflow warns once: {capped:?}");
        assert_eq!(capped[0]["slot"], seat_a.display());
        assert_eq!(capped[0]["dropped"], 2, "two ringed frames were dropped");
        assert_eq!(capped[0]["variant"], "ChatAppended");
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A seal held in a held subscribe read's frame buffer survives the
    /// cap and replays before the new epoch's frames.**
    #[tokio::test]
    async fn a_seal_in_a_held_read_survives_overflow_and_replays_before_new_epoch_frames() {
        let (captured, _guard) = catch_records();
        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["proj", "proj2"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat_a = orchestrator();
        let seat_b = SessionSlot::orchestrator("TestOrg", "proj2");
        state
            .conversations
            .insert(&seat_a, crate::transport::conversation::Conversation::new(Vec::new(), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let Driven { to_server, written, driven, .. } = connection(&state);
        subscribed(&to_server, &seat_b);
        until(|| seat_snapshot_in(&written, &seat_b), "the other seat's snapshot crossed").await;

        let page_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_page(&seat_a, Arc::clone(&page_hold));
        subscribed(&to_server, &seat_a);
        tokio::time::timeout(Duration::from_secs(10), page_hold.entered.notified())
            .await
            .expect("the fresh subscribe read reached its page hold");
        fleet.emit(a_session_replaced(&seat_a, "6c2d3e4f-5a60-4b71-c829-0d1e2f3a4b5c"));
        let cap = MAX_HELD_READ_FRAMES;
        for at in 0..=cap {
            fleet.emit(a_chat_update(&seat_a, a_said_row(&format!("h{at}"), "held row")));
        }
        fleet.emit(a_chat_update(&seat_b, a_said_row("fence", "fence")));
        until(
            || {
                let frames = written.lock().expect("the frame log");
                chat_update_at(&frames, &seat_b, "fence").is_some()
            },
            "the fence crossed after the held read's buffer overflowed",
        )
        .await;
        page_hold.release.add_permits(1);
        let newest = format!("h{cap}");
        until(
            || {
                if !seat_snapshot_in(&written, &seat_a) {
                    return false;
                }
                let frames = written.lock().expect("the frame log");
                seat_update_at(&frames, &seat_a, |update| {
                    matches!(update, SessionUpdate::SessionReplaced { .. })
                })
                .is_some()
                    && chat_update_at(&frames, &seat_a, &newest).is_some()
            },
            "the snapshot, replayed seal and newest held row crossed",
        )
        .await;
        {
            let frames = written.lock().expect("the frame log");
            let snapshot_at = seat_snapshot_positions(&frames, &seat_a)[0];
            let seal_at = seat_update_at(&frames, &seat_a, |update| {
                matches!(update, SessionUpdate::SessionReplaced { .. })
            })
            .expect("the seal crossed");
            let newest_at =
                chat_update_at(&frames, &seat_a, &newest).expect("the newest held row crossed");
            assert!(snapshot_at < seal_at, "the snapshot crossed before the replayed seal");
            assert!(seal_at < newest_at, "the seal replayed before the new epoch's rows");
            assert!(
                chat_update_at(&frames, &seat_a, "h0").is_none(),
                "the oldest ringed frame was dropped instead of the seal",
            );
        }
        let dropped = records(&captured, "read_held_frame_dropped");
        assert_eq!(dropped.len(), 2, "both over-cap ringed rows were logged: {dropped:?}");
        for (entry, seq) in dropped.iter().zip([1u64, 2]) {
            assert_eq!(entry["level"], "DEBUG");
            assert_eq!(entry["subject"], seat_a.display());
            assert_eq!(entry["variant"], "ChatAppended");
            assert_eq!(entry["seq"], seq);
            assert_eq!(entry["cap"].as_u64(), Some(MAX_HELD_READ_FRAMES as u64));
        }
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **The pending queue's byte cap drops the oldest ringed update** and
    /// never evicts an unringed epoch frame.
    #[test]
    fn pending_queue_byte_cap_drops_oldest_ringed_and_keeps_unringed() {
        let mut queue = PendingUpdates::default();
        queue.push(
            PendingUpdate {
                seq: Some(1),
                update: Arc::new(SessionUpdate::Releasing { key: orchestrator() }),
                epoch: 0,
            },
            4,
        );
        let half = MAX_HELD_SETTLE_BYTES / 2 + 1;
        queue.push(
            PendingUpdate {
                seq: Some(2),
                update: Arc::new(SessionUpdate::CatalogLoaded),
                epoch: 0,
            },
            half,
        );
        assert_eq!(queue.len(), 2, "both frames fit under the byte cap");
        queue.push(
            PendingUpdate {
                seq: Some(3),
                update: Arc::new(SessionUpdate::CatalogLoaded),
                epoch: 0,
            },
            half,
        );
        assert_eq!(queue.len(), 2, "the byte cap dropped the oldest ringed frame");
        let frames: Vec<PendingUpdate> = queue.into_frames().into_iter().collect();
        assert!(
            matches!(&*frames[0].update, SessionUpdate::Releasing { .. }),
            "the unringed seal was never evicted",
        );
        assert_eq!(frames[1].seq, Some(3), "the newest frame stayed");
    }

    /// Drive the released-read duplicate case for one non-session subject:
    /// the read captures a live update while running, and releasing it must
    /// not replay the frame the connection already forwarded.
    async fn released_non_session_read_does_not_replay_live_frames(
        subject: Subject,
        update: SessionUpdate,
        matches_update: fn(&SessionUpdate) -> bool,
    ) {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let Driven { to_server, written, driven, .. } = connection(&state);
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: subject.clone(),
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the subscribe goes");
        until(
            || {
                written.lock().expect("the frame log").iter().any(|frame| {
                    matches!(
                        frame,
                        ServerMessage::Snapshot { subject: read, .. } if read == &subject
                    )
                })
            },
            "the subject's first snapshot crossed",
        )
        .await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_reads(Arc::clone(&hold));
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: subject.clone(),
                    answering: false,
                    review: false,
                })
                .expect("the re-subscribe encodes")
                .into(),
            ))
            .expect("the re-subscribe goes");
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the re-subscribe read reached its hold");
        fleet.emit(update);
        let count = || {
            written
                .lock()
                .expect("the frame log")
                .iter()
                .filter(|frame| match frame {
                    ServerMessage::Update { update, .. } => matches_update(update),
                    _ => false,
                })
                .count()
        };
        until(|| count() >= 1, "the update crossed live while the read was held").await;
        assert_eq!(count(), 1, "precondition: the update crossed live once");
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Unsubscribe { what: subject })
                    .expect("the unsubscribe encodes")
                    .into(),
            ))
            .expect("the unsubscribe goes");
        let pongs = pongs_in(&written);
        send_ping(&to_server);
        until(|| pongs_in(&written) > pongs, "the released read was handled").await;
        assert_eq!(
            count(),
            1,
            "the released non-session read did not replay live-forwarded frames"
        );
        drop(to_server);
        let _ = driven.await;
    }

    /// **A released Home read does not duplicate an update it received live.**
    #[tokio::test]
    async fn a_released_home_read_does_not_replay_live_forwarded_frames() {
        released_non_session_read_does_not_replay_live_frames(
            Subject::Home,
            SessionUpdate::CatalogLoaded,
            |update| matches!(update, SessionUpdate::CatalogLoaded),
        )
        .await;
    }

    /// **A released Board read does not duplicate an update it received live.**
    #[tokio::test]
    async fn a_released_board_read_does_not_replay_live_forwarded_frames() {
        released_non_session_read_does_not_replay_live_frames(
            Subject::Board { org: "TestOrg".to_owned(), name: "proj".to_owned() },
            SessionUpdate::CronSchedulesChanged { key: orchestrator(), crons: Vec::new() },
            |update| matches!(update, SessionUpdate::CronSchedulesChanged { .. }),
        )
        .await;
    }

    /// **A deflated connection receives a large settled delta compressed**,
    /// behind the compressed JSON tag, and decodes to the same frame.
    #[tokio::test]
    async fn a_settled_delta_reaches_a_deflated_connection_compressed() {
        use std::io::Read as _;

        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, inbound) = mpsc::unbounded_channel();
        let fed = Arc::new(Mutex::new(Vec::new()));
        let mut socket = ClientSocket::new(
            Feeding { inbound, fed: Arc::clone(&fed) },
            true,
            Arc::new(Progress::new()),
        );
        let settings = crate::transport::settings_channel();
        let state_task = Arc::clone(&state);
        let driven = tokio::spawn(async move {
            let receiver = settings.subscribe();
            drive(
                &mut socket,
                &state_task,
                attached_from(),
                receiver,
                None,
                &mut ConnectionLife::new(mint_connection_id()),
            )
            .await
        });
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Session(seat.clone()),
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the subscribe goes");
        until(
            || {
                fed.lock().is_ok_and(|frames| {
                    written_frame(&frames, |message| {
                        matches!(
                            message,
                            ServerMessage::Snapshot { subject: Subject::Session(read), .. }
                                if read == &seat
                        )
                    })
                    .is_some()
                })
            },
            "the seat's snapshot crossed",
        )
        .await;

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        for at in 0..80u32 {
            fleet.emit(a_chat_update(&seat, a_said_row(&format!("big-{at}"), &"y".repeat(2_000))));
        }
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        until(
            || {
                fed.lock().is_ok_and(|frames| {
                    frames.iter().any(|frame| {
                        matches!(
                            frame,
                            Message::Binary(bytes)
                                if bytes.first().copied() == Some(COMPRESSED_JSON_TAG)
                        )
                    })
                })
            },
            "the compressed delta crossed",
        )
        .await;
        let body = {
            let frames = fed.lock().expect("the frame log");
            frames
                .iter()
                .find_map(|frame| match frame {
                    Message::Binary(bytes)
                        if bytes.first().copied() == Some(COMPRESSED_JSON_TAG) =>
                    {
                        Some(bytes[1..].to_vec())
                    }
                    _ => None,
                })
                .expect("the compressed frame is present")
        };
        let mut decoder = flate2::read::GzDecoder::new(&body[..]);
        let mut json = String::new();
        decoder.read_to_string(&mut json).expect("the delta inflates");
        let ServerMessage::SettledTurns { slot, turns, seq, reread } =
            serde_json::from_str(&json).expect("the delta decodes")
        else {
            panic!("the compressed frame is a settled_turns delta")
        };
        assert_eq!(slot, seat, "the delta names the seat");
        assert!(!turns.is_empty(), "the compressed delta carries the settled turn");
        assert_eq!(seq, 83, "the delta carries the turn end's seq");
        assert!(!reread, "a delta carries reread false");
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A panic inside the blocking fold logs an error and sends the reread
    /// cue**, releasing the seat for later updates.
    #[tokio::test]
    async fn a_blocking_fold_panic_answers_a_reread_cue_and_releases_the_seat() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;
        state.conversations.panic_the_next_settled_fold();

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        fleet.emit(a_chat_update(&seat, a_said_row("after-fold-panic", "later row")));
        until(
            || {
                settled_rereads_in(&written) == 1
                    && chat_update_at(
                        &written.lock().expect("the frame log"),
                        &seat,
                        "after-fold-panic",
                    )
                    .is_some()
            },
            "the fold panic answered a reread cue and released the seat",
        )
        .await;
        assert_eq!(settled_turns_in(&written), 1, "one reread cue, no delta");
        assert_eq!(settled_rereads_in(&written), 1, "the frame is the reread cue");
        let failed = records(&captured, "settled_turns_fold_failed");
        assert_eq!(failed.len(), 1, "the blocking panic is logged once: {failed:?}");
        assert_eq!(failed[0]["level"], "ERROR", "a panicking blocking fold is forge's error");
        assert_eq!(failed[0]["slot"], seat.display());
        assert_eq!(failed[0]["seq"], 4);
        assert_eq!(state.conversations.settled_flights(), 0, "the build claim was cleaned up");
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **An encode failure answers the reread cue, logs the failure and
    /// writes nothing to the cache.**
    #[tokio::test]
    async fn an_encode_failure_answers_a_reread_cue() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("e-1", "reply")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        until(
            || {
                state
                    .conversations
                    .get(&seat)
                    .is_some_and(|held| held.lock().turn_end_span(4).is_some())
            },
            "the fold recorded the turn-end span",
        )
        .await;
        let epoch = state.conversations.stream_epoch(&seat);
        let epochs = Arc::new(std::sync::Mutex::new(HashMap::from([(seat.clone(), epoch)])));
        state.conversations.fail_the_next_settled_encode();
        let outcome =
            build_settle_outcome(&state, Arc::clone(&epochs), &seat, 4, epoch, false).await;
        let Message::Text(text) = outcome.frame.expect("an encode failure answers a reread cue")
        else {
            panic!("a plain connection receives a text frame")
        };
        let ServerMessage::SettledTurns { turns, seq, reread, .. } =
            serde_json::from_str(&text).expect("the cue decodes")
        else {
            panic!("the cue is a settled_turns frame")
        };
        assert!(turns.is_empty(), "the cue carries no turns");
        assert_eq!(seq, 4);
        assert!(reread);
        let failed = records(&captured, "settled_turns_encode_failed");
        assert_eq!(failed.len(), 1, "the encode failure is logged once: {failed:?}");
        let key = SettledDeltaKey::new(
            &seat,
            4,
            epoch,
            None,
            state.surface.more_page_cap_bytes(),
            state.surface.tool_record_cap_bytes(),
        );
        assert!(
            matches!(state.conversations.cached_settled_delta(&key), SettledDeltaLookup::Miss),
            "an encode failure caches nothing",
        );
        drop(fold);
    }

    /// **An occupant mismatch during the build answers the reread cue** and is
    /// logged at debug, without caching a stale frame.
    #[tokio::test]
    async fn an_occupant_mismatch_answers_a_reread_cue() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        fleet.workspace().register_domain_session(seat.clone(), None);
        fleet
            .workspace()
            .set_session_id_in_domain(&seat, Some(forge_primitives::SessionId::from("occupant-a")));
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));
        let epochs = Arc::new(std::sync::Mutex::new(HashMap::from([(seat.clone(), 0)])));
        let build_state = Arc::clone(&state);
        let build_epochs = Arc::clone(&epochs);
        let build_seat = seat.clone();
        let build = tokio::spawn(async move {
            build_settle_outcome(&build_state, build_epochs, &build_seat, 4, 0, false).await
        });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the build reached its hold");
        fleet
            .workspace()
            .set_session_id_in_domain(&seat, Some(forge_primitives::SessionId::from("occupant-b")));
        hold.release.add_permits(1);
        let outcome = build.await.expect("the build joined");
        let Message::Text(text) = outcome.frame.expect("an occupant mismatch answers a reread cue")
        else {
            panic!("a plain connection receives a text frame")
        };
        let ServerMessage::SettledTurns { turns, seq, reread, .. } =
            serde_json::from_str(&text).expect("the cue decodes")
        else {
            panic!("the cue is a settled_turns frame")
        };
        assert!(turns.is_empty(), "the cue carries no turns");
        assert_eq!(seq, 4);
        assert!(reread);
        let mismatched = records(&captured, "settled_turns_occupant_mismatch");
        assert_eq!(mismatched.len(), 1, "the mismatch is logged once: {mismatched:?}");
        assert_eq!(mismatched[0]["level"], "DEBUG", "an occupant move is debug");
        assert_eq!(state.conversations.settled_flights(), 0, "the build claim was cleaned up");
    }

    /// **A turn end for a seat whose copy was never held logs copy-behind
    /// (reason `behind`) and answers the reread cue.** The seat was not
    /// evicted, so its fill must reach back to its first frame and refuses the
    /// missing stretch; an evicted seat whose ring is gone takes the
    /// `settled_turns_copy_missing` WARN path instead.
    #[tokio::test]
    async fn a_copy_missing_turn_end_logs_copy_behind_and_answers_a_reread_cue() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        let epochs = Arc::new(std::sync::Mutex::new(HashMap::from([(seat.clone(), 0)])));
        let outcome = build_settle_outcome(&state, epochs, &seat, 4, 0, false).await;
        let Message::Text(text) = outcome.frame.expect("a missing copy answers a reread cue")
        else {
            panic!("a plain connection receives a text frame")
        };
        let ServerMessage::SettledTurns { turns, seq, reread, .. } =
            serde_json::from_str(&text).expect("the cue decodes")
        else {
            panic!("the cue is a settled_turns frame")
        };
        assert!(turns.is_empty(), "the cue carries no turns");
        assert_eq!(seq, 4);
        assert!(reread);
        let behind = records(&captured, "settled_turns_copy_behind");
        assert_eq!(behind.len(), 1, "the genuine copy-behind is logged once: {behind:?}");
        assert_eq!(behind[0]["slot"], seat.display());
        assert_eq!(behind[0]["seq"], 4);
        assert_eq!(behind[0]["reason"], "behind", "the never-evicted seat refuses behind");
        assert!(
            records(&captured, "settled_turns_stale_epoch").is_empty(),
            "a missing copy is not a stale epoch",
        );
    }

    /// **A turn end for an evicted seat whose ring was shed lands on
    /// `settled_turns_copy_missing` and answers the reread cue.** The merged
    /// fill's First-None returns `Ok(())` with nothing rebuilt, so catch-up
    /// succeeds and the build finds no copy behind it.
    #[tokio::test]
    async fn a_missing_copy_turn_end_answers_a_reread_cue() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let seat = orchestrator();
        let other = SessionSlot::orchestrator("TestOrg", "other");
        // One ringed frame for the seat, so the eviction has a ring to shed.
        fleet.emit(a_chat_update(&seat, turn_row(1)));
        assert_eq!(
            fleet.workspace().seat_oldest_kept_seq(&seat),
            Some(1),
            "precondition: the seat's ring holds its frame",
        );
        let weight =
            crate::transport::conversation::Conversation::new(vec![turn_row(1)], 0, 0).bytes();
        assert!(weight > 0, "precondition: the copy weighs something");
        let state = Arc::new(TransportState {
            surface: fleet.surface(),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(crate::transport::conversation::Conversations::with_budget(
                weight,
                Some(fleet.workspace().conversation_evictor()),
            )),
            live: std::sync::Mutex::new(crate::live::Live::new()),
            conversation_reads: TransportState::reads_for(fleet.workspace()),
            uploads: TransportState::no_uploads(),
            settings: crate::transport::settings_channel(),
            browser_host: None,
            heartbeat: Heartbeat::default(),
        });
        state.conversations.insert(
            &seat,
            crate::transport::conversation::Conversation::new(vec![turn_row(1)], 0, 0),
        );
        state.conversations.insert(
            &other,
            crate::transport::conversation::Conversation::new(vec![turn_row(2), turn_row(3)], 0, 0),
        );
        assert!(
            state.conversations.get(&seat).is_none(),
            "precondition: the budget evicted the seat's copy",
        );
        assert_eq!(
            state.surface.seat_oldest_kept_seq(&seat),
            None,
            "precondition: the eviction shed the seat's ring too",
        );
        let epochs = Arc::new(std::sync::Mutex::new(HashMap::from([(seat.clone(), 0)])));
        let outcome = build_settle_outcome(&state, epochs, &seat, 4, 0, false).await;
        let Message::Text(text) = outcome.frame.expect("a missing copy answers a reread cue")
        else {
            panic!("a plain connection receives a text frame")
        };
        let ServerMessage::SettledTurns { turns, seq, reread, .. } =
            serde_json::from_str(&text).expect("the cue decodes")
        else {
            panic!("the cue is a settled_turns frame")
        };
        assert!(turns.is_empty(), "the cue carries no turns");
        assert_eq!(seq, 4);
        assert!(reread);
        let missing = records(&captured, "settled_turns_copy_missing");
        assert_eq!(missing.len(), 1, "the missing copy is logged once: {missing:?}");
        assert_eq!(missing[0]["level"], "WARN", "a lost copy is a warning");
        assert_eq!(missing[0]["slot"], seat.display());
        assert_eq!(missing[0]["seq"], 4);
        assert!(
            records(&captured, "settled_turns_copy_behind").is_empty(),
            "an evicted seat's missing copy is not a copy-behind",
        );
        assert!(
            records(&captured, "settled_turns_stale_epoch").is_empty(),
            "and not a stale epoch",
        );
    }

    /// **A build that outlives `SETTLE_BUILD_BOUND` answers the reread cue**
    /// and releases the seat's buffered updates.
    #[tokio::test(start_paused = true)]
    async fn a_settled_build_that_outlives_its_bound_answers_a_reread_cue() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("t-1", "reply")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the build reached its hold");
        fleet.emit(a_chat_update(&seat, a_said_row("after-timeout", "later row")));
        tokio::time::advance(SETTLE_BUILD_BOUND + Duration::from_secs(1)).await;
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        until(|| settled_rereads_in(&written) == 1, "the timed-out build answered a reread cue")
            .await;
        let pongs = pongs_in(&written);
        send_ping(&to_server);
        until(
            || {
                pongs_in(&written) > pongs
                    && chat_update_at(
                        &written.lock().expect("the frame log"),
                        &seat,
                        "after-timeout",
                    )
                    .is_some()
            },
            "the earlier buffered update crossed after the timed-out outcome released it",
        )
        .await;
        {
            let frames = written.lock().expect("the frame log");
            let reread_at = settled_turns_positions(&frames)[0];
            let later_at = chat_update_at(&frames, &seat, "after-timeout")
                .expect("the buffered update crossed");
            assert!(reread_at < later_at, "the reread cue precedes the buffered update");
            let ServerMessage::SettledTurns { turns, seq, reread, .. } = &frames[reread_at] else {
                panic!("the settled frame is a settled_turns message")
            };
            assert!(turns.is_empty(), "the cue carries no turns");
            assert_eq!(*seq, 4);
            assert!(*reread);
        }
        let timed_out = records(&captured, "settled_turns_build_timed_out");
        assert_eq!(timed_out.len(), 1, "the timeout is logged once: {timed_out:?}");
        assert_eq!(state.conversations.settled_flights(), 0, "the build claim was cleaned up");
        hold.release.add_permits(1);
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A panic in the blocking compression falls back to the plain text
    /// frame**, so the delta still crosses (rule 25), with one error logged.
    #[tokio::test]
    async fn a_compression_panic_still_sends_the_delta_uncompressed() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, inbound) = mpsc::unbounded_channel();
        let fed = Arc::new(Mutex::new(Vec::new()));
        let mut socket = ClientSocket::new(
            Feeding { inbound, fed: Arc::clone(&fed) },
            true,
            Arc::new(Progress::new()),
        );
        let settings = crate::transport::settings_channel();
        let state_task = Arc::clone(&state);
        let driven = tokio::spawn(async move {
            let receiver = settings.subscribe();
            drive(
                &mut socket,
                &state_task,
                attached_from(),
                receiver,
                None,
                &mut ConnectionLife::new(mint_connection_id()),
            )
            .await
        });
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Subscribe {
                    what: Subject::Session(seat.clone()),
                    answering: false,
                    review: false,
                })
                .expect("the subscribe encodes")
                .into(),
            ))
            .expect("the subscribe goes");
        until(
            || {
                fed.lock().is_ok_and(|frames| {
                    written_frame(&frames, |message| {
                        matches!(
                            message,
                            ServerMessage::Snapshot { subject: Subject::Session(read), .. }
                                if read == &seat
                        )
                    })
                    .is_some()
                })
            },
            "the seat's snapshot crossed",
        )
        .await;
        state.conversations.panic_the_next_settled_compress();

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        for at in 0..80u32 {
            fleet.emit(a_chat_update(&seat, a_said_row(&format!("big-{at}"), &"y".repeat(2_000))));
        }
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        until(
            || {
                fed.lock().is_ok_and(|frames| {
                    written_frame(&frames, |message| {
                        matches!(message, ServerMessage::SettledTurns { .. })
                    })
                    .is_some()
                })
            },
            "the uncompressed delta crossed",
        )
        .await;
        let wire = {
            let frames = fed.lock().expect("the frame log");
            assert!(
                !frames.iter().any(|frame| matches!(
                    frame,
                    Message::Binary(bytes) if bytes.first().copied() == Some(COMPRESSED_JSON_TAG)
                )),
                "a compression panic produced no compressed binary frame",
            );
            frames
                .iter()
                .find_map(|frame| match frame {
                    Message::Text(text) => match serde_json::from_str::<ServerMessage>(text) {
                        Ok(message @ ServerMessage::SettledTurns { .. }) => Some(message),
                        _ => None,
                    },
                    _ => None,
                })
                .expect("the delta crossed as a text frame")
        };
        let ServerMessage::SettledTurns { slot, turns, seq, reread } = wire else {
            panic!("the frame is a settled_turns delta")
        };
        assert_eq!(slot, seat, "the delta names the seat");
        assert!(!turns.is_empty(), "the delta carries the settled turn");
        assert_eq!(seq, 83, "the delta carries the turn end's seq");
        assert!(!reread, "a delta carries reread false");
        let panicked = records(&captured, "settled_turns_compress_panicked");
        assert_eq!(panicked.len(), 1, "the panic is logged once: {panicked:?}");
        assert_eq!(panicked[0]["level"], "ERROR");
        assert_eq!(panicked[0]["slot"], seat.display());
        assert_eq!(panicked[0]["seq"], 83);
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **Releasing an in-flight session read drops the seat's buffered updates
    /// when no subscription remains**, logging `settled_turns_pending_dropped`.
    #[tokio::test]
    async fn a_released_read_drops_buffered_updates_when_no_subscription_remains() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        let fence_seat = SessionSlot::orchestrator("TestOrg", "proj2");
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let Driven { to_server, written, driven, .. } = connection(&state);
        subscribed_home(&to_server, &written).await;
        subscribed(&to_server, &seat);
        until(|| seat_read(&written), "the seat's snapshot crossed").await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the delta build reached its hold");
        // Release the completed subscription; nothing is buffered behind the
        // in-flight delta yet, so the pending queue stays empty.
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Unsubscribe {
                    what: Subject::Session(seat.clone()),
                })
                .expect("the unsubscribe encodes")
                .into(),
            ))
            .expect("the unsubscribe goes");
        let pongs = pongs_in(&written);
        send_ping(&to_server);
        until(|| pongs_in(&written) > pongs, "the completed subscription was released").await;
        // A Home-covered update for the seat now buffers behind the in-flight
        // delta even with no session subscription left.
        fleet.emit(SessionUpdate::TurnCancelled { key: seat.clone() });
        fleet.emit(SessionUpdate::TurnCancelled { key: fence_seat.clone() });
        until(
            || {
                let frames = written.lock().expect("the frame log");
                seat_update_at(&frames, &fence_seat, |update| {
                    matches!(update, SessionUpdate::TurnCancelled { .. })
                })
                .is_some()
            },
            "the buffered update was queued behind the in-flight delta",
        )
        .await;
        assert!(
            records(&captured, "settled_turns_pending_dropped").is_empty(),
            "nothing was buffered when the completed subscription released",
        );
        // Start a fresh read for the seat and release it with no session
        // subscription left: the release drops the buffered update.
        let page_hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_page(&seat, Arc::clone(&page_hold));
        subscribed(&to_server, &seat);
        tokio::time::timeout(Duration::from_secs(10), page_hold.entered.notified())
            .await
            .expect("the fresh subscribe read reached its page hold");
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Unsubscribe {
                    what: Subject::Session(seat.clone()),
                })
                .expect("the release encodes")
                .into(),
            ))
            .expect("the release goes");
        until(
            || records(&captured, "settled_turns_pending_dropped").len() == 1,
            "the released read dropped the seat's buffered update",
        )
        .await;
        let dropped = records(&captured, "settled_turns_pending_dropped");
        assert_eq!(dropped[0]["level"], "DEBUG");
        assert_eq!(dropped[0]["slot"], seat.display());
        assert_eq!(dropped[0]["dropped"], 1, "one buffered update was dropped: {dropped:?}");
        assert!(
            seat_update_at(&written.lock().expect("the frame log"), &seat, |update| matches!(
                update,
                SessionUpdate::TurnCancelled { .. }
            ))
            .is_none(),
            "the dropped update never crossed",
        );
        hold.release.add_permits(1);
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A turn end that arrives with no seat sequence starts no settled delta
    /// build and logs at debug**, while the update itself still forwards.
    #[tokio::test]
    async fn a_turn_end_with_no_seq_logs_and_starts_no_settle_build() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        let (_to_server, inbound) = mpsc::unbounded_channel();
        let fed = Arc::new(Mutex::new(Vec::new()));
        let mut socket =
            ClientSocket::new(Feeding { inbound, fed }, false, Arc::new(Progress::new()));
        let mut watching = Watching::default();
        watching.subjects.push(Subject::Session(seat.clone()));
        let (results, _outcomes) = mpsc::unbounded_channel::<SettleOutcome>();
        let mut settles = Settles::new(results, 1);
        let mut held = Batch::default();
        let mut seal_pending: Option<oneshot::Receiver<()>> = None;
        for update in [
            SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None },
            SessionUpdate::TurnCancelled { key: seat.clone() },
        ] {
            pump_update(
                &mut socket,
                &state,
                &watching,
                &mut held,
                &mut seal_pending,
                &mut settles,
                PendingUpdate { seq: None, update: Arc::new(update), epoch: 0 },
            )
            .await
            .expect("the update pumps");
        }
        assert!(
            settles.in_flight.is_empty(),
            "neither turn end with no seq started a settled delta build",
        );
        assert!(settles.pending.is_empty(), "nothing was buffered behind a delta");
        assert_eq!(held.take().len(), 2, "both turn-end updates were forwarded");
        let logs = records(&captured, "settled_turns_no_seq");
        assert_eq!(logs.len(), 2, "each unnumbered turn end logged once: {logs:?}");
        for entry in &logs {
            assert_eq!(entry["level"], "DEBUG");
            assert_eq!(entry["slot"], seat.display());
        }
    }

    /// **A single-flight waiter that exhausts its bound while the owner's
    /// build is still parked logs the wait timeout and answers a reread cue.**
    #[tokio::test(start_paused = true)]
    async fn a_single_flight_waiter_past_its_bound_answers_a_reread_cue() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, written, driven) = subscribe_session_seat(&state, &seat).await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));
        let epochs = Arc::new(std::sync::Mutex::new(HashMap::from([(seat.clone(), 0)])));
        let owner_state = Arc::clone(&state);
        let owner_epochs = Arc::clone(&epochs);
        let owner_seat = seat.clone();
        let owner = tokio::spawn(async move {
            build_settle_outcome(&owner_state, owner_epochs, &owner_seat, 4, 0, false).await
        });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the owner build reached its hold");
        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        until(
            || state.conversations.settled_waiters() >= 1,
            "the subscriber's build waited on the owner's flight",
        )
        .await;
        // The waiter's remaining bound is measured on the wall clock while
        // the runtime's timers are paused: let real time run past the bound
        // before firing the wait's timer, so its next loop pass sees the
        // remaining bound exhausted.
        std::thread::sleep(SETTLE_BUILD_BOUND + Duration::from_secs(1));
        tokio::time::advance(SETTLE_BUILD_BOUND + Duration::from_secs(1)).await;
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        until(
            || settled_rereads_in(&written) == 1,
            "the waiter's timed-out build answered a reread cue",
        )
        .await;
        assert_eq!(settled_turns_in(&written), 1, "one reread cue, no delta");
        {
            let frames = written.lock().expect("the frame log");
            let ServerMessage::SettledTurns { turns, seq, reread, .. } =
                &frames[settled_turns_positions(&frames)[0]]
            else {
                panic!("the settled frame is a settled_turns message")
            };
            assert!(turns.is_empty(), "the cue carries no turns");
            assert_eq!(*seq, 4);
            assert!(*reread);
        }
        let timed_out = records(&captured, "settled_turns_wait_timed_out");
        assert_eq!(timed_out.len(), 1, "the wait timeout is logged once: {timed_out:?}");
        assert_eq!(timed_out[0]["level"], "WARN");
        assert_eq!(timed_out[0]["slot"], seat.display());
        assert_eq!(timed_out[0]["seq"], 4);
        assert_eq!(timed_out[0]["epoch"], 0);
        assert_eq!(state.conversations.settled_builds(), 1, "only the owner ran a build");
        assert_eq!(state.conversations.settled_flights(), 1, "the owner's flight is still held");
        hold.release.add_permits(1);
        let owner_outcome = owner.await.expect("the owner build joined");
        assert!(owner_outcome.frame.is_some(), "the owner's build completes after release");
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A waiter whose owner's blocking fold panics claims the flight and
    /// rebuilds the delta**, so one subscriber gets the delta while the owner
    /// logs the failure and gets a reread cue.
    #[tokio::test]
    async fn a_single_flight_waiter_rebuilds_after_the_owner_build_panics() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_a, written_a, driven_a) = subscribe_session_seat(&state, &seat).await;
        let (to_b, written_b, driven_b) = subscribe_session_seat(&state, &seat).await;
        state.conversations.panic_the_next_settled_fold();

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        until(
            || settled_turns_in(&written_a) == 1 && settled_turns_in(&written_b) == 1,
            "both subscribers received a settled outcome",
        )
        .await;
        let delta_of = |written: &Arc<Mutex<Vec<ServerMessage>>>| -> Option<Vec<String>> {
            let frames = written.lock().expect("the frame log");
            let frame = frames
                .iter()
                .find(|frame| matches!(frame, ServerMessage::SettledTurns { reread: false, .. }))?;
            Some(settled_frame_uuids(frame))
        };
        let delta_a = delta_of(&written_a);
        let delta_b = delta_of(&written_b);
        assert!(
            delta_a.is_some() != delta_b.is_some(),
            "exactly one subscriber rebuilt the delta after the owner panicked",
        );
        let delta = delta_a.or(delta_b).expect("the rebuild produced the delta");
        assert_eq!(delta, vec!["u1".to_owned(), "a-1".to_owned(), "r1".to_owned()]);
        assert_eq!(
            settled_rereads_in(&written_a) + settled_rereads_in(&written_b),
            1,
            "the owner's panicked build answered one reread cue",
        );
        let failed = records(&captured, "settled_turns_fold_failed");
        assert_eq!(failed.len(), 1, "the owner's fold panic is logged once: {failed:?}");
        assert_eq!(failed[0]["level"], "ERROR");
        assert_eq!(failed[0]["slot"], seat.display());
        assert_eq!(failed[0]["seq"], 4);
        assert_eq!(state.conversations.settled_builds(), 2, "the waiter rebuilt the delta");
        assert_eq!(state.conversations.settled_flights(), 0, "both claims were cleaned up");
        drop(to_a);
        drop(to_b);
        let _ = driven_a.await;
        let _ = driven_b.await;
        drop(fold);
    }

    /// **A reseed that lands after the copy was checked and before its span is
    /// read is refused as stale at debug**, silently: no delta and no cue.
    #[tokio::test]
    async fn a_reseed_racing_the_snapshot_read_is_stale_and_silent() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        until(
            || {
                state
                    .conversations
                    .get(&seat)
                    .is_some_and(|held| held.lock().turn_end_span(4).is_some())
                    && state.conversations.consumed_for(&seat) >= 4
            },
            "the fold recorded the turn-end span and consumed its frame",
        )
        .await;
        let epochs = Arc::new(std::sync::Mutex::new(HashMap::from([(seat.clone(), 0)])));
        state.conversations.hold_the_settled_snapshot();
        let build_state = Arc::clone(&state);
        let build_seat = seat.clone();
        let build = tokio::spawn(async move {
            build_settle_outcome(&build_state, epochs, &build_seat, 4, 0, false).await
        });
        until(
            || state.conversations.settled_snapshot_hold_reached(),
            "the blocking build reached the snapshot hold",
        )
        .await;
        let new_run = connected_seal(
            &seat,
            "6c2d3e4f-5a60-4b71-c829-0d1e2f3a4b5c",
            vec![turn_row(7), a_said_row("seed", "new occupant row")],
        );
        state.conversations.apply_at(&new_run, None, Some(1));
        state.conversations.release_the_settled_snapshot();
        let outcome = build.await.expect("the build joined");
        assert!(outcome.frame.is_none(), "the stale build sends no delta and no cue");
        let stale_records = records(&captured, "settled_turns_stale_epoch");
        assert_eq!(stale_records.len(), 1, "the stale snapshot is logged once: {stale_records:?}");
        assert_eq!(stale_records[0]["level"], "DEBUG");
        assert_eq!(stale_records[0]["slot"], seat.display());
        assert_eq!(stale_records[0]["seq"], 4);
        assert_eq!(stale_records[0]["scheduled_epoch"], 0);
        assert_eq!(stale_records[0]["copy_epoch"], 1);
        assert_eq!(
            stale_records[0]["reason"],
            "the copy moved to a new epoch before the turn-end span was read",
        );
        assert!(
            records(&captured, "settled_turns_span_missing").is_empty(),
            "the stale read is not classified as a lost span",
        );
        assert!(
            records(&captured, "settled_turns_copy_behind").is_empty(),
            "and not as a copy-behind failure",
        );
        assert_eq!(state.conversations.settled_flights(), 0, "the build claim was cleaned up");
        drop(fold);
    }

    /// **A pending update whose subject was released while the delta was in
    /// flight is skipped at delivery**, while another buffered update still
    /// crosses behind the delta.
    #[tokio::test]
    async fn a_released_subjects_pending_update_is_skipped_at_delivery() {
        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["proj", "proj2"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        let other = SessionSlot::orchestrator("TestOrg", "proj2");
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(live_frames(1), 0, 0));
        state.conversations.insert(
            &other,
            crate::transport::conversation::Conversation::new(live_frames(1), 0, 0),
        );
        let fold = crate::transport::spawn_fold_thread(
            Arc::clone(&state),
            state.surface.subscribe_mirror(),
        )
        .expect("the fold thread starts");
        let (to_server, inbound) = mpsc::unbounded_channel();
        let fed = Arc::new(Mutex::new(Vec::new()));
        let mut socket = ClientSocket::new(
            Feeding { inbound, fed: Arc::clone(&fed) },
            false,
            Arc::new(Progress::new()),
        );
        let settings = crate::transport::settings_channel();
        let state_task = Arc::clone(&state);
        let driven = tokio::spawn(async move {
            let receiver = settings.subscribe();
            drive(
                &mut socket,
                &state_task,
                attached_from(),
                receiver,
                None,
                &mut ConnectionLife::new(7),
            )
            .await
        });
        let parsed = |fed: &Arc<Mutex<Vec<Message>>>| -> Vec<ServerMessage> {
            fed.lock()
                .expect("the frame log")
                .iter()
                .filter_map(|frame| match frame {
                    Message::Text(text) => serde_json::from_str::<ServerMessage>(text).ok(),
                    _ => None,
                })
                .collect()
        };
        let subscribe = |what: Subject| {
            to_server
                .send(Message::Text(
                    serde_json::to_string(&ClientMessage::Subscribe {
                        what,
                        answering: false,
                        review: false,
                    })
                    .expect("the subscribe encodes")
                    .into(),
                ))
                .expect("the subscribe goes");
        };
        subscribe(Subject::Session(seat.clone()));
        subscribe(Subject::Session(other.clone()));
        subscribe(Subject::Dictate);
        until(
            || {
                let frames = parsed(&fed);
                frames.iter().any(|frame| {
                    matches!(
                        frame,
                        ServerMessage::Snapshot { subject: Subject::Session(read), .. }
                            if read == &seat
                    )
                }) && frames.iter().any(|frame| {
                    matches!(
                        frame,
                        ServerMessage::Snapshot { subject: Subject::Session(read), .. }
                            if read == &other
                    )
                }) && frames.iter().any(|frame| {
                    matches!(frame, ServerMessage::Snapshot { subject: Subject::Dictate, .. })
                })
            },
            "the three subscriptions answered their snapshots",
        )
        .await;
        let hold = Arc::new(crate::transport::conversation::PageHold::default());
        state.conversations.hold_the_settled_delta(Arc::clone(&hold));

        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(a_chat_update(&seat, a_said_row("a-1", "reply 1")));
        fleet.emit(a_chat_update(&seat, result_frame(1)));
        fleet.emit(SessionUpdate::TurnComplete { key: seat.clone(), terminal_reason: None });
        tokio::time::timeout(Duration::from_secs(10), hold.entered.notified())
            .await
            .expect("the delta build reached its hold");
        // A take's frame (covered only by the Dictate subject) and an ordinary
        // row both buffer behind the in-flight delta.
        fleet.emit(SessionUpdate::DictateStarted {
            key: seat.clone(),
            floor_db: -50.0,
            generation: 1,
            initiator: Some(7),
        });
        fleet.emit(a_chat_update(&seat, a_said_row("buffered", "buffered row")));
        fleet.emit(SessionUpdate::TurnCancelled { key: other.clone() });
        until(
            || {
                let frames = parsed(&fed);
                seat_update_at(&frames, &other, |update| {
                    matches!(update, SessionUpdate::TurnCancelled { .. })
                })
                .is_some()
            },
            "the fence crossed after the buffered frames were queued",
        )
        .await;
        // Release the Dictate subject while the delta is still in flight.
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Unsubscribe { what: Subject::Dictate })
                    .expect("the unsubscribe encodes")
                    .into(),
            ))
            .expect("the unsubscribe goes");
        let pongs = parsed(&fed).iter().filter(|frame| is_pong(frame)).count();
        to_server
            .send(Message::Text(
                serde_json::to_string(&ClientMessage::Ping).expect("the ping encodes").into(),
            ))
            .expect("the ping goes");
        until(
            || parsed(&fed).iter().filter(|frame| is_pong(frame)).count() > pongs,
            "the Dictate release was handled",
        )
        .await;
        hold.release.add_permits(1);
        let settled_count = |frames: &[ServerMessage]| {
            frames
                .iter()
                .filter(|frame| matches!(frame, ServerMessage::SettledTurns { .. }))
                .count()
        };
        until(
            || {
                let frames = parsed(&fed);
                settled_count(&frames) == 1 && chat_update_at(&frames, &seat, "buffered").is_some()
            },
            "the delta and the surviving buffered update crossed",
        )
        .await;
        let frames = parsed(&fed);
        assert_eq!(settled_count(&frames), 1, "the delta crossed once");
        assert!(
            chat_update_at(&frames, &seat, "buffered").is_some(),
            "the still-watched buffered row crossed behind the delta",
        );
        assert!(
            !frames.iter().any(|frame| matches!(
                frame,
                ServerMessage::Update { update, .. }
                    if matches!(&**update, SessionUpdate::DictateStarted { .. })
            )),
            "the take frame for the released Dictate subject was skipped at delivery",
        );
        drop(to_server);
        let _ = driven.await;
        drop(fold);
    }

    /// **A turn-end build whose copy lags the scheduled epoch answers a reread
    /// cue and logs copy-behind with the epoch-lag reason.**
    #[tokio::test(start_paused = true)]
    async fn a_copy_behind_epoch_lag_answers_a_reread_cue() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        let epochs = Arc::new(std::sync::Mutex::new(HashMap::from([(seat.clone(), 1)])));
        let outcome = build_settle_outcome(&state, epochs, &seat, 4, 1, false).await;
        let Message::Text(text) = outcome.frame.expect("an epoch lag answers a reread cue") else {
            panic!("a plain connection receives a text frame")
        };
        let ServerMessage::SettledTurns { turns, seq, reread, .. } =
            serde_json::from_str(&text).expect("the cue decodes")
        else {
            panic!("the cue is a settled_turns frame")
        };
        assert!(turns.is_empty(), "the cue carries no turns");
        assert_eq!(seq, 4);
        assert!(reread);
        let behind = records(&captured, "settled_turns_copy_behind");
        assert_eq!(behind.len(), 1, "the epoch lag is logged once: {behind:?}");
        assert_eq!(behind[0]["level"], "DEBUG");
        assert_eq!(behind[0]["slot"], seat.display());
        assert_eq!(behind[0]["seq"], 4);
        assert_eq!(behind[0]["reason"], "epoch_lag");
        assert!(
            records(&captured, "settled_turns_stale_epoch").is_empty(),
            "an epoch lag is a genuine failure, not a stale epoch",
        );
    }

    /// **A turn-end build whose copy is behind and whose window cannot reach
    /// the frame answers a reread cue**, logging copy-behind with the behind
    /// reason.
    #[tokio::test(start_paused = true)]
    async fn a_copy_behind_fill_answers_a_reread_cue() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        state
            .conversations
            .insert(&seat, crate::transport::conversation::Conversation::new(Vec::new(), 0, 0));
        let epochs = Arc::new(std::sync::Mutex::new(HashMap::from([(seat.clone(), 0)])));
        let outcome = build_settle_outcome(&state, epochs, &seat, 4, 0, false).await;
        let Message::Text(text) = outcome.frame.expect("a copy behind answers a reread cue") else {
            panic!("a plain connection receives a text frame")
        };
        let ServerMessage::SettledTurns { turns, seq, reread, .. } =
            serde_json::from_str(&text).expect("the cue decodes")
        else {
            panic!("the cue is a settled_turns frame")
        };
        assert!(turns.is_empty(), "the cue carries no turns");
        assert_eq!(seq, 4);
        assert!(reread);
        let behind = records(&captured, "settled_turns_copy_behind");
        assert_eq!(behind.len(), 1, "the copy-behind is logged once: {behind:?}");
        assert_eq!(behind[0]["level"], "DEBUG");
        assert_eq!(behind[0]["slot"], seat.display());
        assert_eq!(behind[0]["seq"], 4);
        assert_eq!(behind[0]["reason"], "behind");
        assert!(
            records(&captured, "settled_turns_stale_epoch").is_empty(),
            "a copy behind is not a stale epoch",
        );
    }

    /// **A turn-end build whose seat has no copy and whose epoch opened on
    /// seal rows answers a reread cue**, logging copy-behind with the
    /// awaits-seal reason.
    #[tokio::test(start_paused = true)]
    async fn a_copy_behind_awaits_seal_answers_a_reread_cue() {
        let (captured, _guard) = catch_records();
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = orchestrator();
        fleet.emit(a_chat_update(&seat, turn_row(1)));
        fleet.emit(connected_seal(
            &seat,
            "6c2d3e4f-5a60-4b71-c829-0d1e2f3a4b5c",
            vec![turn_row(7), a_said_row("seed", "seeded row")],
        ));
        for at in 0..4u32 {
            fleet.emit(a_chat_update(&seat, a_said_row(&format!("after-{at}"), "row")));
        }
        assert!(
            state.surface.seat_epoch_opened_with_rows(&seat),
            "precondition: the latest seal carried rows",
        );
        let epochs = Arc::new(std::sync::Mutex::new(HashMap::from([(seat.clone(), 0)])));
        let outcome = build_settle_outcome(&state, epochs, &seat, 4, 0, false).await;
        let Message::Text(text) = outcome.frame.expect("a seal-opening epoch answers a cue") else {
            panic!("a plain connection receives a text frame")
        };
        let ServerMessage::SettledTurns { turns, seq, reread, .. } =
            serde_json::from_str(&text).expect("the cue decodes")
        else {
            panic!("the cue is a settled_turns frame")
        };
        assert!(turns.is_empty(), "the cue carries no turns");
        assert_eq!(seq, 4);
        assert!(reread);
        let behind = records(&captured, "settled_turns_copy_behind");
        assert_eq!(behind.len(), 1, "the awaits-seal is logged once: {behind:?}");
        assert_eq!(behind[0]["level"], "DEBUG");
        assert_eq!(behind[0]["slot"], seat.display());
        assert_eq!(behind[0]["seq"], 4);
        assert_eq!(behind[0]["reason"], "awaits_seal");
        assert_eq!(state.conversations.settled_flights(), 0, "the build claim was cleaned up");
    }
}
