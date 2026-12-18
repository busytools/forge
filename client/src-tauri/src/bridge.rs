//! The webview's side of the connection: its commands in, its events out.
//!
//! **This is the seam between the two halves.** The socket and the records
//! are this process's (`socket.rs`, `records.rs`), and the page reaches them
//! only through the commands here - so nothing the page does, or fails to do,
//! is required for the socket to be read, an ask to be answered, or a
//! reconnect to run. That is the whole of the 2026-10-10 fix: a parked
//! webview starved every ask because the page was on the ask path, and it is
//! not any more.
//!
//! **Every frame still reaches the page.** Rule 25: the default is to hand
//! the frame on as itself, including a kind this build has never seen - a
//! page drawing it plainly is the mechanism working, and a filtered frame is
//! a drop. One kind is consumed here alone: `reply` is `dispatch`'s own
//! correlated answer (minted and matched in `socket.rs`). The browser's state
//! frames are forwarded AND acted on - the viewer takes the wire id and the
//! failure, the page's surface store takes the history - because the surface
//! is drawn by this process and its bar by the page.
//!
//! **Frames pause while the page is away, and catch up from the records.**
//! The page heartbeats; one older than `FRESH_MS` means a suspended webview,
//! and live emission stops, so a parked page cannot grow an unbounded event
//! backlog. **A hidden page is away too**: its beat says so, and while it is
//! hidden it may not refresh the pulse, so it stays parked rather than
//! answering a spell it cannot draw - the beat that carries the return is the
//! one answered. Nothing is lost with it: **every frame the records do not
//! rebuild is HELD in a bounded ring** - a released seat, a dock's ending, a
//! dictation's close, a prompt's queued row, an error - and the first
//! heartbeat after the spell answers with the ring itself, in order, and then
//! with the seat the page is DRAWING: its record as the snapshot it is, and
//! its newest page, which is the answer its `more` with no `before` would
//! have carried. **Every other held seat is marked, not replayed**, and is
//! handed the same two the moment `showing` names it: a reconcile that folded
//! all of them at once is what froze a page holding fourteen seats nobody was
//! looking at (#2944). A `chat_appended` update, a held seat's `snapshot`,
//! and the record-rebuilt frames of a `seat_frames` repair answer are
//! withheld from the ring, because the record rebuilds them; the answer's
//! other frames park as unnumbered `update` frames, while a `seat_frames`
//! answer whose `frames` is not an array parks as itself with any stray
//! top-level `seq` removed (the wire's answer carries none; this guards a
//! malformed answer), and a numbered `update` envelope is held
//! with its `seq` stripped: the first fresh beat after a park opens with
//! `seat_anchors`, one watermark per held seat, so the page resumes without
//! asking for the withheld stretch.
//! **Nothing is re-read on a return**: every subject's
//! changes arrived as frames while the socket stayed open, so the ring and
//! the drawn seat's own record are the whole of what a park held back (rule
//! 32). The home roster is still copied here for the ask rule's own fold,
//! not as a record to restore. **A hidden page gets the ring
//! and nothing more**: the held frames go back on each hidden beat, which is
//! the page's proof that it runs, while the record hand-off waits for the
//! return. The ring is capped by frame count and by bytes, so a long hidden
//! spell can drop the oldest of them - a voice frame's playback and a released
//! seat are best-effort behind a hidden window, and the record is what the
//! return guarantees.

#![allow(
    clippy::unused_async,
    reason = "answer_paths waits only on Android, where the content-URI name is read; the \
              desktop keeps the one async shape the picker awaits"
)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use forge_primitives::SessionSlot;
use forge_primitives::wire::RELEASED_BEFORE_ANSWER;
use serde_json::{Value, json};
use tauri::Manager as _;
use tokio::sync::mpsc;

use crate::perf;
use crate::records::{self, Records};
use crate::socket::{AskOrigin, PendingAttach, Socket, SocketEvent, Status};

/// The bridge's log target, kept at [`crate::DEBUG_LEVEL`]: the bridge's
/// debug-level diagnostics ride this target - the parked-page ones (anchor
/// emission, the released ask, a refused catch-up read) and the refresh
/// outcomes `client_refresh` logs beside it - so [`crate::DEBUG_TARGETS`]
/// keeps them readable in `forge.log`. The parked ring's overflow warning is
/// a `warn` at the baseline level, so it stays readable whatever this target
/// is kept at.
pub(crate) const LOG_TARGET: &str = module_path!();

/// How long a page's heartbeat stays fresh. Past it the webview is presumed
/// parked - a suspended page's timers stop, so its heartbeat stops with them -
/// and raw frames are counted rather than emitted. Bounds the backlog a park
/// can leave in flight, and is what the next heartbeat's reconcile answers.
const FRESH_MS: u64 = 15_000;

/// How many frames a parked spell may hold for the page. Only frames the
/// records do NOT rebuild are kept: the chat's own bulk is rebuilt from the
/// record's conversation, and every other frame - a seat swap, a dock's
/// ending, a dictation's close, a turn end's settled delta, a non-chat
/// numbered update (`subagent_cards_changed`, `processes_changed`,
/// `hook_observation`), a voice clip - is held. On the pathological overflow
/// the OLDEST go, loudly: the newest are the ones whose effects a page would
/// still be meeting. Large deltas are bounded by [`PARKED_RING_BYTES`] well
/// before this frame count is reached.
const PARKED_RING: usize = 1024;

/// The most charged bytes a parked spell's ring may hold.
///
/// **Frame count alone does not bound the ring.** A `settled_turns` delta is
/// held like any other non-record frame (the record does not fold it) and
/// carries a turn's settled rows whose `TurnWire` bytes obey
/// `more_page_cap_kb` (512 KB by default); the encoded frame adds the
/// `SettledTurns` envelope overhead and a single over-budget frame is still
/// served because the builder keeps at least one. A long spell of large
/// deltas would grow past what 1024 frames of small updates weigh. A frame
/// that would push the ring over this budget pops the OLDEST parked frames
/// first, loudly, exactly as the count cap does.
///
/// **The budget counts charged bytes, an estimate of retained heap.** A
/// retained frame is a parsed `Value` whose tree and strings run several times
/// its compact JSON length, so [`parked_charge`] charges twice the compact
/// JSON length; the 32 MiB budget therefore holds roughly 16 MiB of compact
/// JSON. **A single frame larger than the whole budget is dropped itself** -
/// it can never fit, even on an empty ring - with a log line naming it, and
/// the ring is left intact. With `[server] more_page_cap_kb = 0` the server
/// serves a `settled_turns` delta whole and unsplit, so one delta can exceed
/// the whole budget and takes that drop path; the default 512 KB cap keeps a
/// delta far under it.
const PARKED_RING_BYTES: usize = 32 * 1024 * 1024;

/// How many answered or refused ask ids stay retired, so a duplicate Ask
/// event for one cannot re-add a ledger entry while the bookkeeping stays
/// bounded across a long connection.
const RETIRED_ASKS: usize = 64;

/// The most a seat's catch-up conversation may weigh before the hand-off
/// becomes a read instead.
///
/// **The shell's fold of a busy seat grows without bound between reads.** A
/// conversation that keeps streaming reaches tens of MB, and every switch to
/// that seat handed the page the whole thing: a multi-MB parse on the
/// renderer's main thread and a multi-MB copy it then holds. Past this bound
/// the catch-up asks the server for its own bounded page instead, which
/// re-seeds the record here and reaches the page as the catch-up it is. A
/// normal conversation is well under the bound and is still handed over with
/// no read at all, so a return stays free.
///
/// **The measure is the conversation, not the whole record.** The server's
/// page caps the conversation alone; the record's other fields (the file
/// index, the diff) ride the answer whole, so a record over the bound for
/// those would buy a read on every return and shrink nothing. **The read is
/// bounded by `server.first_frame_cap_kb`, which `0` opts out of**: with the
/// cap off, a heavy seat's answer is the page's turn count and the record can
/// stay over this bound, so every return re-reads it. That is the opt-out's
/// cost, stated rather than hidden.
const CATCH_UP_BOUND_BYTES: usize = 1024 * 1024;

/// The least time between two over-bound catch-up reads of one seat.
///
/// **A returning page is not a reason to re-read a whole session.** Measured
/// 2026-12-11: 39 unsolicited whole-session reads of one seat in 6 minutes,
/// each cutting the giant turn at 512 KB and holding that seat's update frames
/// behind it (send confirmations starved). Thirty seconds bounds that storm
/// and still lets a page that missed frames catch up while the reader looks;
/// a return with nothing landed since the last read skips the read whatever
/// the clock says.
const CATCH_UP_READ_INTERVAL: Duration = Duration::from_secs(30);

/// The stamp a seat's last whole-read answer left: when it landed, and how
/// many frames the record had folded by then.
///
/// **Taken at the answer, never at an ask.** Every whole read - the shell's
/// catch-up, the page's own subscribe or relist, a reconnect's re-subscribe,
/// a replacement read - answers as a seat snapshot, so stamping there is
/// what lets the beat see all of them; an ask-site stamp would miss the
/// reads the shell did not issue.
struct CatchUpRead {
    at: Instant,
    folds: u64,
}

/// The record's conversation as the bytes the server's page caps, counted
/// without building the serialized copy the bound exists to avoid.
fn conversation_bytes(record: &Value) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let Some(conversation) = record.get("conversation") else {
        return 0;
    };
    let mut count = Count(0);
    serde_json::to_writer(&mut count, conversation).map_or(0, |()| count.0)
}

/// One fact for the page, as the app half emits it.
///
/// **The page's model is unchanged**: frames arrive as `Inbound` exactly as
/// they did over the webview's own WebSocket, so every store and surface
/// draws from the same stream it always did. The other arm is the
/// connection's own fact, which never rode the frame stream: where it is in
/// its life.
#[derive(Debug, Clone)]
pub enum ClientEvent {
    /// The connection's state moved; the page re-reads it with `client_state`.
    Connection,
    /// **The socket's liveness beat saw bytes move.** The page's silence
    /// line counts what reaches it; an idle link carries only the server's
    /// control pings, so this is the word that keeps a healthy link from
    /// looking quiet.
    Alive,
    /// **Bytes are moving on the link, at a cadence of its own.** The read
    /// bound needs evidence inside its five seconds; the beat's fifteen is
    /// too coarse for a frame still crossing.
    Progress,
    /// A `ServerMessage`, as itself.
    Inbound(Value),
    /// A forwarded frame's own facts: its subject, raw length, the parse
    /// this half took, and the kind the message carried (`snapshot`, `page`,
    /// `patch`, `settled_turns`), for the page's perf log (#2513, row 193d9eac).
    Framed { subject: Value, bytes: usize, parse_ms: f64, kind: String },
    /// A subscribe frame finished writing in this half, with its wait
    /// (#2513).
    Written { key: String, declared: bool, waited_ms: f64 },
    /// A subscribe or `seat_range` ask the page's ordering layers mark: the
    /// wire frame was written with this ask id. `kind` is `"subscribe"` or
    /// `"range"`.
    Ask { seat: Value, ask: u64, kind: &'static str },
    /// A page ask that was cancelled before its answer: its mark is lost.
    AskLost { seat: Value, ask: u64, kind: &'static str },
    /// A subscribe was refused, with the core's own words. `ask` names the
    /// ask id the page's mark is keyed by when the refused ask was the page's
    /// own; a shell read's refusal (a replacement read) carries none, so the
    /// page refuses the record without losing an ask it never minted.
    Refused { key: String, why: String, ask: Option<u64> },
    /// A shell event the page listens for by name (the browser overlay and
    /// the terminal surface), with its payload built before the bridge guard
    /// was taken. The pump serializes and emits it outside the lock under the
    /// connection epoch fence.
    Shell { event: &'static str, payload: Value },
    /// One frame of the desktop's own capture, for the page to stream.
    Mic(Vec<u8>),
}

/// One event on the bridge's way to the page, tagged with the connection
/// epoch it was emitted under.
///
/// **The pump drops what a replaced connection queued.** The bridge bumps the
/// fence at the start of every `connect`, so an event emitted under an older
/// epoch that is still waiting in the channel is superseded and never
/// delivered to the fresh page.
///
/// **The parked ring's hand-over is exempt (`epoch: None`).** The ring
/// outlives the connection it was kept across, and its frames cannot all be
/// rebuilt from a record: it holds page-only frames no record rebuilds
/// (`releasing`, notices, errors, unknown variants) alongside frames the
/// record folds yet the page still receives (a seat's patch, non-chat numbered
/// updates). A second connect that advances the fence before the pump drains
/// the queue must not drop them, so they carry no epoch and are delivered
/// whatever the live fence is when the pump reads them.
#[derive(Debug)]
pub struct Emitted {
    /// The connection epoch the event was emitted under, or `None` for a
    /// parked ring frame that crosses the fence.
    pub epoch: Option<u64>,
    pub event: ClientEvent,
}

/// Where a bridge's events go.
///
/// **The shipping shell takes the fenced channel**, each event tagged with its
/// connection epoch; a test that drives the mic bridge directly still reads
/// plain [`ClientEvent`]s and needs no tag.
enum EventSink {
    Plain(mpsc::UnboundedSender<ClientEvent>),
    Fenced(mpsc::UnboundedSender<Emitted>),
}

/// One outstanding wire ask in the bridge's ledger, by the ask id minted for
/// the frame.
#[derive(Clone, Debug)]
struct WireAsk {
    key: String,
    origin: AskOrigin,
    /// The seat's run generation when the ask was issued: a shell read's
    /// answer is stale once the run has moved on.
    run: u64,
    /// How many frames the folded record had moved when the ask was issued:
    /// a shell read's answer is stale when frames folded since then have
    /// carried the record past the answer's own count.
    folds: u64,
}

/// The slot value a seat subject key names, or `None` for any other key.
fn seat_of_key(key: &str) -> Option<Value> {
    let rest = key.strip_prefix("session:")?;
    let mut parts = rest.split('\u{0}');
    let (org, project, label) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    Some(json!({ "org": org, "project": project, "label": label }))
}

/// Move one seat's run generation on: a numbered seal folded, anchors
/// emitted, or a fresh snapshot that changed the occupant or restarted.
fn bump_run(runs: &mut HashMap<String, u64>, key: &str) {
    let run = runs.entry(key.to_owned()).or_insert(0);
    *run = run.saturating_add(1);
}

/// The oldest (smallest id) outstanding ask for `key`, which is the one the
/// server answers first when several are out.
#[cfg(test)]
fn oldest_ask(asks: &HashMap<u64, WireAsk>, key: &str) -> Option<u64> {
    asks.iter().filter(|(_, ask)| ask.key == key).min_by_key(|(id, _)| **id).map(|(id, _)| *id)
}

/// Remember an ask id whose answer or refusal landed, keeping the retired
/// window bounded to [`RETIRED_ASKS`].
fn retire_ask(retired: &mut VecDeque<u64>, ask: u64) {
    if retired.len() >= RETIRED_ASKS {
        retired.pop_front();
    }
    retired.push_back(ask);
}

/// Record one ask the bridge itself just issued, at the moment it was issued:
/// its run generation and the seat's fold count then are what its answer is
/// judged against, and recording it before the socket task writes the frame
/// lets back-to-back reads (a REPLACES burst, a page ask racing a catch-up)
/// see the ask in flight.
fn record_ask(state: &mut State, ask: u64, key: &str, origin: AskOrigin) {
    let run = state.runs.get(key).copied().unwrap_or(0);
    let folds = state.records.moved(key);
    state.known.insert(ask);
    state.asks.insert(ask, WireAsk { key: key.to_owned(), origin, run, folds });
}

/// One subject the page watches: its own subject, how many page readers hold
/// it, and the declaration they asked with.
struct Watch {
    what: Value,
    readers: usize,
    answering: bool,
    /// Whether the last read asked for this subject was the review page's
    /// own. Follows the page holding the seat, so a review open that drops
    /// comes back as the read it was rather than as an ordinary record.
    review: bool,
    /// A REPLACES frame that arrived while a read for this seat was in
    /// flight and could not answer it: the occupant (inner `None` for a
    /// `spawning` frame) is asked when the next answer for the seat lands.
    /// A released sentence for the in-flight read leaves this standing.
    #[allow(
        clippy::option_option,
        reason = "the outer None is nothing owed and Some(None) an owed spawning read"
    )]
    replace_owed: Option<Option<String>>,
    /// Whether this watch has asked for a subject with no socket to carry it.
    ///
    /// **The one state a reconnect must re-ask a seat in.** A page's subscribe
    /// can arrive before the bridge has a socket at all (a page subscribing
    /// before its own `client_connect` has made one), and such a watch has
    /// never been on a wire: the server holds nothing, and
    /// [`Bridge::connect`]'s own rule - a seat is the page's to re-open after
    /// a socket change - would otherwise leave it subscribed nowhere, for the
    /// connection's life (#3002). Cleared when a socket carries it.
    pending: bool,
}

/// A live takeover's viewer, as the attach asked for it.
///
/// **The server drops a viewer with the socket it attached on**, so a
/// reconnect has to ask again or the surface keeps a picture no gesture can
/// reach. Kept here rather than in the page: the connection's own life is
/// this half's to watch.
#[derive(Clone)]
struct Attach {
    seat: Value,
    /// The tab the attach landed on, kept for this side's own calls.
    tab: Option<u16>,
    /// The page the attach was addressed by, when it came from a hand-off.
    /// **A reconnect asks for this, not the number**: the number names a
    /// different tab after a host replacement.
    page: Option<String>,
}

/// Which kind of attach operation holds the current attach generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachOp {
    /// A page-initiated attach (`browser_view` / `browser_view_page`).
    Attach,
    /// A reconnect's automatic re-attach of the recorded attach.
    Reattach,
}

/// Which viewer lower a bridge failure path asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewerLower {
    /// Lower unless a newer attach already installed its viewer, pinned to
    /// the attach token the refusal started under.
    IfToken(u64),
    /// Lower unless a newer attach already owns the viewer or the failure
    /// names a different known pair, pinned to the attach token read under
    /// the guard. A failure naming no identity, or arriving before a pair
    /// was named, is not filtered by the pair check, but it still obeys the
    /// token pin: a lower pinned to a generation older than a pending claim
    /// is refused. A pair-named failure while a claim is pending also
    /// refuses: the viewer still holds the old pair until the push names
    /// the new one.
    For { id: Option<u16>, tab: Option<u16>, token: u64 },
}

struct State {
    records: Records,
    held: HashMap<String, Watch>,
    /// The held keys in first-asked order. `held` is a map, and a reconnect
    /// must re-ask the FIRST subject subscribed, as `socket.ts`'s
    /// `held.values()` (insertion-ordered) does - a HashMap's own order is
    /// arbitrary and would re-ask a different subject per run.
    order: Vec<String>,
    socket: Option<Socket>,
    /// Which socket is the CURRENT one, so a replaced socket's late events -
    /// a `Status::Open` from a watcher still retrying behind a fresh
    /// connection - are ignored rather than counted.
    socket_id: u64,
    status: &'static str,
    /// How many sockets have OPENED on this bridge.
    ///
    /// **The page's proof that the connection it believes open is the one
    /// still there.** A webview suspended across a drop and its reconnect
    /// wakes to a socket that is already `open` again: every queued
    /// connection notice re-reads the CURRENT state, so the page never sees
    /// the `connecting` and would keep a frozen record for ever. A greeting
    /// is not that proof - the first socket's greeting is delivered twice
    /// and two reconnects to one server carry the same value - so the shell
    /// counts the sockets themselves and the page compares.
    ///
    /// Bumped on every `Status::Open`, not in [`Bridge::connect`]: the
    /// socket reconnects itself, and its own retries never pass through
    /// `connect`.
    generation: u64,
    greeting: Option<Value>,
    /// When the page last heartbeated. **Every frame the records do not
    /// rebuild is HELD, not dropped** (rule 25): the ring carries a released
    /// seat, a dock's ending, a dictation's close, a prompt's queued row and
    /// an error across the spell, and the reconcile flushes it first. A
    /// `chat_appended` update, a held seat's `snapshot`, and the
    /// record-rebuilt frames of a `seat_frames` repair answer are withheld
    /// from the ring: the record rebuilds them. The answer's other frames park
    /// as unnumbered `update` frames, and an answer whose `frames` is not an
    /// array parks as itself with any stray top-level `seq` removed (the
    /// wire's answer carries no top-level `seq`; this guards a malformed one).
    last_beat: Option<Instant>,
    /// Whether the page's last beat said it was drawing.
    ///
    /// **A hidden page is not fresh, whatever its pulse says.** The pulse is
    /// stamped when a socket opens too (a re-subscribe's answers would
    /// otherwise be held for no reason), and a reconnect while the page is
    /// hidden must not hand it a frame it will only fold: `forward` asks
    /// this beside the pulse's age.
    visible: bool,
    suppressed: u64,
    /// Frames the park kept back, held while the page is parked, oldest first,
    /// paired with the charged bytes [`parked_charge`] gave each so eviction
    /// needs no re-measure.
    ///
    /// **Drained by a visible beat, under the same guard that stamps the
    /// pulse and makes the page fresh, by a hidden beat's idle flush, the
    /// reconcile on return, a `Status::Open`, or a fresh `connect`.**
    /// `forward_locked` treats a non-empty ring as not fresh, so a live frame
    /// cannot be emitted ahead of the older parked frames it would overtake.
    /// No parked `update` envelope carries its seat-stream `seq`: a numbered
    /// `update` envelope is parked with its envelope `seq` removed, because
    /// the page's ordering layers would read the gap over the withheld chat
    /// frames as a hole and ask to repair it; the records kept the count, and
    /// the resume anchors restore where each seat's stream stands. Inner
    /// payload numbers - a voice clip's own `seq`, a snapshot's
    /// `data.header.seq` - stay as payload. Bounded by [`PARKED_RING`] frames
    /// and [`PARKED_RING_BYTES`] charged bytes.
    parked: VecDeque<(Value, usize)>,
    /// The parked ring's charged byte total, as [`parked_charge`] counted each
    /// frame.
    parked_bytes: usize,
    /// Whether a numbered seat frame, a `seat_frames` answer, or a held
    /// seat's snapshot reached the parked ring or was withheld since the
    /// bridge was last fresh. The resume anchors are owed once one has,
    /// because the page's stream numbering skipped those numbers.
    stream_gap: bool,
    /// Held seat keys whose snapshot was withheld from a parked page since
    /// the record last handed the page a copy.
    ///
    /// **A withheld snapshot is a whole read that never reached the page.**
    /// A seat whose stored record still exceeds [`CATCH_UP_BOUND_BYTES`] must
    /// be read on return rather than handed over, and the last-read stamp
    /// cannot skip that read: the answer that stamped it was the one
    /// withheld, so its beat would rate-limit the return into never
    /// delivering. Cleared by a fresh forward, a catch-up hand-off, connect,
    /// an open socket, or the watch's release.
    withheld_snapshots: HashSet<String>,
    /// Seats whose catch-up read is owed and not in flight: one refused or
    /// released, or news that landed inside the interval beat.
    ///
    /// **An owed read is retried on the next visible beat**, so the page does
    /// not keep the pre-park conversation until the seat is left and
    /// re-shown, and a frame that landed inside the beat is read once the
    /// interval elapses rather than being dropped until some unrelated event
    /// asks again. The mark goes with any snapshot that lands for the seat,
    /// the hand-off that replaces it, or the seat's release; the released-
    /// before-answer sentence sets it only while a catch-up is pending (the
    /// read went with the release, so a re-ask is owed), never for a seat
    /// with no read of its own out.
    catch_up_failed: HashSet<String>,
    /// When each over-bound seat's record was last rewritten by a whole-read
    /// answer, and how far it had folded by then.
    ///
    /// **The beat that keeps a return from becoming a poll.** An over-bound
    /// seat is read rather than handed its record over, and a page that keeps
    /// going away and coming back would otherwise re-read the whole session on
    /// every return. One read a [`CATCH_UP_READ_INTERVAL`], and none when the
    /// record has not moved since the last one (see [`Bridge::catch_up`]).
    catch_up_reads: HashMap<String, CatchUpRead>,
    /// The interval [`State::catch_up_reads`] enforces.
    ///
    /// A field rather than the constant alone so a test drives the beat by
    /// hand instead of waiting thirty seconds for the next read.
    catch_up_interval: Duration,
    /// The shell's ledger of outstanding wire asks, by the ask id minted for
    /// the frame: what tells a snapshot answer its origin, the freshness
    /// verdict every origin's answer carries (a shell read's, or a page
    /// answer's the shell judged for its folded record), and which page mark
    /// a refusal or a released sentence is about. A stale answer of either
    /// origin rides `fresh: false`, so the page's gate and seat store do not
    /// seed from it or adopt it as fresh.
    asks: HashMap<u64, WireAsk>,
    /// Every ask id currently in `asks`: what stops the socket's own ask
    /// event at write time from re-recording an id the bridge already
    /// recorded at issue (a page ask) and overwriting its recorded run and
    /// fold count. The id is pruned from both maps when its answer or refusal
    /// lands - the socket emits the ask event before it can read any answer,
    /// so a late event cannot race the removal - and cleared with the asks
    /// when a connection's asks die.
    known: HashSet<u64>,
    /// The most recently answered or refused ask ids, bounded to
    /// [`RETIRED_ASKS`]: a duplicate Ask event for one must not re-add a
    /// ledger entry for an ask whose answer already landed.
    retired: VecDeque<u64>,
    /// Per-seat run generation, bumped when the shell folds a numbered
    /// `connected` / `session_replaced` seal, when it emits resume anchors
    /// for the seat, and when a fresh snapshot changes the occupant or
    /// restarts the run. A shell read's answer is fresh only while its ask's
    /// run is still the seat's run.
    runs: HashMap<String, u64>,
    /// The held seats whose page copy a stale beat proved untrustworthy.
    ///
    /// **A seat is marked when a reconcile proves the page was not current**,
    /// whether or not this half counted a suppressed frame - a webview can
    /// swallow one without the count noticing - and the mark is spent by
    /// handing that seat its record: now, if it is the one being drawn, or
    /// when `showing` names it (#2944). An over-bound seat is read instead,
    /// and its mark is spent by the answer that re-seeds the record. Fourteen
    /// of fifteen seats a park replayed were seats nobody was drawing.
    behind: HashSet<String>,
    /// The takeover's live viewer, re-attached on every reconnect while it
    /// is set; a lower clears it.
    attach: Option<Attach>,
    /// Which attach operation is current: a fresh token claimed when an
    /// attach, re-attach or lower STARTS. A completion or refusal that does
    /// not hold the current token is superseded and reaches nothing.
    attach_generation: u64,
    /// The attach operation that claimed the current generation and is still
    /// in flight; `None` once it landed, failed or was lowered.
    attach_in_flight: Option<AttachOp>,
    /// The tab the in-flight attach asked for, when it named one. A page
    /// attach or a resolved default names none, and its push names the pair.
    attach_expect_tab: Option<u16>,
    /// The `(profile id, tab)` the current attach's `browser_view` push
    /// named. Relayed frames and later pushes must match it; cleared when an
    /// attach starts (`claim_attach`), on a lower or attach refusal
    /// (`browser_detach`, `drop_attach`, `reattach_failed`) and on connect.
    /// The `error` (`what: browser_view`) and `browser_surface_failed`
    /// message arms lower the viewer without clearing this or `attach`.
    viewer_pair: Option<(u16, u16)>,
    /// The bridge attach generation whose push installed the pair the viewer
    /// still shows. The failure arms pin their lower to it when known, so a
    /// failure processed after a new claim does not name the freshly claimed
    /// generation. A claim, [`Bridge::browser_detach`] and
    /// [`Bridge::connect`] keep it because the viewer still holds the old
    /// pair there; it is cleared only where a refusal or lower clears the
    /// viewer (`drop_attach`, `reattach_failed`) and replaced by the
    /// `browser_view` push that installs a new pair.
    viewer_pair_generation: Option<u64>,
    /// The profile the viewed page belongs to, from the last `browser_view`:
    /// **the perf marks name it**, so two profiles' tab 2s are not one page
    /// in the log (#2645).
    view_profile: Option<String>,
    /// The tab a gesture is waiting for a frame from: the round trip's other
    /// end, spent by the first frame on that tab (#2645).
    awaiting_paint: Option<u16>,
    /// The seat the page has on screen, as the last `showing` said.
    shown: Option<SessionSlot>,
    /// The asks this half has announced, over the home reads it sees.
    announced: crate::asks::Asks,
}

/// Whether any outstanding wire ask for `key` has an origin `wanted`
/// accepts.
fn asking(state: &State, key: &str, wanted: impl Fn(&AskOrigin) -> bool) -> bool {
    state.asks.values().any(|ask| ask.key == key && wanted(&ask.origin))
}

/// Whether the page is here to draw: visible, and its pulse fresh.
///
/// **A hidden page is parked exactly as a stale one is.** Opening a socket
/// stamps the pulse, so the age alone would let a beat reach a page that
/// draws none; the visibility the last beat carried is the other half of the
/// test, and it is the page's own.
fn page_is_fresh(state: &State) -> bool {
    state.visible
        && state.last_beat.is_some_and(|at| at.elapsed() < Duration::from_millis(FRESH_MS))
}

/// Whether an answer is current: its ask's run is still the seat's run, and
/// frames folded since the ask have not carried the record past the answer's
/// own number (same occupant, answer `header.seq` behind the folded record's).
/// A same-occupant lowering with no folds since the ask is a server restart
/// and fresh.
fn shell_answer_fresh(state: &State, key: &str, wire: &WireAsk, data: &Value) -> bool {
    if state.runs.get(key).copied().unwrap_or(0) != wire.run {
        return false;
    }
    let Some(Ok(record)) = state.records.read(key) else { return true };
    let same_epoch = record.pointer("/header/session_id").and_then(Value::as_str)
        == data.pointer("/header/session_id").and_then(Value::as_str);
    let behind = same_epoch
        && matches!(
            (
                data.pointer("/header/seq").and_then(Value::as_u64),
                record.pointer("/header/seq").and_then(Value::as_u64),
            ),
            (Some(answer), Some(held)) if answer < held
        );
    !(behind && state.records.moved(key) > wire.folds)
}

/// Where a bridge's ask notices go.
///
/// **A seam for the tests, not a second delivery**: the shipping type is
/// `PlatformAlerts`, which hands each notice to the notification thread.
trait Alerts: Send + Sync {
    fn raise(&self, seat: &SessionSlot, kind: crate::notify::AskKind);
    /// A decision wait on the board, announced once per raise.
    fn raise_wait(&self, notice: &crate::notify::WaitNotice);
}

/// The shell's delivery: one job per notice on the notification thread.
struct PlatformAlerts {
    app: tauri::AppHandle,
}

impl Alerts for PlatformAlerts {
    fn raise(&self, seat: &SessionSlot, kind: crate::notify::AskKind) {
        crate::notify::raise(&self.app, seat, kind);
    }

    fn raise_wait(&self, notice: &crate::notify::WaitNotice) {
        crate::notify::raise_wait(&self.app, notice);
    }
}

/// What came of one refresh ask, so a caller logs the cause a drop happened
/// for and answers the page's bool: `true` only for [`Self::Sent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// The ask was minted and written to the live socket.
    Sent,
    /// `instance` names a page connection this bridge has replaced, so the
    /// ask is dropped rather than laid on the live connection.
    StaleInstance,
    /// The subject keys nothing (`records::subject_key` is empty), so no ask
    /// can be keyed or answered.
    EmptyKey,
    /// No socket is open to carry the ask.
    NoSocket,
}

impl RefreshOutcome {
    /// Whether the ask went on the wire; the bool `client_refresh` answers
    /// the page with.
    pub fn sent(self) -> bool {
        self == Self::Sent
    }
}

/// The app half, as the Tauri layer drives it.
pub struct Bridge {
    state: Mutex<State>,
    /// The app, for the one sink the socket needs: relayed browser frames
    /// land in the viewer, which draws on the main thread. `None` in a test
    /// that never draws one.
    app: Option<tauri::AppHandle>,
    events: EventSink,
    /// The live connection epoch: the socket id the current connection was
    /// opened under. Events are tagged with it and the pump drops anything a
    /// previous connection queued under an older value.
    epoch: Arc<AtomicU64>,
    /// Where ask notices go; `None` in a test that does not record them.
    alerts: Option<Arc<dyn Alerts>>,
    /// Whether the person is looking at the app, as the last focus or
    /// life-cycle event said. **Seeded true**: the window is what activated
    /// the app, and every later change arrives as an event.
    attention: AtomicBool,
    /// The wire sequence for the viewer's input, minted here so the overlay
    /// and the page share one ordered stream.
    input_seq: AtomicU64,
    /// The ask counter shared by every socket this bridge opens: one monotonic
    /// sequence for the bridge's life, so a replaced connection's first ask
    /// continues upward and never aliases a live connection's ask ids.
    next_ask: Arc<AtomicU64>,
    /// **One picker at a time.** A newer ask while a panel is open would
    /// otherwise open a second panel for a dialog the first is already
    /// answering; the open panel's answer follows the newest ask instead.
    picking: std::sync::atomic::AtomicBool,
    /// The ask the open panel's answer belongs to.
    live_file: AtomicU64,
    /// When a browser refusal was last logged, **on the monotonic clock**:
    /// a backwards system clock step would otherwise silence the record
    /// until it caught up. A pointer move is a stream - a surface with no
    /// role is refused one per move - and the first of the burst is the
    /// record, not every frame.
    refusal_logged: Mutex<Option<Instant>>,
    /// How many times [`Bridge::lock`] ran, so a test can pin that an arm
    /// folds and forwards under one guard rather than dropping and
    /// re-acquiring.
    #[cfg(test)]
    locks: AtomicU64,
    /// The viewer lowers this bridge asked for, in order, so a test can pin
    /// the token each failure path passes to the viewer's own check.
    #[cfg(test)]
    lowers: Mutex<Vec<ViewerLower>>,
    /// The attach tokens this bridge stamped into the viewer, in order, so a
    /// test can pin that each attach path claims its token before its push.
    #[cfg(test)]
    claims: Mutex<Vec<u64>>,
    /// How many of those lowers ran with the bridge guard free: a lower waits
    /// on the viewer's state lock and the overlay, so it must never hold the
    /// bridge guard.
    #[cfg(test)]
    lowers_unlocked: AtomicU64,
    /// How many relayed browser frames passed the attach gate, so a test can
    /// pin that a kept frame sent before the attach reply was kept or dropped.
    #[cfg(test)]
    frames_passed: AtomicU64,
}

/// Clears the picker flag however the picker ends, a panic included.
struct Picking<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for Picking<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// The next socket number for a bridge, unique for the process's life.
///
/// Process-wide rather than per bridge so two bridges in one process - a
/// test's, a scratch instance beside the real one - cannot hand the same
/// number to different sockets.
fn mint_socket_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Bridge {
    pub fn new(
        app: Option<tauri::AppHandle>,
        events: mpsc::UnboundedSender<ClientEvent>,
    ) -> Arc<Self> {
        let alerts = app
            .as_ref()
            .map(|app| Arc::new(PlatformAlerts { app: app.clone() }) as Arc<dyn Alerts>);
        Self::with_sink(app, EventSink::Plain(events), alerts)
    }

    /// The shipping constructor: every event crosses tagged with the
    /// connection epoch it was emitted under.
    pub(crate) fn new_fenced(
        app: Option<tauri::AppHandle>,
        events: mpsc::UnboundedSender<Emitted>,
    ) -> Arc<Self> {
        let alerts = app
            .as_ref()
            .map(|app| Arc::new(PlatformAlerts { app: app.clone() }) as Arc<dyn Alerts>);
        Self::with_sink(app, EventSink::Fenced(events), alerts)
    }

    /// The one constructor, so a test can hand in its own recorder.
    fn with_sink(
        app: Option<tauri::AppHandle>,
        events: EventSink,
        alerts: Option<Arc<dyn Alerts>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                records: Records::new(),
                held: HashMap::new(),
                order: Vec::new(),
                socket: None,
                socket_id: 0,
                status: "connecting",
                generation: 0,
                greeting: None,
                last_beat: None,
                visible: true,
                suppressed: 0,
                parked: VecDeque::new(),
                parked_bytes: 0,
                stream_gap: false,
                withheld_snapshots: HashSet::new(),
                catch_up_failed: HashSet::new(),
                catch_up_reads: HashMap::new(),
                catch_up_interval: CATCH_UP_READ_INTERVAL,
                asks: HashMap::new(),
                known: HashSet::new(),
                retired: VecDeque::new(),
                runs: HashMap::new(),
                behind: HashSet::new(),
                attach: None,
                attach_generation: 0,
                attach_in_flight: None,
                attach_expect_tab: None,
                viewer_pair: None,
                viewer_pair_generation: None,
                view_profile: None,
                awaiting_paint: None,
                shown: None,
                announced: crate::asks::Asks::default(),
            }),
            app,
            events,
            epoch: Arc::new(AtomicU64::new(0)),
            alerts,
            attention: AtomicBool::new(true),
            input_seq: AtomicU64::new(0),
            next_ask: Arc::new(AtomicU64::new(1)),
            picking: std::sync::atomic::AtomicBool::new(false),
            live_file: AtomicU64::new(0),
            refusal_logged: Mutex::new(None),
            #[cfg(test)]
            locks: AtomicU64::new(0),
            #[cfg(test)]
            lowers: Mutex::new(Vec::new()),
            #[cfg(test)]
            claims: Mutex::new(Vec::new()),
            #[cfg(test)]
            lowers_unlocked: AtomicU64::new(0),
            #[cfg(test)]
            frames_passed: AtomicU64::new(0),
        })
    }

    /// The live connection epoch's fence, shared with the event pump so it
    /// can drop events a replaced connection queued.
    pub(crate) fn epoch_fence(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.epoch)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        #[cfg(test)]
        self.locks.fetch_add(1, Ordering::Relaxed);
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn emit(&self, event: ClientEvent) {
        match &self.events {
            EventSink::Plain(tx) => {
                let _ = tx.send(event);
            }
            EventSink::Fenced(tx) => {
                let epoch = self.epoch.load(Ordering::Acquire);
                let _ = tx.send(Emitted { epoch: Some(epoch), event });
            }
        }
    }

    /// Hand one parked frame to the page, **outside the connection fence**.
    ///
    /// The ring outlives the connection it was held across and its frames
    /// cannot all be rebuilt from a record - page-only frames (`releasing`,
    /// notices, errors, unknown variants) sit beside frames the record folds
    /// yet the page still receives (a seat's patch, non-chat numbered
    /// updates): a connect that advances the fence before the pump drains the
    /// queued hand-over must not drop them, so they carry no epoch
    /// (`Emitted::epoch: None`).
    fn emit_parked(&self, message: Value) {
        let event = ClientEvent::Inbound(message);
        match &self.events {
            EventSink::Plain(tx) => {
                let _ = tx.send(event);
            }
            EventSink::Fenced(tx) => {
                let _ = tx.send(Emitted { epoch: None, event });
            }
        }
    }

    /// Hand one shell event to the page through the fenced event sink.
    ///
    /// **The frame-sized work stays off the bridge lock.** The payload is
    /// built before the caller takes the state guard; the guard only moves it
    /// into the sink (a non-blocking send), and the shipping pump serializes
    /// and emits it outside the lock. Like every bridge event it is tagged
    /// with the connection epoch at emit time, so one queued from a replaced
    /// connection is dropped instead of reaching the fresh page.
    fn shell(&self, event: &'static str, payload: Value) {
        self.emit(ClientEvent::Shell { event, payload });
    }

    /// The connection as it stands: a fresh clone per call, so a reconnect
    /// between calls is simply picked up next time.
    pub(crate) fn socket(&self) -> Option<Socket> {
        self.lock().socket.clone()
    }

    /// Attach this connection to a seat's browser tab as a viewer, answering
    /// the profile and tab the server attached: a refused attach is the
    /// surface's sentence. **The answer is the pair the surface's Done
    /// lowers**, since a raise that named no tab resolved to the asking
    /// seat's own current one.
    pub async fn browser_view(&self, seat: Value, tab: Option<u16>) -> Result<Value, String> {
        let (socket_id, token, request) = {
            let mut state = self.lock();
            let socket = state.socket.clone().ok_or_else(|| "the socket is not open".to_owned())?;
            let token = claim_attach(&mut state, AttachOp::Attach, tab);
            self.attach_claimed(token);
            // **The request goes out under the guard that claimed its
            // token**: a newer attach or lower that starts after this one is
            // enqueued after it on the wire, so the server's viewer ends on
            // the newest local intent.
            let request = socket.begin_browser_view(seat.clone(), tab);
            (state.socket_id, token, request)
        };
        let pending = match request {
            Ok(pending) => pending,
            Err(why) => {
                self.drop_attach(socket_id, token, &why);
                return Err(why);
            }
        };
        let attached = match pending.wait().await {
            Ok(attached) => attached,
            Err(why) => {
                self.drop_attach(socket_id, token, &why);
                return Err(why);
            }
        };
        // **A landed attach is the takeover's to keep**: the next reconnect
        // asks for it again, so the surface never outlives its viewer. The
        // resolved tab is kept, not the request's own, so a reconnect asks
        // for the very tab that came up.
        let resolved =
            attached.get("tab").and_then(Value::as_u64).and_then(|tab| u16::try_from(tab).ok());
        let mut state = self.lock();
        // **The answer belongs to the connection and attach token it
        // started under**: a connect, a lower or a newer attach that landed
        // while this was in flight owns the surface now.
        if state.socket_id == socket_id && state.attach_generation == token {
            state.attach = Some(Attach { seat, tab: resolved, page: None });
            state.attach_in_flight = None;
            state.attach_expect_tab = None;
        }
        Ok(attached)
    }

    /// Open the page a parked hand-off named.
    ///
    /// **The page is what a reconnect asks for**: a tab number survives a
    /// host replacement in name only.
    pub async fn browser_view_page(&self, seat: Value, target: String) -> Result<Value, String> {
        let (socket_id, token, request) = {
            let mut state = self.lock();
            let socket = state.socket.clone().ok_or_else(|| "the socket is not open".to_owned())?;
            let token = claim_attach(&mut state, AttachOp::Attach, None);
            self.attach_claimed(token);
            let request = socket.begin_browser_view_page(seat.clone(), target.clone());
            (state.socket_id, token, request)
        };
        let pending = match request {
            Ok(pending) => pending,
            Err(why) => {
                self.drop_attach(socket_id, token, &why);
                return Err(why);
            }
        };
        let attached = match pending.wait().await {
            Ok(attached) => attached,
            Err(why) => {
                self.drop_attach(socket_id, token, &why);
                return Err(why);
            }
        };
        let resolved =
            attached.get("tab").and_then(Value::as_u64).and_then(|tab| u16::try_from(tab).ok());
        let mut state = self.lock();
        if state.socket_id == socket_id && state.attach_generation == token {
            state.attach = Some(Attach { seat, tab: resolved, page: Some(target) });
            state.attach_in_flight = None;
            state.attach_expect_tab = None;
        }
        Ok(attached)
    }

    /// A refused attach is the surface's failure, not the last tab's picture
    /// left standing over it: the old attachment is dropped, and the overlay
    /// is lowered under the sentence.
    ///
    /// **Pinned to the socket and attach token the attach started under**: a
    /// refusal that lands after a lower, a newer attach or a connection swap
    /// reaches nothing - the surface now belongs to that later owner. The
    /// socket and token check, the cleared attachment and the
    /// `browser_surface_failed` frame share one guard; the lower
    /// (`browser::lost_if`) runs after it and is pinned to the same token in
    /// the viewer's own state, so a newer attach that installed after the
    /// guard was released is neither cleared nor stalled behind it. No shell
    /// event is emitted on this path and no message is forwarded.
    fn drop_attach(&self, socket_id: u64, token: u64, why: &str) {
        {
            let mut state = self.lock();
            if state.socket_id != socket_id || state.attach_generation != token {
                return;
            }
            state.attach = None;
            state.attach_in_flight = None;
            state.attach_expect_tab = None;
            state.viewer_pair = None;
            state.viewer_pair_generation = None;
            self.emit(ClientEvent::Inbound(json!({
                "kind": "browser_surface_failed",
                "reason": why,
            })));
        }
        // **The lower runs off the bridge guard.** `browser::lost_if` takes
        // the viewer's state lock (briefly: the frame decode runs outside it)
        // and the overlay lock, and a refused attach holding the bridge guard
        // across either would stall every bridge user behind it. The viewer
        // checks the attach token under its own lock, so a newer attach that
        // installed in the gap keeps its viewer.
        self.lower_viewer(ViewerLower::IfToken(token));
    }

    /// Stamp a newly claimed attach's token into the viewer under the bridge
    /// guard that claimed it, so a stale lower pinned to an older token
    /// already sees the newer owner before the attach's push lands.
    fn attach_claimed(&self, token: u64) {
        #[cfg(test)]
        self.claims.lock().unwrap_or_else(PoisonError::into_inner).push(token);
        if let Some(app) = &self.app {
            crate::browser::attach_claimed(app, token);
        }
    }

    /// Ask the viewer to lower, outside the bridge guard. **The pin lives in
    /// the viewer's own state**: a newer attach's viewer survives an earlier
    /// refusal's lower even when it installed after the guard was released.
    fn lower_viewer(&self, lower: ViewerLower) {
        #[cfg(test)]
        {
            self.lowers.lock().unwrap_or_else(PoisonError::into_inner).push(lower);
            if self.state.try_lock().is_ok() {
                self.lowers_unlocked.fetch_add(1, Ordering::Relaxed);
            }
        }
        let Some(app) = &self.app else { return };
        match lower {
            ViewerLower::IfToken(token) => crate::browser::lost_if(app, token),
            ViewerLower::For { id, tab, token } => crate::browser::lost_for(app, id, tab, token),
        }
    }

    /// One surface failure under the caller's state guard: the page's shell
    /// event and the frame forward. **The overlay lower runs after the guard
    /// is released** (see [`Self::lower_viewer`]), so a main-thread layout
    /// cannot stall every bridge user behind the failure.
    fn surface_failed_locked(&self, state: &mut State, emit: Value, message: Value) {
        self.shell("browser_surface_failed", emit);
        self.forward_locked(state, message, None);
    }

    /// The takeover lowered: stop viewing the profile, so the server's idle
    /// clock can release it.
    ///
    /// **A lower with nothing attached and no attach in flight sends
    /// nothing.** The page lowers on several paths (its own close, its
    /// unmount, the hardware Back) and more than one can fire for one
    /// takeover; each one used to tell the server to detach an attachment
    /// that was already gone.
    ///
    /// **The detach goes out under the guard that takes the attach and claims
    /// the fresh generation.** The socket post is a non-blocking channel
    /// send, so the guard costs nothing there, and holding it across the post
    /// pins the lower between the attach it took and the wire: a newer
    /// `browser_view` cannot start between them and have its server viewer
    /// detached by this lower.
    pub fn browser_detach(&self) {
        let mut state = self.lock();
        let held = take_attach(&mut state);
        let pending = state.attach_in_flight.take();
        state.attach_expect_tab = None;
        state.viewer_pair = None;
        // The viewer keeps its old pair and token across the lower, so
        // `viewer_pair_generation` stays: a stale failure pins its lower to
        // the generation that installed the pair the viewer still holds.
        state.attach_generation = state.attach_generation.wrapping_add(1);
        // **An attach in flight has its request out ahead of this lower**, so
        // the server can hold a viewer for it even with nothing landed here
        // yet: the detach goes out behind that request and clears it.
        if (held.is_some() || pending == Some(AttachOp::Attach))
            && let Some(socket) = state.socket.clone()
        {
            socket.browser_detach();
        }
    }

    /// Open this machine's picker for a page's file chooser and answer it.
    ///
    /// **A dismiss is an answer too**: the host is told with no paths, which
    /// cancels CEF's dialog rather than leaving the page waiting on one.
    async fn pick_files(self: &Arc<Self>, app: &tauri::AppHandle, multiple: bool) {
        use tauri_plugin_dialog::DialogExt as _;

        // **The flag is held for the panel's whole life**, so a newer ask
        // cannot stack a second panel on top of this one.
        let _picking = Picking(&self.picking);
        let opening = self.live_file.load(std::sync::atomic::Ordering::Acquire);
        tauri_plugin_log::log::info!(
            "the page's file chooser opens this machine's picker (event_name \
             client_browser_file_picker, id {opening}, multiple {multiple})"
        );
        let picked = if multiple {
            let (tx, rx) = tokio::sync::oneshot::channel();
            app.dialog().file().pick_files(move |paths| {
                let _ = tx.send(paths);
            });
            rx.await.ok().flatten()
        } else {
            let (tx, rx) = tokio::sync::oneshot::channel();
            app.dialog().file().pick_file(move |path| {
                let _ = tx.send(path.map(|path| vec![path]));
            });
            rx.await.ok().flatten()
        };
        // **The answer belongs to the newest ask.** A second chooser raised
        // while this panel is open supersedes the one it was opened for, and
        // the host has already cancelled that older callback; answering it
        // would be refused while the live ask went unanswered. The panel is
        // the person's single chooser, so its answer follows the live id.
        let live = self.live_file.load(std::sync::atomic::Ordering::Acquire);
        let Some(paths) = picked else {
            tauri_plugin_log::log::info!(
                "the picker was dismissed (event_name client_browser_file_dismissed, id {live})"
            );
            self.answer_files(live, Vec::new());
            return;
        };
        self.answer_paths(app, live, paths).await;
    }

    /// The chosen files' bytes back under the dialog's id.
    ///
    /// **Split from the picker so a look can drive this half with a real
    /// path**: the panel's own selection is a person's click and cannot be
    /// driven on this machine.
    pub(crate) async fn answer_paths(
        self: &Arc<Self>,
        app: &tauri::AppHandle,
        id: u64,
        paths: Vec<tauri_plugin_fs::FilePath>,
    ) {
        use base64::Engine as _;
        use tauri_plugin_fs::{FsExt as _, OpenOptions};

        let cap = forge_primitives::browser::MAX_UPLOAD_BYTES;
        let mut files = Vec::new();
        let mut total = 0_u64;
        for path in paths {
            #[cfg(target_os = "android")]
            let name = Self::uploaded_name(app, &path).await;
            #[cfg(not(target_os = "android"))]
            let name = local_name(&path);
            // **The size is checked before the bytes are read** when the path
            // gives one: a huge file is refused without loading it, and the
            // running total is checked the same way for every file.
            let known = match &path {
                tauri_plugin_fs::FilePath::Path(path) => {
                    std::fs::metadata(path).map(|meta| meta.len()).ok()
                }
                tauri_plugin_fs::FilePath::Url(_) => None,
            };
            if past_budget(files.len(), total, known) {
                tauri_plugin_log::log::info!(
                    "the chosen files are past the caps and the dialog is cancelled (event_name \
                     client_browser_file_over_cap, id {id}, name {name})"
                );
                self.answer_files(id, Vec::new());
                return;
            }
            let remaining = cap.saturating_sub(total);
            let mut options = OpenOptions::new();
            options.read(true);
            let bytes = match app.fs().open(path, options) {
                Ok(file) => match read_within(file, remaining) {
                    Ok(bytes) => bytes,
                    Err(why) => {
                        tauri_plugin_log::log::warn!(
                            "a chosen file could not be read (event_name \
                             client_browser_file_unreadable, {name}): {why}"
                        );
                        continue;
                    }
                },
                Err(why) => {
                    tauri_plugin_log::log::warn!(
                        "a chosen file could not be opened (event_name \
                         client_browser_file_unreadable, {name}): {why}"
                    );
                    continue;
                }
            };
            let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            if size > remaining {
                // **One byte past the budget is the answer**: the file grew
                // past the cap after its metadata was read.
                tauri_plugin_log::log::info!(
                    "the chosen files are past the caps and the dialog is cancelled (event_name \
                     client_browser_file_over_cap, id {id}, name {name})"
                );
                self.answer_files(id, Vec::new());
                return;
            }
            total = total.saturating_add(size);
            let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
            files.push(json!({ "name": name, "data": data }));
        }
        tauri_plugin_log::log::info!(
            "the file chooser is answered (event_name client_browser_file_answered, id {id}, \
             files {})",
            files.len()
        );
        self.answer_files(id, files);
    }

    /// The name the page must see for a chosen file.
    ///
    /// **A path keeps its basename; a URI asks Android for the document's own
    /// name**, because a content URI carries an opaque id rather than a file
    /// name - the page used to see `0-file` where the person chose a resume.
    ///
    /// **Android only, and async only there**: every other target takes the
    /// basename and has nothing to wait on.
    #[cfg(target_os = "android")]
    async fn uploaded_name(app: &tauri::AppHandle, path: &tauri_plugin_fs::FilePath) -> String {
        if let tauri_plugin_fs::FilePath::Url(url) = path
            && let Some(name) = android_uri_name(app, url.as_str()).await
        {
            return name;
        }
        local_name(path)
    }

    /// The chosen files, back to the server under the dialog's id.
    fn answer_files(&self, id: u64, files: Vec<Value>) {
        if let Some(socket) = self.socket() {
            socket.browser_file_answer(id, Value::Array(files));
        }
    }

    /// One input event from the controlling viewer. **The sequence is
    /// minted here**, so the overlay's gestures and the page's are one
    /// ordered stream on the wire whatever sent them.
    pub fn browser_input(&self, event: forge_primitives::browser::BrowserInputEvent) {
        let seq = self.input_seq.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some(socket) = self.socket() {
            // **A gesture with no socket never leaves**, so it is not marked:
            // a mark with no frame after it would read as a page that never
            // drew what was never sent.
            self.mark_browser_input(&event);
            socket.browser_input(seq, event);
        }
    }

    /// **A gesture's mark, and the frame it will wait on** (#2645): the round
    /// trip is read from here to the first frame drawn for its tab.
    fn mark_browser_input(&self, event: &forge_primitives::browser::BrowserInputEvent) {
        // **The desktop overlay is the only shell that draws the picture**:
        // everywhere else the page paints its own canvas and marks there, so
        // a shell mark beside it would write every gesture twice.
        if !cfg!(target_os = "macos") {
            return;
        }
        let Some(name) = gesture_mark(event) else { return };
        let Some(app) = self.app.as_ref() else { return };
        let (tab, profile) = {
            let mut state = self.lock();
            // **A closed connection drops the gesture**, so a mark written
            // for it would pair with no frame at all.
            if state.status != "open" {
                return;
            }
            let Some(tab) = state.attach.as_ref().and_then(|attach| attach.tab) else { return };
            state.awaiting_paint = Some(tab);
            (tab, state.view_profile.clone())
        };
        perf::note_browser_input(app, name, profile.as_deref(), tab);
    }

    /// **The frame that answers a gesture is the first drawn for its tab**
    /// (#2645). The overlay draws what the socket hands it, so the sink is
    /// where the desktop's end of the round trip is marked; the page marks
    /// its own canvas after the draw.
    fn browser_painted(&self, bytes: &[u8]) {
        // The same platform rule as the input mark: one writer per client.
        if !cfg!(target_os = "macos") {
            return;
        }
        let Some(frame) = crate::browser::split_frame(bytes) else { return };
        let Some(app) = self.app.as_ref() else { return };
        let (owed, profile) = {
            let mut state = self.lock();
            (perf::paint_owed(&mut state.awaiting_paint, frame.tab), state.view_profile.clone())
        };
        if owed {
            perf::note_browser_paint(app, profile.as_deref(), frame.tab, frame.seq);
        }
    }

    /// One relayed browser frame from the socket: the viewer (or the page's
    /// canvas) sees it only while the attach it belongs to is current.
    fn relay_browser_frame(&self, bytes: &[u8]) {
        if !self.accepts_browser_frame(bytes) {
            return;
        }
        #[cfg(test)]
        self.frames_passed.fetch_add(1, Ordering::Relaxed);
        if let Some(app) = &self.app {
            crate::browser::frame(app, bytes);
        }
        self.browser_painted(bytes);
    }

    /// Whether a relayed frame belongs to the attach this bridge is running
    /// or holding. **A frame whose header cannot be read is still handed on**
    /// so the platform logs it as undecodable.
    fn accepts_browser_frame(&self, bytes: &[u8]) -> bool {
        let Some(frame) = crate::browser::split_frame(bytes) else { return true };
        self.lock().browser_frame_allowed(frame.profile, frame.tab)
    }

    /// Take the controller role, or give it back.
    pub fn browser_control(&self, take: bool) {
        if let Some(socket) = self.socket() {
            socket.browser_control(take);
        }
    }

    /// Whether this refusal is the first of its burst on the monotonic
    /// clock, so a refused pointer move is one line rather than one per
    /// frame.
    fn refusal_is_new(&self) -> bool {
        const EVERY: Duration = Duration::from_secs(1);
        let now = Instant::now();
        let mut last = self.refusal_logged.lock().unwrap_or_else(PoisonError::into_inner);
        if last.is_some_and(|last| now.duration_since(last) < EVERY) {
            return false;
        }
        *last = Some(now);
        true
    }

    /// Move through the page's history.
    pub fn browser_nav(&self, back: bool) {
        if let Some(socket) = self.socket() {
            socket.browser_nav(back);
        }
    }

    /// The controller's surface changed size: device pixels and the ratio.
    pub fn browser_resize(&self, width: u32, height: u32, scale: f64) {
        if let Some(socket) = self.socket() {
            socket.browser_resize(width, height, scale);
        }
    }

    /// The tabs of this seat's profile, for the strip's rows.
    pub async fn browser_tabs(&self, seat: Value) -> Result<Value, String> {
        let socket = self.socket().ok_or_else(|| "the socket is not open".to_owned())?;
        socket.browser_tabs(seat).await
    }

    /// Attach this connection to a seat's terminal, as a viewer; no id opens
    /// the seat's terminal, creating it when there is none.
    pub async fn terminal_view(
        &self,
        seat: Value,
        id: Option<u16>,
        cols: Option<u16>,
        rows: Option<u16>,
    ) -> Result<Value, String> {
        let socket = self.socket().ok_or_else(|| "the socket is not open".to_owned())?;
        socket.terminal_view(seat, id, cols, rows).await
    }

    /// Stop viewing the attached terminal.
    pub fn terminal_detach(&self) {
        if let Some(socket) = self.socket() {
            socket.terminal_detach();
        }
    }

    /// The attached surface changed size, in columns and rows.
    pub fn terminal_resize(&self, seat: Value, id: u16, cols: u16, rows: u16) {
        if let Some(socket) = self.socket() {
            socket.terminal_resize(seat, id, cols, rows);
        }
    }

    /// Stop or resume the byte stream.
    pub fn terminal_pause(&self, paused: bool) {
        if let Some(socket) = self.socket() {
            socket.terminal_pause(paused);
        }
    }

    /// Take the person's control of the attached terminal, or give it back.
    pub fn terminal_control(&self, seat: Value, id: u16, take: bool) {
        if let Some(socket) = self.socket() {
            socket.terminal_control(seat, id, take);
        }
    }

    /// One client input frame: the keystrokes, as bytes.
    pub fn terminal_input(&self, id: u16, bytes: Vec<u8>) {
        if let Some(socket) = self.socket() {
            socket.terminal_input(id, bytes);
        }
    }

    /// Dial the server, replacing any connection this bridge had. Whatever
    /// the page already watches is re-asked on the new socket, so a
    /// reconnect from the connect screen lands the subscriptions it had.
    ///
    /// **Answers this connection's own id**, which the page hands back to
    /// [`Bridge::close`]: the page dials an address before it gives the
    /// connection it replaced back, so a close must name the connection it
    /// opened rather than "whatever the bridge holds".
    pub fn connect(self: &Arc<Self>, url: String) -> u64 {
        // **This socket's own identity.** The old socket is closed below, but
        // its task can still deliver a queued event after the swap; the id is
        // what keeps a stale `Status::Open` from bumping the page's
        // generation or writing to the fresh connection's state.
        let socket_id = mint_socket_id();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let frames: crate::socket::FrameSink = {
            let bridge = Arc::clone(self);
            // The socket routes kind 1 here and kind 4 to the terminal sink,
            // so a chunk is never a malformed browser frame.
            Arc::new(move |bytes: &[u8]| bridge.relay_browser_frame(bytes))
        };
        let sound: crate::socket::AudioSink = match &self.app {
            Some(app) => {
                let app = app.clone();
                Arc::new(move |bytes: &[u8]| crate::browser::audio(&app, bytes))
            }
            None => Arc::new(|_: &[u8]| {}),
        };
        let terminal: crate::socket::TerminalSink = match &self.app {
            Some(app) => {
                let app = app.clone();
                Arc::new(move |bytes: &[u8]| crate::terminal::frame(&app, bytes))
            }
            None => Arc::new(|_: &[u8]| {}),
        };
        let socket = Socket::open_with_ask_counter(
            url,
            tx,
            frames,
            sound,
            terminal,
            Arc::clone(&self.next_ask),
        );
        let wanted: Vec<(Value, bool, bool, usize)> = {
            let mut state = self.lock();
            // **The event fence moves first, under the state guard.** Every
            // event the old connection queued was tagged with the old epoch
            // and the pump will drop it; an old socket's arm racing this swap
            // either finishes before this guard (tagged old) or sees the new
            // socket_id and drops.
            self.epoch.store(socket_id, Ordering::Release);
            // **The park outlives the connection it was kept across**: a
            // page away when the socket drops is still away, so the held
            // frames are handed over before the ring is emptied rather than
            // discarded for a fresh start. Emitting into a parked page's
            // queue is bounded by the ring's own cap. The hand-over is
            // emitted unfenced (`emit_parked`), so a later connect that moves
            // the fence cannot drop frames already queued here.
            while let Some((message, _)) = state.parked.pop_front() {
                self.emit_parked(message);
            }
            state.parked_bytes = 0;
            // **The old socket ends with the swap**, and its id goes with it:
            // a watcher left retrying behind the new connection is a second
            // socket writing into one bridge.
            if let Some(previous) = state.socket.take() {
                previous.close();
            }
            state.socket = Some(socket.clone());
            state.socket_id = socket_id;
            state.status = "connecting";
            state.greeting = None;
            state.last_beat = Some(Instant::now());
            state.suppressed = 0;
            // A new page instance has no stream state to re-anchor.
            state.stream_gap = false;
            state.withheld_snapshots.clear();
            state.catch_up_failed.clear();
            // A new socket's reads are the page's own, so the beat starts
            // over with it.
            state.catch_up_reads.clear();
            // The wire asks died with the connection that carried them; the
            // new socket's own writes mint fresh ids and report them.
            state.asks.clear();
            state.known.clear();
            state.retired.clear();
            // **An attach in flight on the replaced socket is void**: its
            // completion is pinned to the old socket id, and the fresh
            // connection's open re-attaches whatever landed here.
            state.attach_in_flight = None;
            state.attach_expect_tab = None;
            state.viewer_pair = None;
            // The viewer keeps its old pair and token across the reconnect, so
            // `viewer_pair_generation` stays: a stale failure before the
            // re-attach's push pins its lower there rather than at the freshly
            // claimed generation.
            let mut wanted = Vec::with_capacity(state.order.len());
            let mut spent = Vec::new();
            // The order is copied out so each watch can be spent or marked
            // carried: `&state.order` and `state.held.get_mut` are one borrow
            // apart.
            let order = state.order.clone();
            for key in &order {
                if let Some(watch) = state.held.get_mut(key) {
                    // **A page instance ends the readers it asked.** Every
                    // watch a wire has carried belongs to the page that asked
                    // it, and this connect is a fresh page: `client_connect`
                    // runs once per page instance (the page's
                    // `RustConnection::begin`), so the readers it holds are
                    // the instance that is gone. The new page subscribes what
                    // it draws from its own mounts; re-asking the old readers
                    // beside them pays a second whole encode per subject -
                    // the reconnect's duplicate read. The watch and the record
                    // it folded go with the page that held them.
                    if !watch.pending {
                        spent.push(key.clone());
                        continue;
                    }
                    // **A watch no socket has ever carried is the exception.**
                    // The page has no record of a subscription it never got,
                    // and nothing else will ask again, so it goes out with the
                    // subjects a reconnect already re-asks (#3002).
                    watch.pending = false;
                    wanted.push((watch.what.clone(), watch.answering, watch.review, watch.readers));
                }
            }
            // The last reader of a spent watch has gone, so its record and
            // the park's marks go with it, exactly as an unsubscribe's last
            // reader does.
            for key in spent {
                state.held.remove(&key);
                state.order.retain(|held| *held != key);
                state.records.release(&key);
                state.behind.remove(&key);
                state.catch_up_reads.remove(&key);
                state.withheld_snapshots.remove(&key);
            }
            wanted
        };
        for (what, answering, review, readers) in wanted {
            // Once per OPEN subscription: the server counts, and the new
            // socket starts at zero - a subject two page readers hold has to
            // be asked for twice, or the first unsubscribe silences it.
            for _ in 0..readers {
                socket.subscribe(what.clone(), answering, review);
            }
        }
        self.emit(ClientEvent::Connection);
        let bridge = Arc::clone(self);
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                bridge.socket_event(socket_id, event);
            }
        });
        socket_id
    }

    /// Whether `instance` names the live connection, the caller holding the
    /// lock.
    ///
    /// **Every page ask is stamped with the id its `client_connect`
    /// answered**, and only the live instance's asks count. A page instance
    /// that a later connect replaced can still have an invoke in flight
    /// behind its successor's, and counting that ask would raise a reader
    /// nobody will ever give back. [`Bridge::connect`] spends the readers a
    /// replaced page left; the `*_if` methods below are what keep a late ask
    /// from adding one back.
    fn live(state: &State, instance: u64) -> bool {
        state.socket.is_some() && state.socket_id == instance
    }

    /// Whether `instance` names the connection this bridge holds now.
    pub fn accepts(&self, instance: u64) -> bool {
        Self::live(&self.lock(), instance)
    }

    /// Watch one subject for a stamped page ask, or drop it.
    ///
    /// **The gate and the mutation are one lock**, never a check followed by
    /// a separate write: a stale ask can pass an early check, the next
    /// `client_connect` can replace the socket and spend the watches, and the
    /// ask would then land on the new connection - a second whole read plus a
    /// reader the new page never gives back. Answers whether it was taken.
    pub fn subscribe_if(&self, instance: u64, what: Value, answering: bool, review: bool) -> bool {
        let mut state = self.lock();
        if !Self::live(&state, instance) {
            return false;
        }
        Self::subscribe_in(&mut state, what, answering, review);
        true
    }

    /// Watch one subject, as one page reader more. The wire frame is passed
    /// through per call - the server counts subscriptions, so two readers are
    /// two frames and the record's lifetime is this side's own count.
    pub fn subscribe(&self, what: Value, answering: bool, review: bool) {
        let mut state = self.lock();
        Self::subscribe_in(&mut state, what, answering, review);
    }

    fn subscribe_in(state: &mut State, what: Value, answering: bool, review: bool) {
        let key = records::subject_key(&what);
        if key.is_empty() {
            return;
        }
        // **A subscribe with no socket has nowhere to go**, and the next
        // connect is the only thing that will carry it: the watch says so, so
        // that a seat is not skipped by the rule that leaves seats to the page
        // after a socket change.
        let carried = state.socket.is_some();
        if let Some(watch) = state.held.get_mut(&key) {
            watch.readers += 1;
            watch.answering |= answering;
            watch.review = review;
            watch.pending |= !carried;
        } else {
            state.order.push(key.clone());
            state.held.insert(
                key.clone(),
                Watch {
                    what: what.clone(),
                    readers: 1,
                    answering,
                    review,
                    replace_owed: None,
                    pending: !carried,
                },
            );
        }
        if let Some(socket) = state.socket.clone() {
            let ask = socket.subscribe_with_origin(what, answering, review, AskOrigin::Page);
            record_ask(state, ask, &key, AskOrigin::Page);
        }
    }

    /// Give one reader's subscription back for a stamped page ask, or drop
    /// it. The gate and the mutation are one lock, as on
    /// [`Bridge::subscribe_if`].
    pub fn unsubscribe_if(&self, instance: u64, what: &Value) -> bool {
        let mut state = self.lock();
        if !Self::live(&state, instance) {
            return false;
        }
        Self::unsubscribe_in(&mut state, what);
        true
    }

    /// Give one reader's subscription back. The record goes when the last
    /// page reader does, the way the page's own store does on leave.
    pub fn unsubscribe(&self, what: &Value) {
        let mut state = self.lock();
        Self::unsubscribe_in(&mut state, what);
    }

    fn unsubscribe_in(state: &mut State, what: &Value) {
        let key = records::subject_key(what);
        let last = match state.held.get_mut(&key) {
            Some(watch) => {
                watch.readers = watch.readers.saturating_sub(1);
                watch.readers == 0
            }
            // Nothing was held: the frame still goes, because the wire is the
            // server's count and this side does not own it.
            None => false,
        };
        if last {
            state.held.remove(&key);
            state.order.retain(|held| *held != key);
            state.records.release(&key);
            // The marks were about the record that just went; a later
            // subscribe answers a whole one of its own.
            state.behind.remove(&key);
            state.catch_up_failed.remove(&key);
            state.catch_up_reads.remove(&key);
            state.withheld_snapshots.remove(&key);
        }
        if let Some(socket) = &state.socket {
            socket.unsubscribe(what.clone());
        }
    }

    /// Say which seat the page has on screen, `None` for none.
    ///
    /// **A state assertion, not an event**: the page re-sends it on every
    /// reconnect, and the server spends a seat's marks on it and never on a
    /// subscription.
    pub fn showing(&self, seat: Option<Value>) {
        let mut state = self.lock();
        state.shown = seat.as_ref().and_then(|held| serde_json::from_value(held.clone()).ok());
        // **A seat drawn after a park is handed what it missed right here.**
        // The reconcile skipped it while nobody was drawing it, and the copy
        // this half folded since is the answer (#2944) - so a switch never
        // waits on a server encode and never folds a seat that is not drawn.
        if let Some(slot) = &state.shown {
            let key = records::slot_key(slot);
            if state.behind.contains(&key) {
                self.catch_up(&mut state, &key);
            }
        }
        if let Some(socket) = &state.socket {
            socket.showing(seat);
        }
        drop(state);
        // **Looking away is what lets a glanced-at ask be announced**, and a
        // seat switch is exactly that - so the held roster is read again
        // rather than waiting for the page's next read, which a parked page
        // never makes.
        let notices = self.asks_moved();
        self.raise(notices);
        let waits = self.waits_moved();
        self.raise_waits(waits);
    }

    /// **A connection claims the enrolment it holds**, so a rotated refresh
    /// token reaches it and no other. **The page re-sends the claim on every
    /// reconnect**: the shell's socket drops one taken while the link is
    /// down, so the statement is the page's to repeat. A refused claim is
    /// silence.
    pub fn vault_enrolment_claim(&self, enrolment: String, purpose: String) {
        if let Some(socket) = &self.lock().socket {
            socket.claim_vault_enrolment(enrolment, purpose);
        }
    }

    /// The seat the page has on screen, as the last `showing` said.
    pub fn shown(&self) -> Option<SessionSlot> {
        self.lock().shown.clone()
    }

    /// Ask again for a subject the page still holds for a stamped page ask,
    /// or drop it. The gate and the mutation are one lock, as on
    /// [`Bridge::subscribe_if`].
    pub fn relist_if(&self, instance: u64, what: Value, answering: bool, review: bool) -> bool {
        let mut state = self.lock();
        if !Self::live(&state, instance) {
            return false;
        }
        Self::relist_in(&mut state, what, answering, review);
        true
    }

    /// Ask again for a subject the page still holds, **without counting a
    /// reader**: the record and the page's store both survived the drop, and
    /// only the server's subscription went with the socket.
    pub fn relist(&self, what: Value, answering: bool, review: bool) {
        let mut state = self.lock();
        Self::relist_in(&mut state, what, answering, review);
    }

    fn relist_in(state: &mut State, what: Value, answering: bool, review: bool) {
        let key = records::subject_key(&what);
        if key.is_empty() {
            return;
        }
        // **A relist is an accepted ask, not a bare frame.** The page's
        // recovery for a watch the shell never took is a relist (#3002), and a
        // subscription made only on the wire - or nowhere, with no socket -
        // would never be re-asked by [`Bridge::connect`] and would lose its
        // declaration to `refresh`'s fallback. So an absent watch is created
        // here as `subscribe` creates it: one reader, marked `pending` when no
        // socket can carry it yet.
        let carried = state.socket.is_some();
        // **The declaration is the held one, with this ask's own review
        // scope**: the role only rises while the connection lives, and the
        // review read follows the page that last held the seat.
        let held_answering = state.held.get(&key).is_some_and(|watch| watch.answering);
        if let Some(watch) = state.held.get_mut(&key) {
            watch.review = review;
            watch.answering |= answering;
            watch.pending |= !carried;
        } else {
            state.order.push(key.clone());
            state.held.insert(
                key.clone(),
                Watch {
                    what: what.clone(),
                    readers: 1,
                    answering,
                    review,
                    replace_owed: None,
                    pending: !carried,
                },
            );
        }
        if let Some(socket) = state.socket.clone() {
            let ask = socket.relist(what, held_answering || answering, review);
            record_ask(state, ask, &key, AskOrigin::Page);
        }
    }

    /// Change a subject's held declaration for a stamped page ask, or drop
    /// it. The gate and the mutation are one lock, as on
    /// [`Bridge::subscribe_if`].
    ///
    /// **`None` is the ask a page makes before its dial answers.** It names
    /// no instance and is taken as stated: the shell has no page to protect
    /// from.
    pub fn declare_if(&self, instance: Option<u64>, what: Value, review: bool) -> bool {
        let mut state = self.lock();
        if let Some(instance) = instance
            && !Self::live(&state, instance)
        {
            return false;
        }
        Self::declare_in(&mut state, what, review);
        true
    }

    /// Change a subject's held declaration without asking the server for
    /// anything: the scope a page holds, said so a later reconnect does not
    /// re-ask it as a review read nobody wanted.
    pub fn declare(&self, what: Value, review: bool) {
        let mut state = self.lock();
        Self::declare_in(&mut state, what, review);
    }

    fn declare_in(state: &mut State, what: Value, review: bool) {
        let key = records::subject_key(&what);
        if let Some(watch) = state.held.get_mut(&key) {
            watch.review = review;
        }
        if let Some(socket) = &state.socket {
            socket.declare(what, review);
        }
    }

    /// Give a subject back entirely for a stamped page ask, or drop it: a
    /// release removes the watch and record outright, so a replaced page's
    /// in-flight release must not take the live page's subscription with it.
    /// The gate and the mutation are one lock, as on
    /// [`Bridge::subscribe_if`].
    pub fn release_if(&self, instance: u64, what: &Value) -> bool {
        let mut state = self.lock();
        if !Self::live(&state, instance) {
            return false;
        }
        Self::release_in(&mut state, what);
        true
    }

    /// Give a subject back entirely: every page reader's subscription and
    /// the server's entries for it.
    ///
    /// **The count released is the server's, not the page's.** After a
    /// resume the bridge may hold two readers where the wire holds one, so
    /// one unsubscribe call per reader would send a frame the server has
    /// nothing for and leave the one it does hold standing; the socket's own
    /// count is what caps the sends.
    pub fn release(&self, what: &Value) {
        let mut state = self.lock();
        Self::release_in(&mut state, what);
    }

    fn release_in(state: &mut State, what: &Value) {
        let key = records::subject_key(what);
        state.held.remove(&key);
        state.order.retain(|held| *held != key);
        state.records.release(&key);
        state.behind.remove(&key);
        state.catch_up_failed.remove(&key);
        state.catch_up_reads.remove(&key);
        state.withheld_snapshots.remove(&key);
        // **The socket gives back the wire's count.** A relist raises it
        // above this side's readers, so looping the readers would leave a
        // subscription and its work-watch hold standing.
        if let Some(socket) = &state.socket {
            socket.release(what.clone());
        }
    }

    /// Ask again for a subject for a stamped page ask, or drop it. The gate
    /// and the mutation are one lock, as on [`Bridge::subscribe_if`].
    ///
    /// **`None` is the ask a page makes before its dial answers** (a bound
    /// retry on a store still loading), which has no instance to name; it is
    /// taken as stated.
    ///
    /// Answers the cause in [`RefreshOutcome`] so the caller can log the drop
    /// as itself; the page's bool is [`RefreshOutcome::Sent`] alone (see
    /// [`RefreshOutcome::sent`]).
    pub fn refresh_if(
        &self,
        instance: Option<u64>,
        what: &Value,
        review: Option<bool>,
    ) -> RefreshOutcome {
        let mut state = self.lock();
        if let Some(instance) = instance
            && !Self::live(&state, instance)
        {
            return RefreshOutcome::StaleInstance;
        }
        Self::refresh_in(&mut state, what, review)
    }

    /// Ask again for a subject the page already holds: the core answers with
    /// a snapshot, which replaces the record whole. **The declaration is the
    /// held one**: a refresh with flags of its own would escalate a seat
    /// watched without them, and the core parks turns on whatever answered.
    ///
    /// Answers the cause in [`RefreshOutcome`]: [`RefreshOutcome::Sent`] when
    /// the ask went on the wire, [`RefreshOutcome::EmptyKey`] for an
    /// unkeyable subject, and [`RefreshOutcome::NoSocket`] with no socket to
    /// carry it.
    pub fn refresh(&self, what: &Value, review: Option<bool>) -> RefreshOutcome {
        let mut state = self.lock();
        Self::refresh_in(&mut state, what, review)
    }

    /// Ask again for `what` under a state guard the caller already holds,
    /// only while `socket_id` is still the live connection. A patch gap's
    /// repair read must not mint an ask on a fresh connection the frame
    /// never arrived on. Answers whether an ask went: only
    /// [`RefreshOutcome::Sent`] is true.
    fn refresh_if_socket(
        state: &mut State,
        socket_id: u64,
        what: &Value,
        review: Option<bool>,
    ) -> bool {
        if state.socket_id != socket_id {
            return false;
        }
        Self::refresh_in(state, what, review).sent()
    }

    fn refresh_in(state: &mut State, what: &Value, review: Option<bool>) -> RefreshOutcome {
        let key = records::subject_key(what);
        // **A malformed subject must not mint a wire ask**: the socket drops
        // its frame, so an ask recorded here would never be answered, and
        // the map would grow for a subscription nothing holds. Answering
        // [`RefreshOutcome::EmptyKey`] lets the caller log the dropped
        // subject with its instance and stop the page re-arming its read
        // bound on it.
        if key.is_empty() {
            return RefreshOutcome::EmptyKey;
        }
        // **A refresh that states no scope keeps the held one.** The page's
        // own re-ask says which read it wants; a bound's retry for a store
        // still loading says nothing, and turning it into an ordinary record
        // would undo the review read it is retrying.
        if let Some(review) = review
            && let Some(watch) = state.held.get_mut(&key)
        {
            watch.review = review;
        }
        let (answering, held_review) = state
            .held
            .get(&key)
            .map_or((false, review.unwrap_or(false)), |watch| (watch.answering, watch.review));
        let Some(socket) = state.socket.clone() else { return RefreshOutcome::NoSocket };
        let ask = records::refresh(&socket, what, answering, held_review, AskOrigin::Page);
        record_ask(state, ask, &key, AskOrigin::Page);
        RefreshOutcome::Sent
    }

    /// Probe the link now, on the page's return from the background.
    ///
    /// **The page's timers slept with it, and so did the socket's beat** -
    /// this is what asks the question again at the moment the answer
    /// matters, rather than up to a quiet spell later.
    pub fn probe(&self) {
        if let Some(socket) = &self.lock().socket {
            socket.ping();
        }
    }

    /// The home roster moved: the asks it holds for a seat the person is not
    /// looking at.
    ///
    /// **The rule is the page's** (`crate::asks`): a seat is on screen when
    /// it is the shown seat and the window has focus. Runs over the held
    /// home read, so a parked page's asking costs nothing. The caller raises
    /// what this answers, which is what lets a test see the trigger fire.
    fn asks_moved(&self) -> Vec<(SessionSlot, crate::notify::AskKind)> {
        let focused = self.looking();
        let mut state = self.lock();
        let State { records, announced, shown, .. } = &mut *state;
        records
            .read("home")
            .and_then(Result::ok)
            .map(|data| announced.rising(data, shown.as_ref(), focused))
            .unwrap_or_default()
    }

    /// The decision waits the held home read raises, over the same roster.
    ///
    /// **The rule is the page's** (`crate::asks`), as the asks' is, and it
    /// reads the fleet rows the same snapshot carries.
    fn waits_moved(&self) -> Vec<crate::notify::WaitNotice> {
        let mut state = self.lock();
        let State { records, announced, .. } = &mut *state;
        records
            .read("home")
            .and_then(Result::ok)
            .map(|data| announced.waits_rising(data))
            .unwrap_or_default()
    }

    /// Raise one roster read's notices where this bridge has a delivery.
    fn raise(&self, notices: Vec<(SessionSlot, crate::notify::AskKind)>) {
        let Some(alerts) = self.alerts.as_ref() else { return };
        for (seat, kind) in notices {
            alerts.raise(&seat, kind);
        }
    }

    /// Raise one roster read's decision waits where this bridge has a
    /// delivery.
    fn raise_waits(&self, notices: Vec<crate::notify::WaitNotice>) {
        let Some(alerts) = self.alerts.as_ref() else { return };
        for notice in notices {
            alerts.raise_wait(&notice);
        }
    }

    /// **Whether the person is looking at the app**, which the rule's
    /// exemption turns on: the last focus or life-cycle event's own answer.
    fn looking(&self) -> bool {
        self.attention.load(Ordering::Relaxed)
    }

    /// Re-evaluate the held roster, for a focus or life-cycle change, and ask
    /// a held permission prompt now that the person may be back.
    ///
    /// **An ask on the shown seat is silent while it is looked at**, so the
    /// moment the person looks away is a moment that must be read - and no
    /// frame arrives for it.
    pub fn review_asks(&self, looking: bool) {
        self.attention.store(looking, Ordering::Relaxed);
        let notices = self.asks_moved();
        self.raise(notices);
        let waits = self.waits_moved();
        self.raise_waits(waits);
        if let Some(app) = self.app.as_ref() {
            crate::notify::review(app);
        }
    }

    /// What the page reads at the start and on every `Connection` notice.
    pub fn state(&self) -> Value {
        let state = self.lock();
        json!({
            "status": state.status,
            "generation": state.generation,
            // **The socket task itself**, which a status cannot name: a task
            // reconnects in place and keeps its string subjects (the seats
            // go with the socket), while a `client_connect` replaces the task
            // and re-asks only the subjects it owns. The page keys its own
            // seat wants on this, so a replaced socket is told apart from a
            // retried one (#3002).
            "connection": state.socket_id,
            "greeting": state.greeting,
        })
    }

    /// Older turns of a conversation. False means no socket is open and no
    /// page is coming; the answer lands in the record's own conversation.
    pub fn more(&self, conversation: &Value, before: Option<String>, turns: u64) -> bool {
        let state = self.lock();
        if state.status != "open" {
            return false;
        }
        if let Some(socket) = &state.socket {
            socket.more(conversation.clone(), before, turns);
        }
        true
    }

    /// One frame of the desktop's own capture, on its way to the page.
    ///
    /// The frames go the other way from [`Bridge::frame`]: the microphone in
    /// this half produces them, and the page streams them down the take's
    /// socket - one take path for both capture legs.
    pub fn mic_frame(&self, bytes: Vec<u8>) {
        self.emit(ClientEvent::Mic(bytes));
    }

    /// One dictation frame. False means the socket is not open, and the take
    /// holding that frame keeps it rather than losing it.
    pub fn frame(&self, bytes: Vec<u8>) -> bool {
        let state = self.lock();
        if state.status != "open" {
            return false;
        }
        if let Some(socket) = &state.socket {
            socket.send_binary(bytes);
        }
        true
    }

    /// One repair ask: the frames a seat's stream emitted between two numbers.
    /// False means no socket is open and no answer is coming; the answer lands
    /// on the page's own `onMessage`, and costs nothing if it never comes.
    pub fn seat_range(&self, slot: &Value, epoch: Option<String>, from: u64, to: u64) -> bool {
        let state = self.lock();
        if state.status != "open" {
            return false;
        }
        if let Some(socket) = &state.socket {
            socket.seat_range(slot.clone(), epoch, from, to);
        }
        true
    }

    /// One commit's own diff. False means no socket is open and no answer is
    /// coming; the answer lands on the page's own `onMessage`.
    pub fn commit_diff(&self, session: &Value, sha: &str) -> bool {
        let state = self.lock();
        if state.status != "open" {
            return false;
        }
        if let Some(socket) = &state.socket {
            socket.commit_diff(session.clone(), sha.to_owned());
        }
        true
    }

    /// One file's whole content at a revision, for the review page's
    /// between-hunk expansion. False means no socket is open and no answer
    /// is coming; the answer lands on the page's own `onMessage`.
    pub fn file_content(&self, session: &Value, path: String, sha: Option<String>) -> bool {
        let state = self.lock();
        if state.status != "open" {
            return false;
        }
        if let Some(socket) = &state.socket {
            socket.file_content(session.clone(), path, sha);
        }
        true
    }

    /// One document read for a viewer's route. False means no socket is
    /// open and no answer is coming; the answer lands in the page's own
    /// frame stream, where the route reads it.
    pub fn read_document(&self, session: &Value, path: String, reviewable: bool) -> bool {
        let state = self.lock();
        if state.status != "open" {
            return false;
        }
        if let Some(socket) = &state.socket {
            socket.read_document(session.clone(), path, reviewable);
        }
        true
    }

    /// Send one core command. `reply` is the shim's own decision (the four
    /// commands that answer through a reply); Err means it was not sent.
    pub async fn dispatch(&self, command: Value, reply: bool) -> Result<Option<Value>, String> {
        let socket =
            self.lock().socket.clone().ok_or_else(|| "the socket is not open".to_owned())?;
        socket.dispatch(command, reply).await
    }

    /// The page's beat, and where a parked spell is answered. One heartbeat
    /// older than `FRESH_MS` past its predecessor means the page did not run
    /// for that long - **whatever was counted**. A spell with no frames at
    /// all still needs its reconcile (the webview may have dropped clauses
    /// this side cannot see), and a copy of the records is cheap.
    ///
    /// **`visible` is the page's own reading of whether it is drawing, and a
    /// hidden page is not answered with the spell's catch-up.** A hidden
    /// window's main-thread timers throttle to about one beat a minute, so
    /// every beat arrives past `FRESH_MS` and reads as a spell: the reconcile
    /// then handed the drawn seat its whole record - 23 MB on a long
    /// conversation - to a page nobody was drawing, once per throttled beat
    /// (2026-11-27, 21:21, measured by system-monitor). A hidden beat does
    /// not refresh the pulse either, so the page stays parked: frames are
    /// counted and held, and the beat that finds it visible again is the one
    /// reconciled.
    ///
    /// **A visible beat that finds a stream gap opens with the resume
    /// anchors.** When a numbered seat frame, a `seat_frames` answer, or a
    /// withheld held-seat snapshot crossed the park since the last fresh beat
    /// (`State::stream_gap`), the beat spends the flag and emits
    /// `seat_anchors` under the same bridge lock, before reconcile, and
    /// forces reconcile even when the pulse is fresh and nothing was counted -
    /// a reconnect while hidden stamps the pulse, so a quick return can
    /// otherwise arrive before the spell is detected.
    ///
    /// **A return is answered from what this half already holds, never by a
    /// whole read** - but for a conversation over [`CATCH_UP_BOUND_BYTES`],
    /// which is read once, bounded, rather than handed over whole. A page
    /// coming back asks the link one question - the probe
    /// (`connect/resync.ts`) - and otherwise reads nothing: one socket
    /// connection multiplexes every subscription as a stream, so the deltas
    /// kept flowing while the page was away, the ring holds back what the
    /// park held, and the drawn seat's catch-up is the record this half
    /// folded. The home and the board are never re-encoded here (rule 32).
    ///
    /// **A wake is the other return.** A hide shorter than `RETURN_HIDE_MS`
    /// sends no return probe, and a page that keeps drawing keeps its pulse
    /// fresh, so no spell would ever answer it either. The first visible beat
    /// after a hidden one is therefore answered here when the hide counted a
    /// frame: the ring goes back, and the shown seat is caught up, because
    /// the chat frames among those counted ones are dropped (the record
    /// rebuilds them) and nothing else would rebuild them.
    ///
    /// `None` is a page older than the flag: it reads as visible, exactly as
    /// an explicit `true` does.
    pub fn heartbeat(&self, visible: Option<bool>) {
        let visible = visible.unwrap_or(true);
        let (spell, owed) = {
            let mut state = self.lock();
            let idle =
                state.last_beat.is_some_and(|at| at.elapsed() >= Duration::from_millis(FRESH_MS));
            // The page was parked at its last beat: this one is a wake, and
            // the ring may hold frames nothing else will hand back.
            let woke = visible && !state.visible;
            let suppressed = state.suppressed;
            state.visible = visible;
            let mut gap = false;
            // **Freshness is what `forward` asks to emit a frame live.** A
            // hidden page must not be fresh: it would be handed every frame
            // to fold while it draws none. `forward` reads `visible` too, so
            // a reconnect that stamps the pulse cannot make a hidden page
            // fresh either.
            if visible {
                state.last_beat = Some(Instant::now());
                state.suppressed = 0;
                if state.stream_gap {
                    state.stream_gap = false;
                    gap = true;
                    self.emit_anchors(&mut state);
                }
                // **The parked ring drains in the same critical section that
                // makes the page fresh.** Dropping the guard between the two
                // would let a socket-task frame be forwarded live ahead of the
                // older parked frames the reconcile below flushes. The frames
                // are emitted unfenced (`emit_parked`): the ring outlives the
                // connection, so a later connect's fence cannot drop them.
                while let Some((message, _)) = state.parked.pop_front() {
                    self.emit_parked(message);
                }
            }
            // **A stream gap forces the reconcile too**: a hidden reconnect
            // stamps the pulse and clears `suppressed`, so a quick return can
            // arrive before `idle` is true, and the shown seat still needs
            // its catch-up record.
            (idle, visible && (idle || (woke && suppressed > 0) || gap))
        };
        if !visible {
            // **The ring and no more.** A hidden page is not drawing, so the
            // seat's record hand-off is owed to the beat that finds it
            // visible again, not to this one; the frames the ring holds still
            // go back to a page that is running - a released seat, a dock's
            // ending, a voice frame - because no record rebuilds them.
            if spell {
                self.flush_parked();
            }
            return;
        }
        // **A wake is a return even when it is not a spell.** A hide under
        // `RETURN_HIDE_MS` sends no return probe, so nothing asks for the
        // seat the hide may have cost, and a page that keeps drawing keeps
        // its pulse fresh - the frames the park took would wait for a spell
        // that never comes. Any frame counted during the hide is answered
        // here instead.
        if owed {
            self.reconcile();
            return;
        }
        // **A refused catch-up read is retried on the next visible beat.**
        // Its answer never landed, so the page still draws the pre-park
        // conversation; nothing else asks again until the seat is left and
        // re-shown.
        self.retry_catch_up();
    }

    /// Tell the page where each held seat's folded record stands, so its
    /// ordering layers resume without asking for the frames a park withheld.
    ///
    /// One entry per held seat subject whose record has a numeric
    /// `header.seq`; `seq` is that record's `header.seq`, the next number the
    /// seat's stream owes (one past the newest folded number), and
    /// `session_id` is its `header.session_id` or `null` when the header has
    /// none. **Emitted under the bridge lock that flips the bridge fresh**, so
    /// a socket-task `forward` cannot send a numbered frame ahead of it, and
    /// before the parked ring flush and the catch-up snapshot.
    fn emit_anchors(&self, state: &mut State) {
        let mut seats = Vec::new();
        let mut anchored = Vec::new();
        let mut bumped = Vec::new();
        let mut skipped = Vec::new();
        for key in &state.order {
            let Some(watch) = state.held.get(key) else { continue };
            let Some(slot) = watch.what.get("session") else {
                skipped.push(format!("{} (no session subject)", key_name(key)));
                continue;
            };
            let record = match state.records.read(key) {
                Some(Ok(record)) => record,
                Some(Err(_)) => {
                    skipped.push(format!("{} (refused record)", key_name(key)));
                    continue;
                }
                None => {
                    skipped.push(format!("{} (no record)", key_name(key)));
                    continue;
                }
            };
            let Some(seq) =
                record.get("header").and_then(|header| header.get("seq")).and_then(Value::as_u64)
            else {
                skipped.push(format!("{} (no numeric header.seq)", key_name(key)));
                continue;
            };
            let session_id = record
                .get("header")
                .and_then(|header| header.get("session_id"))
                .cloned()
                .unwrap_or(Value::Null);
            seats.push(json!({ "slot": slot, "session_id": session_id, "seq": seq }));
            anchored.push(key_name(key));
            bumped.push(key.clone());
        }
        // **Every anchored seat starts a new run.** The page resets its run
        // on the anchor, and any shell read still in flight from before it
        // answers an older run: stale.
        for key in bumped {
            bump_run(&mut state.runs, &key);
        }
        let skipped_note = if skipped.is_empty() {
            String::new()
        } else {
            format!(", skipped {}", bounded_names(&skipped))
        };
        if seats.is_empty() {
            tauri_plugin_log::log::debug!(
                "no held seat has a folded record to anchor (event_name \
                 bridge_seat_anchors_skipped, held {}{skipped_note})",
                state.order.len()
            );
            return;
        }
        tauri_plugin_log::log::debug!(
            "the resume anchors went out (event_name bridge_seat_anchors, seats {}, anchored \
             {}{skipped_note})",
            seats.len(),
            bounded_names(&anchored)
        );
        self.emit(ClientEvent::Inbound(json!({ "kind": "seat_anchors", "seats": seats })));
    }

    /// Ask the drawn seat for its catch-up again when its read was refused.
    ///
    /// **One read per beat at most.** The mark is set by the refusal and
    /// cleared by the answer or the hand-off that replaces it, and a seat
    /// with a read in flight is left alone.
    fn retry_catch_up(&self) {
        let mut state = self.lock();
        let Some(slot) = &state.shown else { return };
        let key = records::slot_key(slot);
        if !state.catch_up_failed.contains(&key) || !state.held.contains_key(&key) {
            return;
        }
        self.catch_up(&mut state, &key);
    }

    /// Hand the page every frame the ring held, in the order it held them.
    ///
    /// **The drain and its emits share one guard**, so a live frame cannot
    /// slip between them and be overtaken by the held ones behind it. `emit`
    /// is a non-blocking send, so holding the lock across it costs nothing.
    /// Each frame crosses unfenced (`emit_parked`): the ring outlives the
    /// connection, so a connect that advances the fence cannot drop it.
    ///
    /// **A hidden page is owed this much and nothing else.** The ring holds
    /// what the park kept back, while a seat's chat frames, a held seat's
    /// snapshot and the record-folded frames of a `seat_frames` repair answer
    /// are withheld: it holds stream-only frames (a released seat, a dock's
    /// ending, a dictation's close), non-seat snapshots, patch and error
    /// frames (all of them, a seat's included - a seat's patch is folded into
    /// the record and still parked here), unsequenced updates (`voice_audio`
    /// and the like), the repair answer's unfolded frames as unnumbered
    /// updates, and non-chat numbered updates with their envelope `seq`
    /// stripped. It goes back on each hidden beat, which is the page's proof
    /// that it runs, so a read-aloud behind a hidden window plays at the
    /// beat's cadence rather than live - and the ring's cap drops the oldest
    /// on overflow, so a long hidden spell can lose its first frames. What
    /// waits for the return is the record hand-off and the resume anchors.
    fn flush_parked(&self) {
        let mut state = self.lock();
        while let Some((message, _)) = state.parked.pop_front() {
            self.emit_parked(message);
        }
        state.parked_bytes = 0;
    }

    /// The page is behind: hand it what the park would have handed it.
    ///
    /// **`flush_parked` goes first once reconcile runs**, and the frames it
    /// hands back are what the park kept back: stream-only frames (a released
    /// seat, a dock's ending, a dictation's close), non-seat snapshots, patch
    /// and error frames (all of them, a seat's included), unsequenced updates
    /// parked in the ring (`voice_audio` like any other), the repair answer's
    /// unfolded frames as unnumbered updates, and non-chat numbered updates
    /// parked with their envelope `seq` stripped - see [`Self::flush_parked`].
    /// A reconcile without them would be the drop rule 25 forbids. On a
    /// visible beat the resume anchors precede this call (see
    /// [`Self::heartbeat`]).
    ///
    /// **Then the seat the page is drawing, and no other** (#2944). A seat's
    /// record is replayed as the snapshot the core would have carried, its
    /// conversation riding the newest page its `more` with no `before` would
    /// have carried. Every held seat is marked as possibly behind either way,
    /// and the ones nobody is drawing are handed their copy when `showing`
    /// names them: replaying fifteen records at once folded 34 MB on the
    /// page's main thread while fourteen of those seats were not on screen.
    ///
    /// **A return reads nothing at all, but for one exception.** Every change
    /// to every subject this half holds arrived as a frame while the socket
    /// stayed open - the home and the board included - so the ring is the
    /// whole of what a park held back, and the drawn seat's own record is the
    /// whole of its catch-up. The exception is a conversation over
    /// [`CATCH_UP_BOUND_BYTES`]: handing that record over is the multi-MB
    /// apply the bound exists to stop, so the seat is read instead - one
    /// bounded subscribe, the deliberate trade recorded in the row this bound
    /// was cut for. Nothing else here asks the server for a subject (rule
    /// 32).
    fn reconcile(&self) {
        self.flush_parked();
        let mut state = self.lock();
        let shown = state.shown.as_ref().map(records::slot_key);
        let seats: Vec<String> = state
            .held
            .iter()
            .filter(|(_, watch)| watch.what.get("session").is_some())
            .map(|(key, _)| key.clone())
            .collect();
        for key in seats {
            state.behind.insert(key.clone());
            if Some(&key) == shown.as_ref() {
                self.catch_up(&mut state, &key);
            }
        }
    }

    /// Hand one held seat the record this half folded while the page was away.
    ///
    /// **The copy, not an ask - until the copy is the problem.** This half
    /// folds every seat's frames whether or not the page draws it, so the
    /// record is current at the moment of the switch and the catch-up costs
    /// no server encode. A conversation over [`CATCH_UP_BOUND_BYTES`] is the
    /// exception: its hand-off is the multi-MB apply the bound exists to
    /// stop, so the seat is read instead and the answer lands as the catch-up
    /// it is. Nothing is handed for a seat with no record (a refusal is not a
    /// record) - the mark stays for the next draw rather than being spent on
    /// nothing.
    fn catch_up(&self, state: &mut State, key: &str) {
        let Some(watch) = state.held.get(key) else { return };
        let what = watch.what.clone();
        let answering = watch.answering;
        let review = watch.review;
        let Some(Ok(record)) = state.records.read(key) else { return };
        // **The conversation is what the server's page caps, so it is what
        // the bound measures.** The record's other fields ride the answer
        // whole; a record over the bound for those would buy a read on every
        // return and shrink nothing.
        let conversation = conversation_bytes(record);
        // **An over-bound conversation is a read, not a hand-off.** The
        // stored fold is the shell's copy of a seat that may have streamed
        // for hours; the server's page is the same conversation capped by
        // `server.first_frame_cap_kb`, and its answer re-seeds this record.
        // The mark says the answer is the catch-up, so the page lands it
        // whether or not an ask died with the park; the read joins the
        // replacement coalescing so a REPLACES frame during it waits for this
        // answer rather than encoding the seat again. A socket that cannot
        // carry the read leaves the old hand-off in place rather than a seat
        // with nothing.
        if conversation > CATCH_UP_BOUND_BYTES && state.socket.is_some() {
            // **The page's own ask is this read.** A switch opens the seat
            // itself when the want it held went with an old socket, and that
            // ask is a whole read already on its way. The `showing` that
            // follows owes the park's catch-up, and a read of its own here is
            // the second whole encode of the same seat - measured as a
            // switch's two reads 30-150 ms apart. The answer that lands is
            // current, so the park's mark is spent with it rather than read
            // again.
            if asking(state, key, |origin| matches!(origin, AskOrigin::Page)) {
                state.behind.remove(key);
                state.catch_up_failed.remove(key);
                state.withheld_snapshots.remove(key);
                // The page's own read answers through the snapshot arm, and
                // that answer stamps the beat (see it there): no stamp here.
                return;
            }
            // **A shell read already in flight IS the catch-up.** Issuing
            // another would unsubscribe the ask already outstanding, and the
            // server's released-before-answer sentence would land where the
            // answer was owed - the answer then arrives unmarked and the
            // park's mark is never spent. The in-flight answer is the record:
            // its forwarding clears the park's mark.
            if asking(state, key, |origin| {
                matches!(origin, AskOrigin::CatchUp | AskOrigin::Replacement { .. })
            }) {
                return;
            }
            // **A return does not buy a whole read per beat** (the 39-reads-
            // in-6-minutes storm, this bound's own why). One read per seat
            // per [`CATCH_UP_READ_INTERVAL`], and none at all while the record
            // has not moved since the last one - the page's copy is current
            // and the encode would say what it already holds.
            let moved = state.records.moved(key);
            let withheld = state.withheld_snapshots.remove(key);
            let due = withheld
                || state.catch_up_reads.get(key).is_none_or(|last| {
                    moved > last.folds && last.at.elapsed() >= state.catch_up_interval
                });
            if !due {
                // **News inside the beat is deferred, not dropped.** Something
                // landed and this return is too soon to read for it; without a
                // mark nothing asks again, and the missed tail waits for the
                // seat to be left and re-shown. The retry channel re-enters on
                // each visible beat and the interval itself holds the read
                // back until it elapses, so a record that did not move still
                // costs nothing: no mark is set for it.
                if state.catch_up_reads.get(key).is_some_and(|last| moved > last.folds) {
                    state.catch_up_failed.insert(key.to_owned());
                }
                return;
            }
            // The answer stamps the beat (the snapshot arm), so a read in
            // flight and one that answered are the same to a later return.
            if let Some(socket) = state.socket.clone() {
                let ask = records::refresh(&socket, &what, answering, review, AskOrigin::CatchUp);
                record_ask(state, ask, key, AskOrigin::CatchUp);
            }
            return;
        }
        // **The record's conversation rides the snapshot, marked as the
        // catch-up it is** (#2420, #2532): the record's conversation is the
        // newest window `more` with no `before` would have carried, handle and
        // all - including the window's floor - so the page lands it as the
        // newest page whether or not its own frames have outrun it. **One
        // event, not two**: the page used to repeat the same turns as a
        // separate `page` event, which made the renderer parse and retain a
        // second copy of every message in the record. The desktop-only
        // `provenance` names the hand-off; there is no ask because the shell
        // folded the record itself.
        let snapshot = json!({
            "kind": "snapshot",
            "subject": what.clone(),
            "provenance": { "kind": "handoff" },
            "data": record,
        });
        // The catch-up snapshot's frame facts (#2513): the page's byte
        // counters read every snapshot; nothing re-parses this one, so its
        // parse is zero.
        let bytes = serde_json::to_vec(&snapshot).map_or(0, |raw| raw.len());
        state.behind.remove(key);
        state.catch_up_failed.remove(key);
        state.withheld_snapshots.remove(key);
        self.emit(ClientEvent::Inbound(snapshot));
        self.emit(ClientEvent::Framed {
            subject: what,
            bytes,
            parse_ms: 0.0,
            kind: "snapshot".to_owned(),
        });
    }

    fn socket_event(self: &Arc<Self>, socket_id: u64, event: SocketEvent) {
        // **A replaced socket's late events are not this connection's.** A
        // `Status::Open` from a watcher still retrying behind a fresh socket
        // would otherwise bump the generation the page reads and synthesize a
        // reconnect pair on a live wire.
        if self.lock().socket_id != socket_id {
            return;
        }
        match event {
            SocketEvent::Status(status) => self.status_moved(socket_id, status),
            SocketEvent::Ask { key, ask, origin } => {
                let mut state = self.lock();
                // **The gate and the mutation are one critical section**: a
                // connect that landed between the check above and this lock
                // must not let a replaced socket's event write the live
                // ledger or reach the page.
                if state.socket_id != socket_id {
                    return;
                }
                // **A range ask is reported to the page and kept out of the
                // ledger**: no snapshot ever answers it, so a record here
                // would live for the connection's life. The page's ordering
                // layers key their range-ask entries by the same id.
                if matches!(origin, AskOrigin::Range) {
                    if let Some(seat) = seat_of_key(&key) {
                        self.emit(ClientEvent::Ask { seat, ask, kind: "range" });
                    }
                    return;
                }
                let run = state.runs.get(&key).copied().unwrap_or(0);
                let folds = state.records.moved(&key);
                let page = matches!(origin, AskOrigin::Page);
                // **An ask the bridge recorded at issue is already in the
                // ledger**; only a write it did not issue (a reconnect
                // re-ask, or a subscribe made with no socket) is added here.
                if state.known.insert(ask) {
                    if state.retired.contains(&ask) {
                        // **A duplicate Ask event for an ask whose answer or
                        // refusal already landed** is dropped rather than
                        // re-adding a ledger entry nothing will answer or a
                        // page mark that would block the next serve.
                        state.known.remove(&ask);
                        return;
                    }
                    state.asks.insert(ask, WireAsk { key: key.clone(), origin, run, folds });
                }
                // **Only a page-origin seat ask is a page mark.** The shell's
                // own reads are stamped by provenance, not by a page mark.
                if page && let Some(seat) = seat_of_key(&key) {
                    self.emit(ClientEvent::Ask { seat, ask, kind: "subscribe" });
                }
            }
            SocketEvent::Message { value, bytes, parse_ms } => {
                self.message(socket_id, value, bytes, parse_ms);
            }
            SocketEvent::Written { key, declared, waited_ms } => {
                let state = self.lock();
                if state.socket_id != socket_id {
                    return;
                }
                self.emit(ClientEvent::Written { key, declared, waited_ms });
            }
            SocketEvent::Refused { key, why, ask } => {
                let mut state = self.lock();
                // **The gate and the mutation are one critical section**: a
                // refused ask is only taken off the live ledger and answered
                // while the socket that reported it is still the current one.
                if state.socket_id != socket_id {
                    return;
                }
                // **The ask record names the read this answer belongs to.**
                // The socket always names its ask - the error's echoed id, or
                // the oldest written ask still waiting when a `client_message`
                // carried none - so the ledger lookup is by that id alone.
                // **The ask leaves both maps with its refusal**, and its id
                // is retired so a duplicate Ask event cannot re-add it.
                state.known.remove(&ask);
                let wire = state.asks.remove(&ask);
                retire_ask(&mut state.retired, ask);
                let origin = wire.as_ref().map(|wire| wire.origin.clone());
                // **The released-before-answer sentence is socket
                // bookkeeping, never the seat's refusal.** A refresh's own
                // unsubscribe releases the ask it was waiting on, and the
                // server answers that released ask with this sentence. It
                // says nothing about the seat and touches no other ask: a
                // pending replacement stays owed, and a page ask's mark is
                // told only about its own ask.
                if why == RELEASED_BEFORE_ANSWER {
                    let mut lost = None;
                    match origin {
                        Some(AskOrigin::Page) => {
                            if let Some(seat) = seat_of_key(&key) {
                                lost = Some((seat, ask));
                            }
                        }
                        Some(AskOrigin::CatchUp) => {
                            // **The catch-up read went with the release**, so
                            // the answer is not coming: the beat re-asks, and
                            // the read stamp goes with the dead read.
                            if state.held.contains_key(&key) {
                                state.catch_up_failed.insert(key.clone());
                                state.catch_up_reads.remove(&key);
                            }
                            drop(state);
                            tauri_plugin_log::log::debug!(
                                "a catch-up read was released and is retried (event_name \
                                 client_refusal_released, {}): {why}",
                                key_name(&key)
                            );
                            return;
                        }
                        Some(AskOrigin::Replacement { .. }) => {
                            drop(state);
                            tauri_plugin_log::log::debug!(
                                "the released ask is not the seat's refusal (event_name \
                                 client_refusal_released, {}): {why}",
                                key_name(&key)
                            );
                            return;
                        }
                        _ => {}
                    }
                    if let Some((seat, ask)) = lost {
                        self.emit(ClientEvent::AskLost { seat, ask, kind: "subscribe" });
                    }
                    drop(state);
                    tauri_plugin_log::log::debug!(
                        "the released ask is not the seat's refusal (event_name \
                         client_refusal_released, {}): {why}",
                        key_name(&key)
                    );
                    return;
                }
                // **A refusal to a catch-up read is a failed read, not a
                // record replacement.** The page did not ask for it, and
                // replacing the record would blank a seat the person is
                // returning to; the last record stays and the next beat asks
                // again. The stamp goes with the failed read, so the beat's
                // interval does not hold the retry back.
                if matches!(origin, Some(AskOrigin::CatchUp)) {
                    if state.held.contains_key(&key) {
                        state.catch_up_failed.insert(key.clone());
                        state.catch_up_reads.remove(&key);
                    }
                    drop(state);
                    tauri_plugin_log::log::debug!(
                        "a catch-up read was refused and is retried (event_name \
                         client_catch_up_refused, {}): {why}",
                        key_name(&key)
                    );
                    return;
                }
                state.records.refuse(&key, &why);
                // **Only a refusal to the page's own ask names a page ask.**
                // A shell read's refusal (a replacement read) carries no ask,
                // so the page refuses the record without losing a mark it
                // never made.
                let page_ask = matches!(origin, Some(AskOrigin::Page)).then_some(ask);
                self.emit(ClientEvent::Refused { key, why, ask: page_ask });
            }
            SocketEvent::Malformed(text) => {
                tauri_plugin_log::log::warn!("client socket: {text}");
            }
            SocketEvent::Alive => self.alive(socket_id),
            SocketEvent::Progress => self.progress(socket_id),
        }
    }

    /// The socket's beat saw bytes move: the page's silence clock hears it.
    ///
    /// **Nothing while the page is presumed parked**, exactly as frames are
    /// withheld: a sleeping page is not drawing, and its clock restarts when
    /// it wakes. Unlike a frame there is nothing to hold - a beat that
    /// passed says nothing the records could rebuild, and the next beat is
    /// fifteen seconds away.
    fn alive(&self, socket_id: u64) {
        let state = self.lock();
        if state.socket_id != socket_id || !page_is_fresh(&state) {
            return;
        }
        self.emit(ClientEvent::Alive);
    }

    /// **Bytes in flight, reported while they move.** The page's read bound
    /// is five seconds and a frame still crossing stamps nothing it can see;
    /// this is the byte counter's evidence, on a cadence inside that bound.
    ///
    /// Parked exactly as [`Self::alive`] is: a stamp delivered on wake would
    /// say the bytes crossed then.
    fn progress(&self, socket_id: u64) {
        let state = self.lock();
        if state.socket_id != socket_id || !page_is_fresh(&state) {
            return;
        }
        self.emit(ClientEvent::Progress);
    }

    fn status_moved(self: &Arc<Self>, socket_id: u64, status: Status) {
        let reattach = {
            let mut state = self.lock();
            // **The gate and the mutation are one critical section**: a
            // replaced socket's late status must not move the live connection
            // or its generation.
            if state.socket_id != socket_id {
                return;
            }
            state.status = match status {
                Status::Connecting => "connecting",
                Status::Open => "open",
                Status::Closed => "closed",
            };
            let mut reattach = None;
            if status == Status::Open {
                // **A socket opened**, which is the generation the page
                // compares: see the field's own comment for why a greeting
                // cannot stand in for it.
                state.generation = state.generation.saturating_add(1);
                // **The resume anchors go out ahead of the drained ring**: an
                // open socket while the page is visible spends the park's
                // stream gap - a numbered seat frame, a `seat_frames` answer,
                // or a withheld held-seat snapshot crossed it - and no
                // numbered frame may precede them.
                if state.visible && state.stream_gap {
                    state.stream_gap = false;
                    self.emit_anchors(&mut state);
                }
                // A fresh connection's frames are forwarded at once: the page
                // is there (it just asked to connect), and the first
                // heartbeat carries the proof rather than the promise. The
                // held frames go first - a parked page is still parked
                // across a reconnect, and they are its own. They cross
                // unfenced (`emit_parked`) so a later connect's fence cannot
                // drop them while they wait in the pump's queue.
                while let Some((message, _)) = state.parked.pop_front() {
                    self.emit_parked(message);
                }
                state.parked_bytes = 0;
                state.last_beat = Some(Instant::now());
                state.suppressed = 0;
                state.catch_up_failed.clear();
                // The reopen's reads are the page's own again, so the
                // catch-up beat starts over with them.
                state.catch_up_reads.clear();
                state.withheld_snapshots.clear();
                // **The wire's asks died with the connection that went.**
                // The socket task's re-ask loop mints fresh ids for what it
                // carries and reports each as an ask event after this open.
                state.asks.clear();
                state.known.clear();
                state.retired.clear();
                // **A live takeover's viewer dies with the connection it was
                // attached on**, so a fresh open asks for it again. The token
                // claim and the request share this guard: a page attach or
                // lower that starts after this one is ordered after it on the
                // wire, and a page attach already in flight owns the surface
                // instead.
                if state.attach_in_flight != Some(AttachOp::Attach)
                    && let (Some(attach), Some(socket)) =
                        (state.attach.clone(), state.socket.clone())
                {
                    let expected = if attach.page.is_some() { None } else { attach.tab };
                    let token = claim_attach(&mut state, AttachOp::Reattach, expected);
                    self.attach_claimed(token);
                    // **A hand-off's open asks by page.** The tab number it
                    // landed on can name a different tab after a host
                    // replacement.
                    let request = match &attach.page {
                        Some(page) => {
                            socket.begin_browser_view_page(attach.seat.clone(), page.clone())
                        }
                        None => socket.begin_browser_view(attach.seat.clone(), attach.tab),
                    };
                    reattach = Some((token, request));
                }
            } else {
                // **The wire's asks died with it.** Every ask written to the
                // connection that just went is gone, and the socket task's
                // re-ask loop mints fresh ids when the next dial opens.
                state.asks.clear();
                state.known.clear();
                state.retired.clear();
            }
            // A drop keeps the records: the reconnect's snapshots replace
            // them whole, and nothing else on this side has to move (a take
            // is the page's own and its own status arm clears it, #1880).
            self.emit(ClientEvent::Connection);
            reattach
        };
        if let Some((token, request)) = reattach {
            let bridge = Arc::clone(self);
            tokio::spawn(async move { bridge.reattach(socket_id, token, request).await });
        }
    }

    /// Ask a fresh connection to put the takeover's viewer back.
    ///
    /// **A viewer dies with the socket it attached on.** Without this the
    /// surface stays live over the page's last frame while every gesture goes
    /// nowhere - a picture that reads as alive over an input path that is not.
    /// A re-attach the server refuses fails the surface instead.
    ///
    /// **Its request went out under the guard that claimed its token** (see
    /// [`Self::status_moved`]), and every attach and lower does the same, so
    /// the wire order follows the generation order: the server's viewer ends
    /// on the newest local intent. A superseded answer holds an older token
    /// and reaches nothing, and sends no compensating detach - a
    /// connection-wide `BrowserDetach` would detach the newer viewer the
    /// server already moved to.
    async fn reattach(
        self: Arc<Self>,
        socket_id: u64,
        token: u64,
        request: Result<PendingAttach, String>,
    ) {
        match request {
            Ok(pending) => match pending.wait().await {
                Ok(attached) => self.reattach_landed(socket_id, token, &attached),
                Err(why) => self.reattach_failed(socket_id, token, &why),
            },
            Err(why) => self.reattach_failed(socket_id, token, &why),
        }
    }

    /// A re-attach that landed clears the in-flight mark only while its token
    /// is still the current one: a newer attach or lower that started while
    /// it was in flight owns the surface now.
    fn reattach_landed(&self, socket_id: u64, token: u64, attached: &Value) {
        let mut state = self.lock();
        if state.socket_id == socket_id && state.attach_generation == token {
            state.attach_in_flight = None;
            state.attach_expect_tab = None;
            // **The resolve's tab is the one the server attached.** A
            // page-addressed re-attach can land on a different tab of a
            // replaced host, and later pushes and frames are keyed to it.
            let resolved =
                attached.get("tab").and_then(Value::as_u64).and_then(|tab| u16::try_from(tab).ok());
            if let (Some(attach), Some(tab)) = (state.attach.as_mut(), resolved) {
                attach.tab = Some(tab);
            }
        }
    }

    /// A refused re-attach fails the surface, **pinned to the socket and
    /// attach token the re-attach started under**: the check, the drop, the
    /// shell event and the frame happen under one guard; the overlay lower
    /// runs after it, pinned to the same token in the viewer's own state, so
    /// a newer attach landing in the meantime is neither lowered nor told its
    /// predecessor's refusal.
    fn reattach_failed(&self, socket_id: u64, token: u64, why: &str) {
        {
            let mut state = self.lock();
            if state.attach_generation != token || state.socket_id != socket_id {
                return;
            }
            state.attach = None;
            state.attach_in_flight = None;
            state.attach_expect_tab = None;
            state.viewer_pair = None;
            state.viewer_pair_generation = None;
            let emit = json!({ "id": null, "tab": null, "reason": why });
            let message = json!({ "kind": "browser_surface_failed", "reason": why });
            self.surface_failed_locked(&mut state, emit, message);
        }
        // **The lower runs off the bridge guard**, pinned to the token in the
        // viewer's own state so a newer attach that installed after the guard
        // is neither cleared nor stalled behind it.
        self.lower_viewer(ViewerLower::IfToken(token));
    }

    fn message(self: &Arc<Self>, socket_id: u64, message: Value, bytes: usize, parse_ms: f64) {
        let kind = message.get("kind").and_then(Value::as_str).unwrap_or_default();
        match kind {
            "greeting" => {
                let mut state = self.lock();
                if state.socket_id != socket_id {
                    return;
                }
                state.greeting = Some(message.clone());
                self.emit(ClientEvent::Connection);
                drop(state);
                self.forward(socket_id, message, None);
            }
            "snapshot" => {
                let Some(subject) = message.get("subject") else { return };
                let data = message.get("data").cloned().unwrap_or(Value::Null);
                let key = records::subject_key(subject);
                let is_seat = subject.get("session").is_some();
                let ask_id = message.get("ask").and_then(Value::as_u64);
                let mut state = self.lock();
                // **The gate and the mutation are one critical section**: a
                // replaced socket's answer must not consume the live ledger's
                // ask or write the seat's record.
                if state.socket_id != socket_id {
                    return;
                }
                // **The ask id names the read that asked.** The socket
                // removed the subscribe's awaiting entry by the same id; the
                // bridge's ledger is what says who asked and how to stamp the
                // answer. A seat snapshot with no ledger record is shape
                // skew (an answer to an ask this half never saw), and no
                // provenance-less seat snapshot is forwarded.
                let wire = ask_id.and_then(|ask| {
                    // **The ask leaves both maps with its answer**, and its
                    // id is retired so a duplicate Ask event cannot re-add it.
                    state.known.remove(&ask);
                    let wire = state.asks.remove(&ask);
                    retire_ask(&mut state.retired, ask);
                    wire
                });
                let origin = match &wire {
                    Some(wire) => wire.origin.clone(),
                    None if is_seat => {
                        drop(state);
                        tauri_plugin_log::log::warn!(
                            "a seat snapshot named no tracked ask and was dropped (event_name \
                             bridge_snapshot_unknown_ask, key {}, ask {ask_id:?})",
                            key_name(&key),
                        );
                        return;
                    }
                    None => AskOrigin::Page,
                };
                // **An answer is fresh only while its ask's run is current
                // and folded frames have not outrun it**, whichever origin
                // asked: an outrun page answer keeps the folded record too
                // (absorbing only the read-only slices), so frames folded
                // after the ask are never rewound. Its provenance stays
                // `page`, carrying the verdict beside it, so the page's own
                // marks still judge its view while a stale answer does not
                // seed the page store.
                let fresh = match &wire {
                    Some(wire) => shell_answer_fresh(&state, &key, wire, &data),
                    None => true,
                };
                let (seat_written, run_changed) =
                    state.records.adopt_snapshot(subject, data, fresh);
                if run_changed {
                    bump_run(&mut state.runs, &key);
                }
                if is_seat {
                    // **Any answer for the seat ends the retry and the park's
                    // marks**: the seat has spoken, whether this is its own
                    // read's answer or a shell read's.
                    state.behind.remove(&key);
                    state.catch_up_failed.remove(&key);
                    state.withheld_snapshots.remove(&key);
                }
                // **Every whole read's answer that wrote the record is that
                // beat's read.** The page's own ask, a reconnect's
                // re-subscribe and a replacement read all answer here; a
                // stale answer kept the folded record and is not.
                if seat_written {
                    let folds = state.records.moved(&key);
                    state
                        .catch_up_reads
                        .insert(key.clone(), CatchUpRead { at: Instant::now(), folds });
                }
                // **A replacement the answer could not carry is asked now.**
                // It was latched while a read ran, for an occupant that read
                // predates. An answer that IS a replacement for the owed
                // occupant satisfies it.
                let mut owed_now = None;
                if let Some(watch) = state.held.get_mut(&key)
                    && let Some(owed) = watch.replace_owed.take()
                {
                    let answered = matches!(
                        &origin,
                        AskOrigin::Replacement { occupant } if *occupant == owed
                    );
                    if !answered {
                        owed_now = Some(owed);
                    }
                }
                drop(state);
                if let Some(occupant) = owed_now {
                    self.replacement_read(socket_id, &key, occupant.as_deref());
                }
                // **The desktop-only provenance names the answer kind and
                // its freshness verdict, whichever origin asked**: the page's
                // gate and seat store judge by them. The wire ask stays on
                // the frame so the page matches a page answer to its mark,
                // and a stale answer of any origin carries `fresh: false` so
                // the page store does not seed from it or adopt it as fresh
                // - an outrun page answer keeps the folded record, and the
                // page's own marks still judge its view without rewinding.
                let mut frame = message;
                if let Some(object) = frame.as_object_mut() {
                    let provenance = match &origin {
                        AskOrigin::Page | AskOrigin::Range => {
                            json!({ "kind": "page", "fresh": fresh })
                        }
                        AskOrigin::Replacement { occupant } => json!({
                            "kind": "replacement",
                            "fresh": fresh,
                            "occupant": occupant,
                        }),
                        AskOrigin::CatchUp => json!({ "kind": "catch_up", "fresh": fresh }),
                    };
                    object.insert("provenance".to_owned(), provenance);
                }
                self.forward(socket_id, frame, Some((bytes, parse_ms)));
                // **The home roster is where an ask is announced.** A page
                // parked with the display off runs no timer of its own, and
                // this half has the frame either way.
                if key == "home" {
                    let notices = self.asks_moved();
                    self.raise(notices);
                    let waits = self.waits_moved();
                    self.raise_waits(waits);
                }
            }
            "patch" => {
                // **The shell's seat record folds the patch too**, or the copy
                // it hands a parked page is the one from before it: the
                // catch-up snapshot (built from that record) would revert the
                // very fields the patch carried, and no later patch re-sends
                // them. The page still sees the frame as itself.
                //
                // **The home roster is folded for the same reason, and read
                // for the ask rule.** An ask and a task change both move the
                // home record, and the server marks it for both (#3102), so
                // the roster a parked page's raise reads stays current from
                // the frames this half already forwards - no whole encode of
                // it per ask and per task set.
                let Some(subject) = message.get("subject") else { return };
                let data = message.get("data").cloned().unwrap_or(Value::Null);
                let key = records::subject_key(subject);
                let folded = {
                    let mut state = self.lock();
                    // **The gate and the mutation are one critical section**:
                    // a replaced socket's patch must not fold into the live
                    // record.
                    if state.socket_id != socket_id {
                        return;
                    }
                    state.records.patch(subject, &data)
                };
                if key == "home" && folded {
                    let notices = self.asks_moved();
                    self.raise(notices);
                    let waits = self.waits_moved();
                    self.raise_waits(waits);
                } else if key == "home" {
                    // **A patch this build cannot place is a gap it must not
                    // keep.** The page's own fold answers the same shape with
                    // one whole read (`wire/patch.ts`), and the held roster is
                    // the copy a parked page's raise reads, so it is asked for
                    // again here too. **Once per gap from this half**: the mark
                    // comes off with the read's answer, so a burst of
                    // unreadable patches buys one whole encode rather than one
                    // each. That promise is the parked page's, which asks for
                    // none of its own; a page that is drawing asks its socket
                    // for its own gap read beside this one. **The page's
                    // pre-answer hold does not contradict this branch**: that
                    // rule holds a patch while the page's store has an answer
                    // on its way, while here the shell holds no read for the
                    // home in flight and this patch could not be folded into
                    // the roster it holds, so the read asked is the one owed.
                    // The server defers a subject's patch behind its own read,
                    // so this is never a patch merely racing the page's
                    // subscribe.
                    let mut state = self.lock();
                    if state.socket_id != socket_id {
                        return;
                    }
                    if state.held.contains_key("home") && !asking(&state, "home", |_| true) {
                        Self::refresh_if_socket(&mut state, socket_id, &json!("home"), None);
                    }
                }
                self.forward(socket_id, message, Some((bytes, parse_ms)));
            }
            "update" => {
                let Some(update) = message.get("update") else { return };
                let (refresh, occupant) = {
                    let mut state = self.lock();
                    // **The gate and the mutation are one critical section**:
                    // a replaced socket's update must not fold into the live
                    // record or reach the page.
                    if state.socket_id != socket_id {
                        return;
                    }
                    let refresh = state.records.apply(update);
                    // **The number rides the frame's envelope, not the
                    // update**: the record this half folds must know how far
                    // its copy reaches, or a page that drew frames while the
                    // record sat still would discard the catch-up.
                    if let Some(seq) = message.get("seq").and_then(Value::as_u64) {
                        let span = message.get("span").and_then(Value::as_u64).unwrap_or(1);
                        state.records.reached(update, seq, span);
                        // **A numbered seal starts a new run.** A seq-less
                        // parked seal resets nothing: the anchors and the
                        // hand-off carry the parked reset instead.
                        if records::is_seal(update)
                            && let Some(key) = records::seat_key_of(update)
                        {
                            bump_run(&mut state.runs, &key);
                        }
                    }
                    // **The fold and the forward are one locked section**, so
                    // a visible beat cannot emit resume anchors over an update
                    // this record already folded.
                    let occupant = occupant_of(update);
                    self.forward_locked(&mut state, message, None);
                    (refresh, occupant)
                };
                self.acted(socket_id, refresh, occupant.as_deref());
            }
            // **A repaired stretch is folded into the copy too.** The server
            // answers a range ask with frames the page missed; the page folds
            // them through its own stream, and this half's record must fold
            // them as well - otherwise the catch-up a later park hands back
            // would drop the repaired rows the page now draws (rule 25).
            "seat_frames" => {
                let mut state = self.lock();
                // **The gate and the mutation are one critical section**: a
                // replaced socket's repair answer must not fold into the live
                // record or reach the page.
                if state.socket_id != socket_id {
                    return;
                }
                let mut acted = Vec::new();
                if let Some(frames) = message.get("frames").and_then(Value::as_array) {
                    for frame in frames {
                        let Some(update) = frame.get("update") else { continue };
                        let seq = frame.get("seq").and_then(Value::as_u64);
                        // **A repair the copy already covers is not re-applied**
                        // (the page's #2564 rule): folding it again would undo
                        // what later frames settled.
                        if let Some(seq) = seq
                            && state.records.covers(update, seq)
                        {
                            continue;
                        }
                        let refresh = state.records.apply(update);
                        if let Some(seq) = seq {
                            state.records.reached(update, seq, 1);
                            // **A numbered seal in the repair starts a new
                            // run**, matching the live update arm: a shell
                            // read in flight answers stale.
                            if records::is_seal(update)
                                && let Some(key) = records::seat_key_of(update)
                            {
                                bump_run(&mut state.runs, &key);
                            }
                        }
                        if !refresh.is_empty() {
                            acted.push((refresh, occupant_of(update)));
                        }
                    }
                }
                // **The fold and the forward are one locked section**, as in
                // the update arm.
                self.forward_locked(&mut state, message, None);
                drop(state);
                for (refresh, occupant) in acted {
                    self.acted(socket_id, refresh, occupant.as_deref());
                }
            }
            // Consumed here alone, provably unusable by the page: a reply is
            // `dispatch`'s own answer, correlated by id in `socket.rs`.
            "reply" => {}
            // **The viewed tab's wire ids, which the overlay filters frames
            // by**: the shell takes them directly, and the page still sees
            // the frame as itself. Its controller and this connection's own
            // viewer number go to the page's bar as an event.
            "browser_view" => {
                // **The frame the overlay listens for is built before the
                // guard**: the lock covers only the gate, the state write
                // and the non-blocking sends.
                let profile = message.get("profile").and_then(Value::as_str).map(str::to_owned);
                let attached = match (
                    message.get("id").and_then(Value::as_u64),
                    message.get("tab").and_then(Value::as_u64),
                ) {
                    (Some(id), Some(tab)) => u16::try_from(id).ok().zip(u16::try_from(tab).ok()),
                    _ => None,
                };
                let shell = message.clone();
                let mut state = self.lock();
                if state.socket_id != socket_id {
                    return;
                }
                // **A push belongs to the attach this connection is running
                // or holding.** A lower bumps the generation and clears the
                // attach, so a late push from a lowered attach is dropped
                // rather than repopulating the viewer; a push naming another
                // tab is a superseded attach's.
                let allowed = match attached {
                    Some((id, tab)) => state.browser_view_allowed(id, tab),
                    None => state.attach_active(),
                };
                if !allowed {
                    tauri_plugin_log::log::debug!(
                        "a browser_view push for a superseded attach was dropped (event_name \
                         bridge_browser_view_stale, attached {attached:?})"
                    );
                    return;
                }
                let token = state.attach_generation;
                if let Some((id, tab)) = attached {
                    state.viewer_pair = Some((id, tab));
                    state.viewer_pair_generation = Some(token);
                }
                if let Some(profile) = profile {
                    state.view_profile = Some(profile);
                }
                if let Some((id, tab)) = attached
                    && let Some(app) = &self.app
                {
                    crate::browser::attached(app, id, tab, token);
                }
                self.shell("browser_view", shell);
                self.forward_locked(&mut state, message, None);
            }
            // **The strip follows the pushed tab list**: the page listens for
            // this as a shell event, and every change the connection asked
            // for arrives here rather than by polling.
            "browser_tabs" => {
                let shell = message.clone();
                let mut state = self.lock();
                if state.socket_id != socket_id {
                    return;
                }
                self.shell("browser_tabs", shell);
                self.forward_locked(&mut state, message, None);
            }
            // **The terminal's attach snapshot reaches the page as its own
            // event**, the same way the browser's view does: the page's link
            // listens for `terminal_view`, and `client://inbound` alone would
            // leave the raised surface dark.
            "terminal_view" => {
                let shell = message.clone();
                let mut state = self.lock();
                if state.socket_id != socket_id {
                    return;
                }
                self.shell("terminal_view", shell);
                self.forward_locked(&mut state, message, None);
            }
            // **A controller change reaches every bar as its own event**, the
            // way the attach snapshot does: the page's surface store listens
            // for `terminal_control`.
            "terminal_control" => {
                let shell = message.clone();
                let mut state = self.lock();
                if state.socket_id != socket_id {
                    return;
                }
                self.shell("terminal_control", shell);
                self.forward_locked(&mut state, message, None);
            }
            // The page's surface store listens for these as shell events:
            // the history is the browser's, not something a frame reader
            // folds, and the bar draws it under the native layer.
            "browser_nav_state" => {
                let shell = json!({
                    "can_back": message.get("can_back").and_then(Value::as_bool).unwrap_or(false),
                    "can_forward": message.get("can_forward").and_then(Value::as_bool).unwrap_or(false),
                });
                let mut state = self.lock();
                if state.socket_id != socket_id {
                    return;
                }
                self.shell("browser_nav_state", shell);
                self.forward_locked(&mut state, message, None);
            }
            // **A finished download is the shell's save door.** The bytes
            // come from the server's temp file; the person chooses where
            // they land here, and a refusal is said rather than saved.
            "browser_download" => {
                // **The save's bytes are extracted before the guard**: the
                // data can be tens of MiB of base64, and the lock covers only
                // the gates, the spawn and the forward.
                let save = self.app.as_ref().map(|app| DownloadSave {
                    app: app.clone(),
                    name: message
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("download")
                        .to_owned(),
                    data: message.get("data").and_then(Value::as_str).map(str::to_owned),
                    error: message.get("error").and_then(Value::as_str).map(str::to_owned),
                    dropped: dropped_of(&message),
                    lost: lost_of(&message),
                });
                let mut state = self.lock();
                if state.socket_id != socket_id {
                    return;
                }
                // **A save is the tab's.** The server already filters by the
                // attachment; this is the shell's own guard on a stale or
                // retargeted connection.
                if !viewed_tab_allows(&state, &message) {
                    self.forward_locked(&mut state, message, None);
                    return;
                }
                if let Some(save) = save {
                    tauri::async_runtime::spawn(async move {
                        let DownloadSave { app, name, data, error, dropped, lost } = save;
                        save_download(&app, name, data, error, dropped, lost).await;
                    });
                }
                self.forward_locked(&mut state, message, None);
            }
            // **A page's file chooser is the shell's own panel.** The host
            // is a windowless process on the server; the person is here, so
            // the picker opens on this machine and the bytes go back under
            // the dialog's id.
            "browser_file_dialog" => {
                let mut state = self.lock();
                if state.socket_id != socket_id {
                    return;
                }
                // **A picker is the tab's.** A dialog raised on a tab this
                // viewer is not watching is never opened here.
                if !viewed_tab_allows(&state, &message) {
                    self.forward_locked(&mut state, message, None);
                    return;
                }
                let id = message.get("id").and_then(Value::as_u64);
                let multiple = message.get("multiple").and_then(Value::as_bool).unwrap_or(false);
                if let (Some(app), Some(id)) = (self.app.as_ref(), id) {
                    let previous = self.live_file.swap(id, std::sync::atomic::Ordering::AcqRel);
                    if claim_picker(&self.picking) {
                        let bridge = Arc::clone(self);
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            bridge.pick_files(&app, multiple).await;
                        });
                    } else {
                        // **The open panel answers this ask.** The host
                        // cancelled the callback the panel was opened for as
                        // soon as this one arrived, so cancelling this ask
                        // too would leave the page with no chooser at all;
                        // the panel's answer follows the newest id instead.
                        tauri_plugin_log::log::info!(
                            "a new file chooser supersedes the open picker (event_name \
                             client_browser_file_superseded, was {previous}, id {id})"
                        );
                    }
                }
                self.forward_locked(&mut state, message, None);
            }
            // **A refused attach is a failed surface, not a dark one.** The
            // server answers an unattachable `browser_view` with an `error`,
            // and a page that ignored it would sit under its bar with no
            // picture and no reason.
            "error" => {
                // **The failure the page listens for is built before the
                // guard**: the lock only carries the gate, the refusal log
                // and the sends.
                let surface_failed = (message.get("what").and_then(Value::as_str)
                    == Some("browser_view"))
                .then(|| {
                    Value::String(
                        message
                            .get("why")
                            .and_then(Value::as_str)
                            .unwrap_or("the browser could not be attached")
                            .to_owned(),
                    )
                });
                let lowered = surface_failed.is_some();
                let token = {
                    let mut state = self.lock();
                    if state.socket_id != socket_id {
                        return;
                    }
                    // **A refusal is in this client's own log.** The shell already
                    // records the gesture leaving; without this line a refused
                    // one reads as sent and then nothing, and the page's console
                    // is not an artifact anyone reads after the fact.
                    if let Some(what) = message.get("what").and_then(Value::as_str)
                        && what.starts_with("browser_")
                    {
                        // **Only a refused gesture can be a burst.** The
                        // freshness is sampled for `browser_input` alone, so a
                        // take or an attach refusal neither reads nor moves the
                        // input burst's window.
                        let fresh = what == "browser_input" && self.refusal_is_new();
                        if refusal_is_recorded(what, fresh) {
                            tauri_plugin_log::log::info!(
                                "the browser refused a request (event_name client_browser_refused, \
                                 what {what}, why {})",
                                message
                                    .get("why")
                                    .and_then(Value::as_str)
                                    .unwrap_or("no reason given"),
                            );
                        }
                    }
                    let token = state.viewer_pair_generation.unwrap_or(state.attach_generation);
                    if let Some(payload) = surface_failed {
                        self.shell("browser_surface_failed", payload);
                    }
                    self.forward_locked(&mut state, message, None);
                    token
                };
                if lowered {
                    // **The lower runs off the bridge guard**, pinned to the
                    // attach token read under it: a newer attach that
                    // installed after the guard is released keeps its viewer.
                    self.lower_viewer(ViewerLower::IfToken(token));
                }
            }
            // The browser stopped: the overlay comes down at once rather than
            // leaving the last frame standing over a dead page, and the
            // page's own store draws the sentence. **The frame's identity
            // travels with it**, so a late failure for a superseded attach
            // neither lowers nor fails the surface now up.
            "browser_surface_failed" => {
                let id =
                    message.get("id").and_then(Value::as_u64).and_then(|id| u16::try_from(id).ok());
                let tab = message
                    .get("tab")
                    .and_then(Value::as_u64)
                    .and_then(|tab| u16::try_from(tab).ok());
                let emit = {
                    let reason = message
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("the browser stopped answering");
                    json!({ "id": id, "tab": tab, "reason": reason })
                };
                let token = {
                    let mut state = self.lock();
                    if state.socket_id != socket_id {
                        return;
                    }
                    let token = state.viewer_pair_generation.unwrap_or(state.attach_generation);
                    self.surface_failed_locked(&mut state, emit, message);
                    token
                };
                // **The lower runs off the bridge guard**, pinned to the
                // failure's identity and the attach token read under it: a
                // newer attach's viewer is not lowered, and a main-thread
                // layout cannot stall the bridge behind the lower.
                self.lower_viewer(ViewerLower::For { id, tab, token });
            }
            // **A history page is a whole read of its own** (row 193d9eac):
            // a trimmed seat's `more` answer is ~1 MB parsed here, and it was
            // invisible - no framed facts, no record. The message names its
            // seat by `conversation` (a bare slot) rather than `subject`; the
            // canonical subject is filled for the facts so the log can name
            // the session beside the bytes and the parse.
            "page" => {
                let mut frame = message;
                if let Some(seat) = frame.get("conversation").cloned()
                    && let Some(object) = frame.as_object_mut()
                {
                    object.insert("subject".to_owned(), json!({ "session": seat }));
                }
                self.forward(socket_id, frame, Some((bytes, parse_ms)));
            }
            // **A turn end's settled-row delta is a push, not a whole read**
            // (rule 32): the page's perf log still gets its size and parse.
            // The wire frame names its seat by a bare `slot` rather than
            // `subject`; the canonical subject is filled on the forwarded
            // copy so the framed facts name the session, while the page
            // keeps reading kind/slot/turns. The wrapped copy preserves every
            // other field the wire carries - its `seq` number and `reread`
            // flag included.
            "settled_turns" => {
                let mut frame = message;
                if let Some(slot) = frame.get("slot").cloned()
                    && let Some(object) = frame.as_object_mut()
                {
                    object.insert("subject".to_owned(), json!({ "session": slot }));
                }
                self.forward(socket_id, frame, Some((bytes, parse_ms)));
            }
            _ => self.forward(socket_id, message, None),
        }
    }

    /// Park one held frame, dropping the oldest on overflow.
    ///
    /// A ring this full holds everything except the chat, held-seat
    /// snapshots, and folded repair frames; a busy connection's non-chat
    /// numbered updates can fill it within tens of minutes hidden, not only
    /// over a park of hours. On the overflow the OLDEST goes, and the dropped
    /// frame is answered back so the caller records it in its bounded drop
    /// account and logs one warning for the whole answer rather than one
    /// under the lock per dropped frame. The caller describes and drops each
    /// evicted value as it goes, so a repair answer overflowing by thousands
    /// never holds every evicted frame until the loop ends.
    ///
    /// **The ring is also bounded by [`PARKED_RING_BYTES`] charged bytes.**
    /// A frame that would push it over that budget evicts the oldest parked
    /// frames, each logged as it goes; a single frame larger than the whole
    /// budget can never fit and is dropped itself, logged and never parked.
    fn park_frame(state: &mut State, frame: Value) -> Option<Value> {
        let charge = parked_charge(&frame);
        if charge > PARKED_RING_BYTES {
            // Even an empty ring cannot hold this frame under the byte
            // budget; the line names it, nothing parks and the ring is left
            // as it was.
            tauri_plugin_log::log::warn!(
                "bridge_parked_ring_bytes_full ({PARKED_RING_BYTES}); dropping the frame: {} ({charge} charged bytes)",
                describe(&frame)
            );
            return None;
        }
        let mut gone = None;
        if state.parked.len() >= PARKED_RING
            && let Some((old, old_charge)) = state.parked.pop_front()
        {
            state.parked_bytes = state.parked_bytes.saturating_sub(old_charge);
            gone = Some(old);
        }
        while state.parked_bytes.saturating_add(charge) > PARKED_RING_BYTES
            && let Some((old, old_charge)) = state.parked.pop_front()
        {
            state.parked_bytes = state.parked_bytes.saturating_sub(old_charge);
            tauri_plugin_log::log::warn!(
                "bridge_parked_ring_bytes_full ({PARKED_RING_BYTES}); dropping the oldest: {}",
                describe(&old)
            );
        }
        state.parked_bytes = state.parked_bytes.saturating_add(charge);
        state.parked.push_back((frame, charge));
        gone
    }

    /// Hand the page one frame, unless it is presumed parked.
    ///
    /// A parked spell's frames are not lost wholesale: the ones the records
    /// do not rebuild are HELD in the ring for the reconcile to flush - a
    /// released seat, a dock's ending, a dictation's close, an error, a turn
    /// end's `settled_turns` delta (whose server-folded rows the record never
    /// sees), a non-chat numbered update with its envelope `seq` stripped,
    /// and a `voice_audio` update like any other are frames no record
    /// carries - while the ones they do rebuild (a seat's `chat_appended`
    /// update, a held seat's `snapshot`, and the record-folded frames of a
    /// `seat_frames` repair answer) are only counted; the repair answer's
    /// other frames park as unnumbered updates, and an answer whose `frames`
    /// is not an array parks as itself with any stray top-level `seq` removed
    /// (the wire's `seat_frames` answer carries none; this guards a malformed
    /// one). **No parked `update` envelope carries its seat-stream `seq`**: a
    /// numbered `update` envelope is parked with its envelope `seq` stripped,
    /// and the resume anchors restore where the stream stands on return.
    /// Inner payload numbers - a voice clip's own `seq`, a snapshot's
    /// `data.header.seq` - stay as payload. The ring is bounded by
    /// [`PARKED_RING`] frames and [`PARKED_RING_BYTES`] charged bytes;
    /// overflow drops the oldest, loudly. **A frame larger than the whole
    /// budget is dropped itself**, logged and never parked, leaving the ring
    /// intact - with `[server] more_page_cap_kb = 0`, a `settled_turns` delta
    /// served whole and unsplit can reach that path.
    ///
    /// **A hidden page is parked whatever its pulse's age.** Opening a socket
    /// stamps the pulse, so a reconnect while the page is hidden would
    /// otherwise emit its re-subscribe answers live to a page that draws
    /// none; the visibility the last beat carried is the other half of the
    /// test, and it is the page's own.
    ///
    /// **The frame is taken by value.** The fresh path moves it into the page
    /// event without cloning, and the parked path moves it into the ring; a
    /// parked `seat_frames` repair answer is the one copy left, cloning each
    /// unfolded frame's `update` into its own unnumbered frame under the
    /// guard.
    fn forward(&self, socket_id: u64, message: Value, framed: Option<(usize, f64)>) {
        let mut state = self.lock();
        // **The gate and the forward are one critical section**: a frame a
        // replaced socket produced must not reach the live page.
        if state.socket_id != socket_id {
            return;
        }
        self.forward_locked(&mut state, message, framed);
    }

    /// Hand the page one frame under a state guard its caller already holds.
    ///
    /// **The update and repair arms call this under the same guard that folded
    /// the record**, so no visible beat can emit resume anchors between the
    /// fold and the forward. `emit` is a non-blocking send, so holding the
    /// lock across it costs nothing. **The frame is owned**, so the fresh
    /// forward moves it into the event without cloning a whole payload under
    /// the bridge mutex; the framed facts read the subject and kind off it
    /// before it moves.
    fn forward_locked(&self, state: &mut State, message: Value, framed: Option<(usize, f64)>) {
        // **A non-empty parked ring is not fresh**: a live frame cannot be
        // emitted ahead of the older parked frames it would overtake.
        let fresh = state.visible
            && state.parked.is_empty()
            && state.last_beat.is_some_and(|at| at.elapsed() < Duration::from_millis(FRESH_MS));
        if !fresh {
            state.suppressed += 1;
            let kind = message.get("kind").and_then(Value::as_str).unwrap_or_default().to_owned();
            let numbered = kind == "update" && message.get("seq").and_then(Value::as_u64).is_some();
            // **A held seat's snapshot is rebuilt by its folded record and the
            // catch-up.** Parking it would flush a pre-resume record after the
            // resume anchors; withholding it forces the anchors and lets the
            // catch-up hand the record to the shown seat, and the key stays
            // marked so an over-bound record is read on return rather than
            // skipped by the stamp this withheld answer left.
            let seat_snapshot_key = (kind == "snapshot")
                .then(|| {
                    message
                        .get("subject")
                        .filter(|subject| subject.get("session").is_some())
                        .map(records::subject_key)
                        .filter(|key| state.held.contains_key(key))
                })
                .flatten();
            let seat_snapshot = seat_snapshot_key.is_some();
            if numbered || kind == "seat_frames" || seat_snapshot {
                state.stream_gap = true;
            }
            if let Some(key) = seat_snapshot_key {
                state.withheld_snapshots.insert(key);
                // **A withheld page answer still releases the page's mark.**
                // The snapshot never reaches the page, so an AskLost for its
                // ask keeps the page's gate marks from orphaning.
                if message.pointer("/provenance/kind").and_then(Value::as_str) == Some("page")
                    && let Some(ask) = message.get("ask").and_then(Value::as_u64)
                    && let Some(seat) =
                        message.get("subject").and_then(|subject| subject.get("session")).cloned()
                {
                    self.emit(ClientEvent::AskLost { seat, ask, kind: "subscribe" });
                }
                return;
            }
            if kind == "seat_frames" {
                // **A repair answer is rebuilt only where the record folds
                // it.** The folded frames are withheld for the catch-up; the
                // rest park as unnumbered updates so page-level events still
                // reach the page on return (rule 25).
                if let Some(frames) = message.get("frames").and_then(Value::as_array) {
                    let mut drops = ParkedDrops::new();
                    for frame in frames {
                        let Some(update) = frame.get("update") else { continue };
                        if records::rebuilt_by_record(update) {
                            continue;
                        }
                        if let Some(gone) = Self::park_frame(
                            state,
                            json!({ "kind": "update", "update": update.clone() }),
                        ) {
                            drops.record(&gone);
                        }
                    }
                    drops.log();
                    return;
                }
                // A `seat_frames` answer whose `frames` is not an array still
                // reaches the page: it parks as itself, with any stray
                // top-level `seq` removed (the wire's answer carries none; this
                // guards a malformed one).
                let mut parked = message;
                if let Some(object) = parked.as_object_mut() {
                    object.remove("seq");
                }
                let mut drops = ParkedDrops::new();
                if let Some(gone) = Self::park_frame(state, parked) {
                    drops.record(&gone);
                }
                drops.log();
                return;
            }
            // The chat is rebuilt from the record's conversation.
            if rebuilt_by_records(&message) {
                return;
            }
            // **No parked `update` envelope carries its seat-stream `seq`.**
            // The page's ordering layers would read the gap over the withheld
            // frames as a hole and ask for it. The records kept the number;
            // the resume anchors restore where the stream stands. Inner
            // payload numbers (a voice clip's `seq`, a snapshot's header)
            // stay as payload.
            let mut parked = message;
            if numbered && let Some(object) = parked.as_object_mut() {
                object.remove("seq");
            }
            let mut drops = ParkedDrops::new();
            if let Some(gone) = Self::park_frame(state, parked) {
                drops.record(&gone);
            }
            drops.log();
            return;
        }
        if message.get("kind").and_then(Value::as_str) == Some("snapshot")
            && let Some(subject) =
                message.get("subject").filter(|subject| subject.get("session").is_some())
        {
            state.withheld_snapshots.remove(&records::subject_key(subject));
        }
        // **A forwarded frame's own facts (#2513).** The page cannot see the
        // raw length - this half parsed it - so the size and the parse travel
        // beside the frame it belongs to, with the kind the frame carried: a
        // `page` answer and a `patch` are not whole reads (row 193d9eac).
        // Built before the frame moves into `Inbound`, and emitted after it so
        // the facts still follow the frame.
        let fact = framed.and_then(|(bytes, parse_ms)| {
            let subject = message.get("subject")?.clone();
            let kind = message.get("kind").and_then(Value::as_str).unwrap_or("unknown").to_owned();
            Some(ClientEvent::Framed { subject, bytes, parse_ms, kind })
        });
        self.emit(ClientEvent::Inbound(message));
        if let Some(fact) = fact {
            self.emit(fact);
        }
    }

    /// Do what a record fold asked of this half: re-read what a REPLACES frame
    /// took a new occupant for. The page is told nothing here - the frames
    /// are its notices, exactly as they were when it held the socket.
    ///
    /// **This is the desktop's one read for a replacement.** The page skips
    /// its own on this transport (`answersReplacements`), and the answer this
    /// asks for is forwarded to it as the ordinary snapshot frame; a burst of
    /// REPLACES frames for one swap joins the read already out.
    fn acted(&self, socket_id: u64, refresh: Vec<String>, occupant: Option<&str>) {
        for key in refresh {
            self.replacement_read(socket_id, &key, occupant);
        }
    }

    /// Ask one seat for the replacement's record, unless the read already
    /// made for that replacement answers it.
    ///
    /// **The join is by the ask ledger.** An outstanding replacement read for
    /// the same occupant joins; a `spawning` read (no occupant) joins the
    /// `connected` of its own swap and takes the occupant it names, so later
    /// frames of the same swap join too. A different occupant while a read
    /// runs is owed (`replace_owed`) and asked when the next answer for the
    /// seat lands; a page or catch-up read in flight is not superseded
    /// either - the frame waits for its answer.
    ///
    /// **A frame after the answer asks its own read.** The join lives only
    /// while a read is in flight: a held replay and a same-occupant seal look
    /// identical here, and joining the seal is the silent row-loss path (row
    /// ff93e126); the extra read on a replay is the chosen trade.
    ///
    /// **The ask is pinned to the socket the update arrived on**: an update
    /// that passed its arm's gate before a connect swap must not mint a
    /// replacement read on the fresh connection.
    fn replacement_read(&self, socket_id: u64, key: &str, occupant: Option<&str>) {
        let mut state = self.lock();
        if state.socket_id != socket_id {
            return;
        }
        if !state.held.contains_key(key) {
            return;
        }
        let wanted = occupant.map(str::to_owned);
        // An outstanding replacement read: join the same occupant, upgrade a
        // spawning read, or owe a different one until the answer lands.
        let mut joining = false;
        let mut upgrade: Option<u64> = None;
        for (ask, wire) in &state.asks {
            if wire.key != key {
                continue;
            }
            if let AskOrigin::Replacement { occupant: asked } = &wire.origin
                && (asked.is_none() || *asked == wanted)
            {
                joining = true;
                if asked.is_none() && wanted.is_some() {
                    upgrade = Some(*ask);
                }
            }
        }
        if joining {
            if let Some(ask) = upgrade
                && let Some(wire) = state.asks.get_mut(&ask)
            {
                wire.origin = AskOrigin::Replacement { occupant: wanted.clone() };
            }
            return;
        }
        // **Any other read in flight defers this frame**, including a
        // replacement for a different occupant: the answer on its way was
        // encoded before this frame, so this occupant is asked when it lands.
        if asking(&state, key, |_| true) {
            if let Some(watch) = state.held.get_mut(key) {
                watch.replace_owed = Some(wanted);
            }
            return;
        }
        let Some(watch) = state.held.get(key) else { return };
        let (what, answering, review) = (watch.what.clone(), watch.answering, watch.review);
        if let Some(socket) = state.socket.clone() {
            let origin = AskOrigin::Replacement { occupant: wanted };
            let ask = records::refresh(&socket, &what, answering, review, origin.clone());
            record_ask(&mut state, ask, key, origin);
        }
    }

    /// End the connection for good, as the page's `close` does: no retry
    /// follows.
    ///
    /// **Only the connection the caller opened.** A page dials the next
    /// address before it gives the connection it replaced back, so by the
    /// time that close lands the bridge holds the new socket; closing it
    /// there would leave the new page subscribed on a dead wire.
    pub fn close(&self, socket_id: u64) {
        let state = self.lock();
        if state.socket_id != socket_id {
            return;
        }
        if let Some(socket) = &state.socket {
            socket.close();
        }
    }
}

/// Whether the records rebuild this frame for a returning page: the chat's
/// own bulk, which the record's conversation carries. **One case wide on
/// purpose** - everything else, a kind neither side knows included, is held
/// across a park rather than dropped. The held set is load-bearing beyond the
/// obvious marks: a `prompt_queued` row is folded by the PAGE (the record's
/// `state.queue` is only the snapshot's copy), so a park that ate it would
/// lose the row from the pile a reader is looking at, and a turn end's
/// `settled_turns` delta is HELD too: the record folds only `update` frames
/// (settling a turn on `turn_complete`, `turn_cancelled` or `turn_error`,
/// though only a completed or cancelled turn gets a delta), so it never holds
/// the server-folded rows a delta carries - a backgrounded task's forged
/// ending among them - and a park that dropped the delta would lose those
/// rows until a later read (rule 25).
///
/// **This names only the chat case, not `records::rebuilt_by_record`.** The
/// other rebuilt frames are matched in `Bridge::forward_locked`'s park branch:
/// a held seat's `snapshot` and the record-rebuilt frames of a `seat_frames`
/// repair answer (see `records::rebuilt_by_record`).
fn rebuilt_by_records(message: &Value) -> bool {
    let kind = message.get("kind").and_then(Value::as_str);
    kind == Some("update")
        && message
            .get("update")
            .is_some_and(|update| records::variant_name(update) == Some("chat_appended"))
}

/// A parked frame's charge in bytes, for the ring's budget. The frame is
/// already a parsed `Value`, and its retained heap - the value tree plus its
/// strings - can run several times its compact JSON length, so the charge is a
/// conservative estimate of retained heap: twice the compact JSON length,
/// counted through a sink that keeps nothing so measuring never allocates a
/// discarded String. A serialization error (which a `Value` does not produce)
/// counts as zero rather than refusing to park the frame.
fn parked_charge(message: &Value) -> usize {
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
    serde_json::to_writer(&mut counter, message).map_or(0, |()| counter.0.saturating_mul(2))
}
/// The occupant a REPLACES frame names, or `None` for one that names none
/// (`spawning`). Only the payload's own `session_id` counts: the frame's
/// `key` is the seat, and the occupant is what the record belongs to.
fn occupant_of(update: &Value) -> Option<String> {
    let payload = update.as_object()?.values().next()?;
    payload.get("session_id").and_then(Value::as_str).map(str::to_owned)
}

/// Open the platform's save door for one finished download and write it.
///
/// **A dismissed save is silent**, the way a browser's is; a refusal - the
/// file too large to relay, or a write that failed - is said out loud in a
/// dialog, because a download that vanished with no line is the failure this
/// door exists to avoid.
async fn save_download(
    app: &tauri::AppHandle,
    name: String,
    data: Option<String>,
    error: Option<String>,
    dropped: bool,
    lost: Option<u64>,
) {
    use base64::Engine as _;
    use tauri_plugin_dialog::DialogExt as _;
    use tauri_plugin_fs::FsExt as _;

    if let Some(error) = error {
        say_download_refused(app, &error, dropped, lost);
        return;
    }
    let Some(data) = data else { return };
    let bytes = match base64::engine::general_purpose::STANDARD.decode(data) {
        Ok(bytes) => bytes,
        Err(why) => {
            say_download_refused(
                app,
                &format!("the download's bytes did not arrive intact: {why}"),
                false,
                None,
            );
            return;
        }
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().set_file_name(name).save_file(move |path| {
        let _ = tx.send(path);
    });
    let Some(path) = rx.await.ok().flatten() else { return };
    let mut options = tauri_plugin_fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    let written = app.fs().open(path, options).and_then(|mut file| {
        use std::io::Write as _;
        file.write_all(&bytes)
    });
    if let Err(why) = written {
        say_download_refused(app, &format!("the file could not be saved: {why}"), false, None);
    }
}

/// Whether a download message says the offer was dropped before a viewer
/// read it.
///
/// **Absent means a save the host finished.** An older server sends no
/// field, and a value that is not a bool is not a drop, so both read the way
/// they always did.
fn dropped_of(message: &Value) -> bool {
    message.get("dropped").and_then(Value::as_bool).unwrap_or(false)
}

/// How many offers a drop cost, when the server counted them. **The title
/// says one loss or many from it**; absent on any other download, and on a
/// server that predates the field.
fn lost_of(message: &Value) -> Option<u64> {
    message.get("lost").and_then(Value::as_u64)
}

/// A finished download's save job, extracted from the frame before the
/// bridge guard is taken: the bytes can be tens of MiB of base64.
struct DownloadSave {
    app: tauri::AppHandle,
    name: String,
    data: Option<String>,
    error: Option<String>,
    dropped: bool,
    lost: Option<u64>,
}

/// The event name a download's refusal is logged under.
///
/// **A drop is not a refusal**, and a triage count of refusals must not grow
/// when the backlog sends one.
fn download_event(dropped: bool) -> &'static str {
    if dropped { "client_browser_download_dropped" } else { "client_browser_download_refused" }
}

/// The title a download's refusal shows.
///
/// **A dropped offer is not a failed save.** An offer the backlog dropped
/// never reached a save door at all, so it says so; anything that did reach
/// one - a write that failed, bytes that did not arrive intact - keeps the
/// words it always had.
fn refusal_title(dropped: bool, lost: Option<u64>) -> &'static str {
    if !dropped {
        return "the download was not saved";
    }
    // **The title agrees with the body's count.** A count that did not arrive
    // is an older server, whose drop was always titled as one loss; a known
    // many is the only case that reads plural.
    match lost {
        Some(count) if count != 1 => "downloads were dropped before they were read",
        _ => "a download was dropped before it was read",
    }
}

/// Tell the person a download did not arrive, and why.
///
/// **The line is the dialog's shadow**: a person who never saw the alert can
/// still find out what happened, and the reason is the same sentence.
#[cfg(target_os = "macos")]
fn say_download_refused(app: &tauri::AppHandle, why: &str, dropped: bool, lost: Option<u64>) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAlert, NSAlertStyle, NSApplication};
    use objc2_foundation::NSString;

    tauri_plugin_log::log::info!(
        "{} (event_name {}): {why}",
        refusal_title(dropped, lost),
        download_event(dropped)
    );
    let app = app.clone();
    let why = why.to_owned();
    let title = refusal_title(dropped, lost);
    // **The alert is AppKit's own, run modally.** The dialog plugin's alert
    // picked a window of its own and was never seen (measured 2026-10-24);
    // one started from the app's own event loop is the one a person sees.
    match app.clone().run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let application = NSApplication::sharedApplication(mtm);
        application.activate();
        let alert = NSAlert::new(mtm);
        alert.setAlertStyle(NSAlertStyle::Critical);
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(&why));
        let _ = alert.addButtonWithTitle(&NSString::from_str("OK"));
        alert.runModal();
    }) {
        Ok(()) => {}
        Err(why) => tauri_plugin_log::log::warn!(
            "the download's refusal could not reach the window (event_name \
             client_browser_download_refusal_unshown): {why}"
        ),
    }
}

#[cfg(not(target_os = "macos"))]
fn say_download_refused(app: &tauri::AppHandle, why: &str, dropped: bool, lost: Option<u64>) {
    use tauri_plugin_dialog::DialogExt as _;
    tauri_plugin_log::log::info!(
        "{} (event_name {}): {why}",
        refusal_title(dropped, lost),
        download_event(dropped)
    );
    app.dialog()
        .message(why)
        .title(refusal_title(dropped, lost))
        .kind(tauri_plugin_dialog::MessageDialogKind::Error)
        .show(|_| {});
}

/// The takeover lowered: the connection gives its viewer up. **Both
/// platforms call this** - the phone is a viewer too, and a lowered phone
/// surface that stayed attached kept its profile warm.
pub(crate) fn browser_detach(app: &tauri::AppHandle) {
    if let Some(bridge) = app.try_state::<Arc<Bridge>>() {
        bridge.browser_detach();
    }
}

/// One gesture from the native overlay, sent on the connection this process
/// holds. A click with no connection is dropped: the takeover's page is the
/// server's, and nothing else can carry it.
#[cfg(target_os = "macos")]
pub(crate) fn browser_input(
    app: &tauri::AppHandle,
    event: forge_primitives::browser::BrowserInputEvent,
) {
    if let Some(bridge) = app.try_state::<Arc<Bridge>>() {
        bridge.browser_input(event);
    }
}

/// The overlay's history arrows, on the same connection.
#[cfg(target_os = "macos")]
pub(crate) fn browser_nav(app: &tauri::AppHandle, back: bool) {
    if let Some(bridge) = app.try_state::<Arc<Bridge>>() {
        bridge.browser_nav(back);
    }
}

/// The slot or subject a frame names, for a log line.
///
/// Looks at a top-level `slot`, a seat subject's `session`, and the update
/// payload's own `key` (the slot a seat update addresses). A non-seat
/// subject names itself by its string key.
fn frame_target(message: &Value) -> Option<String> {
    let slot = message
        .get("slot")
        .or_else(|| message.get("subject").and_then(|subject| subject.get("session")))
        .or_else(|| {
            message
                .get("update")
                .and_then(|update| update.as_object())
                .and_then(|update| update.values().next())
                .and_then(|payload| payload.get("key"))
        });
    if let Some(slot) = slot
        && let (Some(org), Some(project), Some(label)) = (
            slot.get("org").and_then(Value::as_str),
            slot.get("project").and_then(Value::as_str),
            slot.get("label").and_then(Value::as_str),
        )
    {
        return Some(format!("slot {org}/{project}/{label}"));
    }
    match message.get("subject") {
        Some(Value::String(what)) => Some(format!("subject {what}")),
        Some(Value::Object(map)) if map.contains_key("board") => Some("subject board".to_owned()),
        Some(Value::Object(_)) => Some("subject".to_owned()),
        _ => None,
    }
}

/// A held key as a log line spells it: the records' NUL separator reads as a
/// slash and the seat prefix comes off, so the line names the slot itself.
fn key_name(key: &str) -> String {
    key.strip_prefix("session:").unwrap_or(key).replace('\u{0}', "/")
}

/// A refresh subject as a log line spells it, bounded so a malformed value
/// cannot flood `forge.log`: the records' key with the seat prefix off when
/// it keys, else the value's own JSON text cut at 200 characters.
pub(crate) fn subject_summary(what: &Value) -> String {
    const BOUND: usize = 200;
    let key = records::subject_key(what);
    let raw = if key.is_empty() { what.to_string() } else { key_name(&key) };
    match raw.char_indices().nth(BOUND) {
        Some((at, _)) => format!("{}...", &raw[..at]),
        None => raw,
    }
}

/// Up to eight names comma-separated, with a count of the rest, so a large
/// fleet cannot make one debug line unbounded.
fn bounded_names(names: &[String]) -> String {
    const SHOWN: usize = 8;
    let mut text = names.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > SHOWN {
        let rest = format!("+{} more", names.len() - SHOWN);
        if text.is_empty() {
            text = rest;
        } else {
            text.push_str(", ");
            text.push_str(&rest);
        }
    }
    text
}

/// What a held frame is, for a log line: its kind, an update's variant, and
/// the slot or subject it names when it carries one.
fn describe(message: &Value) -> String {
    let kind = message.get("kind").and_then(Value::as_str).unwrap_or("?");
    let base = match message.get("update") {
        Some(update) => format!("{kind} {}", records::variant_name(update).unwrap_or("?")),
        None => kind.to_owned(),
    };
    match frame_target(message) {
        Some(target) => format!("{base} ({target})"),
        None => base,
    }
}

/// A bounded account of the frames a park dropped: the total and the first
/// few named targets. Each evicted frame is described as it is recorded and
/// dropped by its caller straight away, so a large repair answer holds a few
/// strings rather than every evicted value until the loop ends, and the whole
/// answer still logs one summary warning.
struct ParkedDrops {
    count: usize,
    sample: Vec<String>,
}

impl ParkedDrops {
    const NAMED: usize = 3;

    fn new() -> Self {
        Self { count: 0, sample: Vec::new() }
    }

    fn record(&mut self, gone: &Value) {
        self.count += 1;
        if self.sample.len() < Self::NAMED {
            self.sample.push(describe(gone));
        }
    }

    fn log(&self) {
        if self.count == 0 {
            return;
        }
        let targets = self.sample.join(", ");
        let more = self.count.saturating_sub(self.sample.len());
        let more = if more == 0 { String::new() } else { format!(" (+{more} more)") };
        tauri_plugin_log::log::warn!(
            "the parked ring is full and drops the oldest frames (event_name \
             bridge_parked_ring_full, cap {PARKED_RING}, dropped {}): {targets}{more}",
            self.count
        );
    }
}

/// Take the takeover's attachment, if one is held. The answer says whether a
/// detach is the server's to hear.
fn take_attach(state: &mut State) -> Option<Attach> {
    state.attach.take()
}

/// Claim the next attach generation for an operation that starts now, record
/// which kind of operation owns it while in flight, and note the tab it asked
/// for when it named one.
fn claim_attach(state: &mut State, op: AttachOp, expected_tab: Option<u16>) -> u64 {
    state.attach_generation = state.attach_generation.wrapping_add(1);
    state.attach_in_flight = Some(op);
    state.attach_expect_tab = expected_tab;
    state.viewer_pair = None;
    // The viewer keeps showing the last pushed pair until the new push
    // lands, so `viewer_pair_generation` stays as the generation that
    // installed it: a failure processed during the claim pins its lower
    // there rather than at the freshly claimed generation.
    state.attach_generation
}

impl State {
    /// Whether the connection has an attach request in flight or a viewer
    /// held on it.
    fn attach_active(&self) -> bool {
        self.attach_in_flight.is_some() || self.attach.is_some()
    }

    /// The tab the current attach pins, when it knows one: the request's tab
    /// while in flight, or a tab-addressed attach's landed tab after. A
    /// page-addressed attach lets the server resolve its tab, so it pins none
    /// until its own push names the pair.
    fn pinned_tab(&self) -> Option<u16> {
        if self.attach_in_flight.is_some() {
            return self.attach_expect_tab;
        }
        self.attach
            .as_ref()
            .and_then(|attach| if attach.page.is_some() { None } else { attach.tab })
    }

    /// Whether a server `browser_view` push names the tab this connection is
    /// attaching to or viewing. **A push after a lower, or for another tab,
    /// is a superseded attach's and is dropped.**
    fn browser_view_allowed(&self, id: u16, tab: u16) -> bool {
        if !self.attach_active() {
            return false;
        }
        if self.attach_in_flight.is_some() {
            // While an attach is in flight its push is the freshest word on
            // the pair: a named tab must match, an unnamed one accepts what
            // arrives so an earlier superseded push cannot freeze the pair.
            return self.pinned_tab().is_none_or(|expected| expected == tab);
        }
        match self.viewer_pair {
            Some(pair) => pair == (id, tab),
            None => self.pinned_tab().is_none_or(|expected| expected == tab),
        }
    }

    /// Whether a relayed frame for `(profile, tab)` belongs to the attach
    /// this connection is running or holding.
    fn browser_frame_allowed(&self, profile: u16, tab: u16) -> bool {
        if !self.attach_active() {
            return false;
        }
        if self.attach_in_flight.is_none()
            && let Some(pair) = self.viewer_pair
        {
            return pair == (profile, tab);
        }
        self.pinned_tab().is_none_or(|expected| expected == tab)
    }
}

/// Whether a browser message is for the tab this connection views, read
/// against a state guard the caller already holds.
fn viewed_tab_allows(state: &State, message: &Value) -> bool {
    let tab = message.get("tab").and_then(Value::as_u64).and_then(|tab| u16::try_from(tab).ok());
    let viewed = state.attach.as_ref().and_then(|attach| attach.tab);
    match (tab, viewed) {
        (Some(tab), Some(viewed)) => tab == viewed,
        _ => true,
    }
}

/// The perf mark a gesture leaves, or `None` where it is not a step.
///
/// **A pointer move is a stream**, one per frame at a mouse's speed, so it is
/// not marked; and a key's release is part of its press rather than a second
/// gesture (#2645).
fn gesture_mark(event: &forge_primitives::browser::BrowserInputEvent) -> Option<&'static str> {
    use forge_primitives::browser::{BrowserInputEvent, MouseAction};
    match event {
        // A pointer move is a stream, and a key's release is part of its
        // press: neither is a step of its own.
        BrowserInputEvent::Mouse { action: MouseAction::Move, .. }
        | BrowserInputEvent::Key { down: false, .. } => None,
        BrowserInputEvent::Mouse { action: MouseAction::Press, .. } => Some("mouse:press"),
        BrowserInputEvent::Mouse { action: MouseAction::Release, .. } => Some("mouse:release"),
        BrowserInputEvent::Wheel { .. } => Some("wheel"),
        BrowserInputEvent::Key { down: true, .. } => Some("key"),
        BrowserInputEvent::Text { .. } => Some("text"),
    }
}

/// Whether one browser refusal writes a line: **only a refused input can be
/// a burst** - a surface with no role is refused one per pointer move - so
/// its first is the record, while a refused take, attach or surface is one
/// event and always is.
fn refusal_is_recorded(what: &str, fresh: bool) -> bool {
    what != "browser_input" || fresh
}

/// **A chosen file's own name, from the path or URI the picker answered.**
/// A path is its basename; a URI's last segment is the fallback Android's
/// resolver has not already named.
fn local_name(path: &tauri_plugin_fs::FilePath) -> String {
    match path {
        tauri_plugin_fs::FilePath::Path(path) => path
            .file_name()
            .map_or_else(|| "file".to_owned(), |name| name.to_string_lossy().into_owned()),
        tauri_plugin_fs::FilePath::Url(url) => url
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .filter(|last| !last.is_empty())
            .map_or_else(|| "file".to_owned(), str::to_owned),
    }
}

/// Claim the one picker slot: `true` for the caller that may open a panel,
/// `false` for an ask that arrived while one is already open.
fn claim_picker(flag: &std::sync::atomic::AtomicBool) -> bool {
    !flag.swap(true, std::sync::atomic::Ordering::AcqRel)
}

/// Android's content resolver name for a picked URI, over the shell's own
/// plugin: the URI alone carries an opaque document id rather than the name.
#[cfg(target_os = "android")]
async fn android_uri_name(app: &tauri::AppHandle, uri: &str) -> Option<String> {
    use tauri::Manager as _;

    let handle = app.try_state::<crate::android::FileName<tauri::Wry>>()?;
    let name = handle
        .0
        .run_mobile_plugin_async::<String>("name", crate::android::UriArgs { uri: uri.to_owned() })
        .await
        .ok()?;
    (!name.is_empty()).then_some(name)
}

/// Whether another chosen file is past the answer's budget, decided from its
/// metadata so a huge file is never loaded to find out.
fn past_budget(files: usize, total: u64, known: Option<u64>) -> bool {
    files >= forge_primitives::browser::MAX_UPLOAD_FILES
        || known.is_some_and(|size| {
            total.saturating_add(size) > forge_primitives::browser::MAX_UPLOAD_BYTES
        })
}

/// Read at most one byte past the remaining budget, so the caller can tell a
/// file that fits from one that grew past it without reading the whole file.
fn read_within(reader: impl std::io::Read, remaining: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;

    let mut bytes = Vec::new();
    reader.take(remaining.saturating_add(1)).read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::socket::tests::stub;

    fn bridge() -> (Arc<Bridge>, mpsc::UnboundedReceiver<Emitted>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Bridge::new_fenced(None, tx), rx)
    }

    /// **No socket handle is a refusal, not a hang.** A dispatch with no
    /// connection to send it on answers the page rather than leaving it on a
    /// promise that can never settle (#2688).
    #[tokio::test]
    async fn a_bridge_with_no_socket_refuses_a_dispatch() {
        let (bridge, _rx) = bridge();
        let why = bridge
            .dispatch(json!({ "cancel": {} }), false)
            .await
            .expect_err("there is no socket to send on");
        assert_eq!(why, "the socket is not open");
    }

    /// **A dropped offer is not a failed save.** The alert's title says
    /// which it is: an offer the backlog dropped never reached a save door,
    /// and a write that failed keeps the words a person already knows. The
    /// AppKit call that shows the title needs a window, so this pins the
    /// decision the call makes and not the modal itself.
    #[test]
    fn a_dropped_download_does_not_claim_a_failed_save() {
        assert_eq!(
            refusal_title(true, Some(1)),
            "a download was dropped before it was read",
            "the dropped offer's own title",
        );
        assert_eq!(
            refusal_title(true, Some(3)),
            "downloads were dropped before they were read",
            "a counted loss is not titled as one loss",
        );
        assert_eq!(
            refusal_title(true, None),
            "a download was dropped before it was read",
            "an older server's drop keeps the title it always had",
        );
        assert_eq!(
            refusal_title(false, None),
            "the download was not saved",
            "and a genuine save failure keeps the words it had",
        );
    }

    /// **A gesture is marked where it leaves, and a pointer move is not a
    /// gesture**: it is one per frame at a mouse's speed, and one line per
    /// frame would drown the file the round trip is read from (#2645). A
    /// key's release is part of its press, not a second gesture.
    #[test]
    fn a_pointer_move_is_not_a_gesture_mark() {
        use forge_primitives::browser::{BrowserInputEvent, InputModifiers, MouseAction};

        let modifiers = InputModifiers::default();
        let mouse = |action| BrowserInputEvent::Mouse {
            action,
            x: 1.0,
            y: 2.0,
            button: 0,
            clicks: 1,
            modifiers,
        };
        assert_eq!(gesture_mark(&mouse(MouseAction::Press)), Some("mouse:press"));
        assert_eq!(gesture_mark(&mouse(MouseAction::Release)), Some("mouse:release"));
        assert_eq!(gesture_mark(&mouse(MouseAction::Move)), None, "a move is a stream");

        let key = |down| BrowserInputEvent::Key {
            down,
            key: "Enter".to_owned(),
            code: "Enter".to_owned(),
            windows_vk: 13,
            modifiers,
        };
        assert_eq!(gesture_mark(&key(true)), Some("key"));
        assert_eq!(gesture_mark(&key(false)), None, "a release is not a gesture of its own");

        assert_eq!(gesture_mark(&BrowserInputEvent::Text { text: "hi".to_owned() }), Some("text"),);
        assert_eq!(
            gesture_mark(&BrowserInputEvent::Wheel {
                x: 1.0,
                y: 2.0,
                delta_x: 0.0,
                delta_y: 40.0,
                modifiers,
            }),
            Some("wheel"),
        );
    }

    /// **The drop's count is the server's, under its own key.** A save carries
    /// no count, and a value that is not a number is not one.
    #[test]
    fn the_lost_count_is_read_from_the_drop_only() {
        assert_eq!(lost_of(&json!({ "lost": 3 })), Some(3), "the server counted them");
        assert_eq!(lost_of(&json!({})), None, "a save carries none");
        assert_eq!(lost_of(&json!({ "lost": "many" })), None, "a non-number is not a count");
    }

    /// **Only an explicit true marks a dropped offer.** The flag is what the
    /// shell reads off the message; an older server sends none, and a value
    /// that is not a bool is not a drop.
    #[test]
    fn only_an_explicit_true_marks_a_dropped_offer() {
        assert!(dropped_of(&json!({ "dropped": true })), "the server says so");
        assert!(!dropped_of(&json!({})), "an older server's message is a delivered save");
        assert!(!dropped_of(&json!({ "dropped": "yes" })), "a non-bool is not a drop");
    }

    /// **A drop is not logged as a refusal.** Triage that counts refusals
    /// must not grow when the backlog drops an offer.
    #[test]
    fn a_drop_has_its_own_event_name() {
        assert_eq!(download_event(true), "client_browser_download_dropped");
        assert_eq!(download_event(false), "client_browser_download_refused");
    }

    /// **A dropped frame's log line names its kind, variant and slot.** The
    /// ring's overflow warning is triaged from one line, so it carries the
    /// seat or subject the frame was for.
    #[test]
    fn describe_names_the_slot_or_subject_a_frame_carries() {
        let update = json!({
            "kind": "update",
            "update": { "notice": { "key": slot(), "id": "n1" } },
        });
        assert_eq!(
            describe(&update),
            "update notice (slot Busytools/forge/orchestrator)",
            "an update names its slot",
        );
        let patch = json!({ "kind": "patch", "subject": seat(), "data": {} });
        assert_eq!(describe(&patch), "patch (slot Busytools/forge/orchestrator)");
        let home = json!({ "kind": "snapshot", "subject": "home" });
        assert_eq!(describe(&home), "snapshot (subject home)");
        let board = json!({
            "kind": "snapshot",
            "subject": { "board": { "org": "Busytools", "name": "forge" } },
        });
        assert_eq!(describe(&board), "snapshot (subject board)");
        let plain = json!({ "kind": "something_new" });
        assert_eq!(describe(&plain), "something_new");
    }

    /// **A refused gesture is one line a second, not one a frame.** The
    /// server withholds the pointer moves; the shell can only rate-limit, so
    /// a burst of refusals is recorded by its first - and a suppressed call
    /// leaves the window where it was, or a steady stream would push it
    /// forward for ever and never record again.
    #[test]
    fn a_refusal_burst_is_recorded_once_a_second() {
        let (bridge, _rx) = bridge();
        let window = || *bridge.refusal_logged.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(bridge.refusal_is_new(), "the first refusal is the record");
        let kept = window().expect("the first refusal stamped the window");
        assert!(!bridge.refusal_is_new(), "the next in the same second is not");
        assert_eq!(window(), Some(kept), "and the suppressed call left the window alone");
        *bridge.refusal_logged.lock().unwrap_or_else(PoisonError::into_inner) = Some(
            Instant::now().checked_sub(Duration::from_millis(1_500)).expect("the clock has run"),
        );
        assert!(bridge.refusal_is_new(), "a later refusal is a new record");
    }

    /// **A refused take, attach or surface is never suppressed by a refused
    /// input's burst.** Only `browser_input` has a freshness to spend; every
    /// other refusal always writes its line.
    #[test]
    fn only_a_refused_input_can_be_a_burst() {
        assert!(refusal_is_recorded("browser_input", true), "the first of a burst");
        assert!(!refusal_is_recorded("browser_input", false), "the rest of it");
        assert!(refusal_is_recorded("browser_control", false), "a refused take always records");
        assert!(refusal_is_recorded("browser_control", true));
        assert!(refusal_is_recorded("browser_view", false), "a refused attach always records");
        assert!(refusal_is_recorded("browser_file_answer", false));
    }

    /// **The refusal line is the record the artifact carries**, so it is
    /// pinned through the frame path: a refused gesture writes it, a refused
    /// take writes its own without spending the input burst's window, and an
    /// error that is not the browser's writes nothing.
    #[test]
    fn a_refused_gesture_is_a_line_and_a_refused_take_costs_no_burst() {
        let _held = crate::log_capture::capture();
        let (bridge, _rx) = bridge();
        let refusal = |what: &str| {
            crate::log_capture::lines()
                .into_iter()
                .any(|line| line.contains("client_browser_refused") && line.contains(what))
        };

        deliver(
            &bridge,
            json!({ "kind": "error", "what": "browser_control", "why": "no browser attached" }),
        );
        assert!(refusal("browser_control"), "the refused take is a line");
        deliver(
            &bridge,
            json!({ "kind": "error", "what": "browser_input", "why": "not the controller" }),
        );
        assert!(
            refusal("browser_input"),
            "the refused input follows it, so the take spent no burst: {:?}",
            crate::log_capture::lines(),
        );

        let before = crate::log_capture::lines().len();
        deliver(&bridge, json!({ "kind": "error", "what": "subscribe", "why": "no such subject" }));
        assert_eq!(
            crate::log_capture::lines().len(),
            before,
            "an error that is not the browser's is not a refusal: {:?}",
            crate::log_capture::lines(),
        );
    }

    /// **The refusal debug lines spell a seat key with slashes, not the
    /// records' NUL separator.** A line carrying its raw key is unsearchable
    /// in `forge.log` for the slot it names.
    #[test]
    fn the_refusal_debug_lines_name_the_seat_with_slashes() {
        let _held = crate::log_capture::capture();
        let (bridge, _rx) = bridge();
        let key = records::subject_key(&seat());
        let id = bridge.lock().socket_id;
        {
            let mut state = bridge.lock();
            state.asks.insert(
                1,
                WireAsk { key: key.clone(), origin: AskOrigin::CatchUp, run: 0, folds: 0 },
            );
            state.asks.insert(
                2,
                WireAsk {
                    key: key.clone(),
                    origin: AskOrigin::Replacement { occupant: None },
                    run: 0,
                    folds: 0,
                },
            );
            state.asks.insert(
                3,
                WireAsk { key: key.clone(), origin: AskOrigin::CatchUp, run: 0, folds: 0 },
            );
        }
        bridge.socket_event(
            id,
            SocketEvent::Refused {
                key: key.clone(),
                why: RELEASED_BEFORE_ANSWER.to_owned(),
                ask: 1,
            },
        );
        bridge.socket_event(
            id,
            SocketEvent::Refused {
                key: key.clone(),
                why: RELEASED_BEFORE_ANSWER.to_owned(),
                ask: 2,
            },
        );
        bridge.socket_event(
            id,
            SocketEvent::Refused {
                key: key.clone(),
                why: RELEASED_BEFORE_ANSWER.to_owned(),
                ask: 99,
            },
        );
        bridge.socket_event(id, SocketEvent::Refused { key, why: "no".to_owned(), ask: 3 });
        let lines: Vec<String> = crate::log_capture::lines()
            .into_iter()
            .filter(|line| {
                line.contains("client_refusal_released") || line.contains("client_catch_up_refused")
            })
            .collect();
        assert!(lines.len() >= 4, "expected the four refusal lines: {lines:?}");
        for line in &lines {
            assert!(
                line.contains("Busytools/forge/orchestrator"),
                "the line names the slot with slashes: {line}",
            );
            assert!(!line.contains('\u{0}'), "the NUL separator leaked into the log: {line:?}");
        }
    }

    /// What a bridge's ask notices went to, so a test can see a trigger fire.
    #[derive(Default)]
    struct Recorded {
        notices: Mutex<Vec<(SessionSlot, crate::notify::AskKind)>>,
        waits: Mutex<Vec<crate::notify::WaitNotice>>,
    }

    impl Recorded {
        fn take(&self) -> Vec<(SessionSlot, crate::notify::AskKind)> {
            self.notices.lock().unwrap_or_else(PoisonError::into_inner).clone()
        }

        fn waits(&self) -> Vec<crate::notify::WaitNotice> {
            self.waits.lock().unwrap_or_else(PoisonError::into_inner).clone()
        }
    }

    impl Alerts for Recorded {
        fn raise(&self, seat: &SessionSlot, kind: crate::notify::AskKind) {
            self.notices.lock().unwrap_or_else(PoisonError::into_inner).push((seat.clone(), kind));
        }

        fn raise_wait(&self, notice: &crate::notify::WaitNotice) {
            self.waits.lock().unwrap_or_else(PoisonError::into_inner).push(notice.clone());
        }
    }

    /// A bridge that records its ask notices instead of raising them.
    fn bridge_recording() -> (Arc<Bridge>, mpsc::UnboundedReceiver<Emitted>, Arc<Recorded>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let recorded = Arc::new(Recorded::default());
        let bridge = Bridge::with_sink(
            None,
            EventSink::Fenced(tx),
            Some(Arc::clone(&recorded) as Arc<dyn Alerts>),
        );
        (bridge, rx, recorded)
    }

    /// The home subject's snapshot, carrying `data` as the roster.
    fn home_snapshot(data: Value) -> Value {
        let mut message = json!({ "kind": "snapshot", "subject": "home" });
        message["data"] = data;
        message
    }

    /// One home patch, carrying `data` as the fields that moved.
    fn home_patch(data: &Value) -> Value {
        json!({ "kind": "patch", "subject": "home", "data": data })
    }

    /// One seat's row carrying an ask.
    fn asking_row(label: &str, seq: u64) -> Value {
        json!({
            "slot": { "org": "Busytools", "project": "forge", "label": label },
            "pending": "question",
            "pending_depth": 1,
            "pending_seq": seq,
        })
    }

    /// Await the next event of a kind, skipping others. **Bounded**: an
    /// event that never comes fails the test in seconds rather than hanging
    /// it (and a mutant that stops an event has to DIE, not stall).
    async fn event(
        rx: &mut mpsc::UnboundedReceiver<Emitted>,
        want: impl Fn(&ClientEvent) -> bool,
    ) -> ClientEvent {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let tagged = tokio::time::timeout(left, rx.recv())
                .await
                .expect("an event within the bound")
                .expect("the bridge still feeding");
            if want(&tagged.event) {
                return tagged.event;
            }
        }
    }

    fn is_inbound() -> impl Fn(&ClientEvent) -> bool {
        |event| matches!(event, ClientEvent::Inbound(_))
    }

    /// Throw away what has already been emitted, so the next assertion reads
    /// only the burst it is about.
    fn drain(rx: &mut mpsc::UnboundedReceiver<Emitted>) {
        while rx.try_recv().is_ok() {}
    }

    /// Every snapshot subject emitted so far, in the order they went out. The
    /// bridge emits synchronously, so a burst is already queued when the call
    /// that made it returns.
    fn replayed(rx: &mut mpsc::UnboundedReceiver<Emitted>) -> Vec<Value> {
        let mut subjects = Vec::new();
        while let Ok(tagged) = rx.try_recv() {
            if let ClientEvent::Inbound(message) = tagged.event
                && message["kind"] == json!("snapshot")
            {
                subjects.push(message["subject"].clone());
            }
        }
        subjects
    }

    fn is_inbound_kind(kind: &'static str) -> impl Fn(&ClientEvent) -> bool {
        move |event| matches!(event, ClientEvent::Inbound(message) if message["kind"] == json!(kind))
    }

    /// Every frame the stub heard until the wire went quiet, for a test that
    /// counts reads rather than matching the next one. The socket writes on
    /// its own task, so a reading taken the instant a bridge call returns
    /// could miss the tail of the burst.
    async fn heard_quiet(server: &mut crate::socket::tests::Stub) -> Vec<Value> {
        let mut frames = Vec::new();
        loop {
            match tokio::time::timeout(Duration::from_millis(300), server.heard.recv()).await {
                Ok(Some(frame)) => frames.push(frame),
                Ok(None) | Err(_) => return frames,
            }
        }
    }

    /// Wait until the bridge takes another guard, so a spawned task's own
    /// guarded step has run. Reads the lock counter only: taking `bridge.lock()`
    /// here would count as the step it is waiting for.
    async fn past_lock(bridge: &Arc<Bridge>, before: u64) {
        for _ in 0..400 {
            if bridge.locks.load(Ordering::Relaxed) > before {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the spawned task never took its guard");
    }

    /// How many subscribe frames one subject carried: a refresh is an
    /// unsubscribe and a subscribe, so the subscribes count its reads. It
    /// counts frames rather than reads, but the two agree here: a subject
    /// two page readers hold is two subscribes and two reads, since the
    /// server answers each one with its own snapshot.
    fn reads_of(frames: &[Value], what: &Value) -> usize {
        frames
            .iter()
            .filter(|frame| frame["kind"] == json!("subscribe") && frame["what"] == *what)
            .count()
    }

    fn seat() -> Value {
        json!({ "session": { "org": "Busytools", "project": "forge", "label": "orchestrator" } })
    }

    /// The seat as `client_showing` carries it: the bare slot, not the
    /// subject a subscribe addresses.
    fn slot() -> Value {
        seat()["session"].clone()
    }

    /// Wait until the bridge's ask ledger holds an outstanding ask for
    /// `key`, returning the oldest (the server answers in ask order). The
    /// socket writes the subscribe on its own task, so the ask id reaches
    /// the ledger asynchronously; bounded so a missing ask fails fast.
    async fn wait_for_ask(bridge: &Arc<Bridge>, key: &str) -> u64 {
        for _ in 0..400 {
            if let Some(ask) = oldest_ask(&bridge.lock().asks, key) {
                return ask;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("no outstanding ask for {}", key_name(key));
    }

    /// One frame in, driven where it lands rather than through the stub: the
    /// socket's own receive loop is `socket.rs`'s tested ground, and a test
    /// here is about what the bridge does with a frame.
    ///
    /// **A seat snapshot is answered the way the wire answers it**: stamped
    /// with the ask id its subject's subscribe carried, waited for because
    /// the socket writes the subscribe on its own task. A test that names
    /// its own ask, or a non-seat snapshot, is delivered as given.
    async fn sent(bridge: &Arc<Bridge>, mut message: Value) {
        if message.get("kind").and_then(Value::as_str) == Some("snapshot")
            && message.get("ask").is_none()
            && let Some(subject) = message.get("subject")
        {
            let key = records::subject_key(subject);
            if subject.get("session").is_some() {
                let ask = wait_for_ask(bridge, &key).await;
                message["ask"] = json!(ask);
            } else if let Some(ask) = oldest_ask(&bridge.lock().asks, &key) {
                message["ask"] = json!(ask);
            }
        }
        deliver(bridge, message);
    }

    /// Deliver one frame to the bridge synchronously. The log-capture tests
    /// call this directly so no capture guard is held across an await point.
    fn deliver(bridge: &Arc<Bridge>, message: Value) {
        let bytes = serde_json::to_string(&message).map_or(0, |text| text.len());
        let id = bridge.lock().socket_id;
        bridge.socket_event(id, SocketEvent::Message { value: message, bytes, parse_ms: 0.5 });
    }

    /// Park the page: nothing has heartbeated for longer than `FRESH_MS`.
    fn park(bridge: &Arc<Bridge>) {
        bridge.lock().last_beat = Some(
            Instant::now()
                .checked_sub(Duration::from_millis(FRESH_MS + 1_000))
                .expect("the clock has run"),
        );
    }

    /// Wait until the socket is up, so a stub push lands on a connection that
    /// is really there - the broadcast does not replay.
    async fn connected(bridge: &Arc<Bridge>) {
        for _ in 0..300 {
            if bridge.lock().status == "open" {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the socket never opened");
    }

    fn snapshot(data: Value) -> Value {
        let mut message = json!({ "kind": "snapshot", "subject": seat() });
        message["data"] = data;
        message
    }

    /// A seat record whose conversation serializes to exactly `len` bytes:
    /// one turn, one message, the text padded to size. The counter and
    /// `Value::to_string` write the same compact JSON, so the size is exact.
    fn conversation_of(len: usize) -> Value {
        let mut record = json!({
            "header": { "context": { "percent": 0.1 } },
            "conversation": {
                "turns": [{
                    "key": "t1",
                    "messages": [{
                        "type": "user",
                        "uuid": "u1",
                        "message": {
                            "role": "user",
                            "content": [{ "type": "text", "text": "" }],
                        },
                    }],
                }],
                "cursor": "7",
            },
        });
        let empty = record["conversation"].to_string().len();
        let pad = len.saturating_sub(empty);
        record["conversation"]["turns"][0]["messages"][0]["message"]["content"][0]["text"] =
            json!("x".repeat(pad));
        record
    }

    fn context_usage(percentage: f64) -> Value {
        json!({
            "kind": "update",
            "update": { "context_usage_snapshot": { "percentage": percentage, "key": seat()["session"] } },
        })
    }

    /// Every frame reaches the page as itself, an unknown kind included
    /// (rule 25) - and the record takes it as well.
    #[tokio::test]
    async fn a_frame_reaches_the_page_as_itself() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        sent(&bridge, json!({ "kind": "greeting", "version": 8 })).await;
        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(json!({ "header": { "turn_in_flight": false } }))).await;
        let caught = event(&mut rx, is_inbound_kind("snapshot")).await;
        assert!(matches!(caught, ClientEvent::Inbound(_)));
        // **A forwarded snapshot carries its frame facts beside it (#2513).**
        let ClientEvent::Framed { subject, bytes, parse_ms, kind } =
            event(&mut rx, |event| matches!(event, ClientEvent::Framed { .. })).await
        else {
            unreachable!("filtered to framed");
        };
        assert_eq!(subject, seat(), "the facts belong to the frame's subject");
        assert!(bytes > 0, "and carry its own length");
        assert_eq!(parse_ms, 0.5, "and the parse the shell took");
        assert_eq!(kind, "snapshot", "and the kind the frame carried");
        sent(&bridge, json!({ "kind": "something_new", "payload": { "a": 1 } })).await;
        let ClientEvent::Inbound(seen) = event(&mut rx, is_inbound()).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(seen["kind"], "something_new");
        assert_eq!(seen["payload"]["a"], json!(1));
    }

    /// **A page's own answer is forwarded with the ask id it answers and the
    /// `page` provenance, carrying its freshness verdict.** The wire ask
    /// stays on the frame so the page's mark matches it; the removed
    /// `reconciled`/`restarted` markers are gone.
    #[tokio::test]
    async fn a_page_ask_answer_is_forwarded_with_its_ask_and_page_provenance() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.heartbeat(Some(true));
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        let key = records::subject_key(&seat());
        let ask = oldest_ask(&bridge.lock().asks, &key).expect("the page's ask is in the ledger");
        sent(
            &bridge,
            snapshot(json!({
                "header": {
                    "session_id": "occ",
                    "seq": 5,
                    "context": { "percent": 0.1 },
                },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        let ClientEvent::Inbound(first) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(first["ask"], json!(ask), "the page's ask is echoed: {first}");
        assert_eq!(first["provenance"]["kind"], json!("page"), "stamped page: {first}");
        assert_eq!(
            first["provenance"]["fresh"],
            json!(true),
            "a current page answer carries its freshness verdict: {first}",
        );
        assert!(first.get("reconciled").is_none(), "no removed marker rides it: {first}");
        assert!(first.get("restarted").is_none(), "no removed marker rides it: {first}");
        assert!(!bridge.lock().asks.contains_key(&ask), "the answer takes its ask off the ledger");
    }

    /// **A shell replacement read's answer is marked `replacement` and
    /// `fresh`, naming the occupant it was asked for.** A numbered seal folds
    /// and starts a new run; the shell's read for the occupant the seal names
    /// answers fresh, and the record adopts it.
    #[tokio::test]
    async fn a_replacement_read_answer_is_marked_replacement_and_fresh() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;

        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 2,
                "span": 1,
                "update": { "connected": { "key": slot(), "session_id": "occ-2" } },
            }),
        )
        .await;
        let key = records::subject_key(&seat());
        let replacement_ask = oldest_ask(&bridge.lock().asks, &key)
            .expect("the replacement read's ask is in the ledger");
        {
            let state = bridge.lock();
            assert!(
                matches!(
                    state.asks.get(&replacement_ask).map(|wire| &wire.origin),
                    Some(AskOrigin::Replacement { occupant })
                        if occupant.as_deref() == Some("occ-2")
                ),
                "the seal asked for its occupant",
            );
            assert_eq!(
                state.runs.get(&key).copied().unwrap_or(0),
                1,
                "the numbered seal bumped the run",
            );
        }
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ-2", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        let ClientEvent::Inbound(replaced) = event(&mut rx, is_inbound_kind("snapshot")).await
        else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(replaced["ask"], json!(replacement_ask), "the replacement ask is answered");
        assert_eq!(replaced["provenance"]["kind"], json!("replacement"));
        assert_eq!(replaced["provenance"]["fresh"], json!(true), "current: {replaced}");
        assert_eq!(replaced["provenance"]["occupant"], json!("occ-2"));
        let state = bridge.lock();
        let record = state.records.read(&key).expect("held").expect("record");
        assert_eq!(
            record["header"]["session_id"],
            json!("occ-2"),
            "the fresh answer was adopted: {record}",
        );
        assert_eq!(
            state.runs.get(&key).copied().unwrap_or(0),
            2,
            "the fresh epoch change bumped the run again",
        );
    }

    /// **A shell replacement answer behind folded frames is stale.** Frames
    /// folded past the answer's own count after the ask was issued make the
    /// answer outrun: it is forwarded `fresh: false`, and the folded record
    /// keeps its own count and frames.
    #[tokio::test]
    async fn a_replacement_answer_behind_folded_frames_is_stale() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": {
                    "session_id": "occ",
                    "seq": 5,
                    "context": { "percent": 0.1 },
                },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;

        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 6,
                "span": 1,
                "update": { "session_replaced": { "key": slot(), "session_id": "occ" } },
            }),
        )
        .await;
        let key = records::subject_key(&seat());
        let replacement_ask = oldest_ask(&bridge.lock().asks, &key)
            .expect("the replacement read's ask is in the ledger");
        // Frames fold past the answer's own count after the ask was issued.
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 7,
                "span": 2,
                "update": { "context_usage_snapshot": { "percentage": 0.5, "key": slot() } },
            }),
        )
        .await;
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 6 },
                "conversation": { "turns": ["stale"] },
            })),
        )
        .await;
        let ClientEvent::Inbound(stale) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(stale["ask"], json!(replacement_ask));
        assert_eq!(stale["provenance"]["kind"], json!("replacement"));
        assert_eq!(
            stale["provenance"]["fresh"],
            json!(false),
            "folded frames outran the answer: {stale}",
        );
        let guard = bridge.lock();
        let record = guard.records.read(&key).expect("held").expect("record");
        assert_eq!(
            record["header"]["seq"],
            json!(9),
            "the folded record keeps its own count: {record}",
        );
        assert_eq!(
            record["header"]["context"]["percent"],
            json!(0.5),
            "and its folded frame: {record}",
        );
    }

    /// **The parked return's folded record is marked `handoff` with no ask.**
    /// The shell folded the record itself, so there is no wire ask on it and
    /// no removed marker.
    #[tokio::test]
    async fn a_catch_up_handoff_is_marked_handoff() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let ClientEvent::Inbound(handed) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(
            handed["provenance"]["kind"],
            json!("handoff"),
            "the hand-off is marked: {handed}",
        );
        assert!(handed.get("ask").is_none(), "the folded record answers no ask: {handed}");
        assert!(handed.get("reconciled").is_none(), "no removed marker rides it: {handed}");
        assert!(handed.get("restarted").is_none(), "no removed marker rides it: {handed}");
    }

    /// **A released sentence spends no page ask and clears no owed
    /// replacement.** Two page asks are in flight; the released sentence for
    /// the first emits `AskLost` for that ask only, leaves the second
    /// outstanding, leaves the owed replacement standing, and the catch-up
    /// joins the outstanding page ask instead of reading the seat again.
    #[tokio::test]
    async fn a_released_sentence_spends_no_page_ask() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;

        bridge.subscribe(seat(), true, false);
        bridge.subscribe(seat(), true, false);
        let key = records::subject_key(&seat());
        let mut asks: Vec<u64> = bridge
            .lock()
            .asks
            .iter()
            .filter(|(_, wire)| wire.key == key && matches!(wire.origin, AskOrigin::Page))
            .map(|(ask, _)| *ask)
            .collect();
        asks.sort_unstable();
        assert_eq!(asks.len(), 2, "precondition: two page asks are out");
        let (released, kept) = (asks[0], asks[1]);
        let crossed = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&crossed, &seat()), 2, "precondition: both asks crossed");

        // A REPLACES frame arrives while the page's asks are in flight: the
        // replacement is owed, not asked over the in-flight reads.
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": { "session_replaced": { "key": slot(), "session_id": "occ-2" } },
            }),
        )
        .await;
        drain(&mut rx);
        assert_eq!(
            bridge.lock().held.get(&key).and_then(|watch| watch.replace_owed.clone()),
            Some(Some("occ-2".to_owned())),
            "the replacement waits for the in-flight read's answer",
        );
        let extra = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&extra, &seat()), 0, "no read superseded the page's asks: {extra:?}");

        // The released sentence names the first ask only.
        let id = bridge.lock().socket_id;
        bridge.socket_event(
            id,
            SocketEvent::Refused {
                key: key.clone(),
                why: RELEASED_BEFORE_ANSWER.to_owned(),
                ask: released,
            },
        );
        let mut lost = Vec::new();
        let mut refused = false;
        while let Ok(tagged) = rx.try_recv() {
            match tagged.event {
                ClientEvent::AskLost { ask, kind, .. } => lost.push((ask, kind)),
                ClientEvent::Refused { .. } => refused = true,
                _ => {}
            }
        }
        assert!(!refused, "the released sentence draws no refusal on the page");
        assert_eq!(lost, vec![(released, "subscribe")], "only the released ask is lost");
        {
            let state = bridge.lock();
            assert!(state.asks.contains_key(&kept), "the other page ask stays outstanding");
            assert!(!state.asks.contains_key(&released), "the released ask left the ledger");
            assert_eq!(
                state.held.get(&key).and_then(|watch| watch.replace_owed.clone()),
                Some(Some("occ-2".to_owned())),
                "the owed replacement survives the released sentence",
            );
        }

        // A later reconcile joins the outstanding page ask: no duplicate read.
        park(&bridge);
        bridge.heartbeat(Some(true));
        let reconcile = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&reconcile, &seat()),
            0,
            "the catch-up joins the page's ask: {reconcile:?}",
        );

        // The kept page ask's answer lands; the owed replacement is asked now.
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 2 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        let ClientEvent::Inbound(answer) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(answer["ask"], json!(kept), "the kept page ask is answered");
        assert_eq!(answer["provenance"]["kind"], json!("page"));
        let after = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&after, &seat()), 1, "the owed replacement read went: {after:?}");
        let replacement_ask =
            oldest_ask(&bridge.lock().asks, &key).expect("the replacement ask is in the ledger");
        assert!(
            matches!(
                bridge.lock().asks.get(&replacement_ask).map(|wire| &wire.origin),
                Some(AskOrigin::Replacement { occupant })
                    if occupant.as_deref() == Some("occ-2")
            ),
            "for the owed occupant",
        );
    }

    /// **The folded record keeps its own record on a stale answer and adopts
    /// a fresh one.** A stale shell answer leaves the folded count and frames
    /// in place (taking only the read-only slices); a later fresh page answer
    /// replaces the record whole.
    #[tokio::test]
    async fn the_folded_record_keeps_its_own_record_on_a_stale_answer() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": {
                    "session_id": "occ",
                    "seq": 5,
                    "context": { "percent": 0.1 },
                },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;

        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 6,
                "span": 1,
                "update": { "session_replaced": { "key": slot(), "session_id": "occ" } },
            }),
        )
        .await;
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 7,
                "span": 2,
                "update": { "context_usage_snapshot": { "percentage": 0.5, "key": slot() } },
            }),
        )
        .await;
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 6 },
                "conversation": { "turns": ["stale"] },
                "diff": { "fresh": true },
            })),
        )
        .await;
        let ClientEvent::Inbound(stale) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(stale["provenance"]["fresh"], json!(false), "the answer is stale");
        let key = records::subject_key(&seat());
        {
            let guard = bridge.lock();
            let record = guard.records.read(&key).expect("held").expect("record");
            assert_eq!(record["header"]["seq"], json!(9), "the folded count stands: {record}");
            assert_eq!(
                record["conversation"]["turns"],
                json!([]),
                "the folded conversation stands: {record}",
            );
            assert_eq!(
                record["diff"],
                json!({ "fresh": true }),
                "the read-only diff slice was taken: {record}",
            );
        }

        // A fresh page answer replaces the record whole.
        bridge.subscribe(seat(), true, false);
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 12 },
                "conversation": { "turns": ["fresh"] },
                "diff": { "fresh": false },
            })),
        )
        .await;
        let ClientEvent::Inbound(fresh) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(fresh["provenance"]["kind"], json!("page"));
        let guard = bridge.lock();
        let record = guard.records.read(&key).expect("held").expect("record");
        assert_eq!(record["header"]["seq"], json!(12), "the fresh answer was adopted: {record}");
        assert_eq!(
            record["conversation"]["turns"],
            json!(["fresh"]),
            "whole, not merged: {record}",
        );
        assert_eq!(record["diff"], json!({ "fresh": false }));
    }

    /// **A page answer outrun by folded frames is stale too.** Frames folded
    /// past an outstanding page ask's answer keep the folded record on a
    /// same-epoch reply, absorb only the read-only slices and bump no run; the
    /// frame still crosses with `page` provenance, now carrying `fresh: false`
    /// so the page store does not seed from it, while the page's own mark
    /// still matches it. A normal page answer is still adopted.
    #[tokio::test]
    async fn a_page_answer_behind_folded_frames_keeps_the_folded_record() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": {
                    "session_id": "occ",
                    "seq": 5,
                    "context": { "percent": 0.1 },
                },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        let key = records::subject_key(&seat());

        // A page ask is outstanding when frames fold past its answer's count.
        bridge.subscribe(seat(), true, false);
        let page_ask = wait_for_ask(&bridge, &key).await;
        let run_before = bridge.lock().runs.get(&key).copied().unwrap_or(0);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 6,
                "span": 2,
                "update": { "context_usage_snapshot": { "percentage": 0.5, "key": slot() } },
            }),
        )
        .await;
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 6 },
                "conversation": { "turns": ["stale"] },
                "diff": { "fresh": true },
            })),
        )
        .await;
        let ClientEvent::Inbound(stale) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(stale["ask"], json!(page_ask));
        assert_eq!(stale["provenance"]["kind"], json!("page"));
        assert_eq!(
            stale["provenance"]["fresh"],
            json!(false),
            "a stale page answer carries its verdict: {stale}",
        );
        {
            let guard = bridge.lock();
            let record = guard.records.read(&key).expect("held").expect("record");
            assert_eq!(record["header"]["seq"], json!(8), "the folded count stands: {record}");
            assert_eq!(
                record["conversation"]["turns"],
                json!([]),
                "the folded conversation stands: {record}",
            );
            assert_eq!(
                record["header"]["context"]["percent"],
                json!(0.5),
                "the folded frame stands: {record}",
            );
            assert_eq!(
                record["diff"],
                json!({ "fresh": true }),
                "the read-only slice was taken: {record}",
            );
            assert_eq!(
                guard.runs.get(&key).copied().unwrap_or(0),
                run_before,
                "the lowering answer bumped the run",
            );
        }

        // A normal page answer is still adopted whole.
        bridge.subscribe(seat(), true, false);
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 12 },
                "conversation": { "turns": ["fresh"] },
                "diff": { "fresh": false },
            })),
        )
        .await;
        let ClientEvent::Inbound(fresh) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(fresh["provenance"]["kind"], json!("page"));
        let guard = bridge.lock();
        let record = guard.records.read(&key).expect("held").expect("record");
        assert_eq!(record["header"]["seq"], json!(12), "the fresh answer was adopted: {record}");
        assert_eq!(
            record["conversation"]["turns"],
            json!(["fresh"]),
            "whole, not merged: {record}",
        );
    }

    /// **A shell answer whose ask's run moved is stale even when no frame
    /// outran it.** A numbered seal bumps the run with the folded count
    /// untouched; the replacement answer then answers `fresh: false` and the
    /// folded record is kept.
    #[tokio::test]
    async fn a_shell_answer_after_a_run_bump_is_stale() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": {
                    "session_id": "occ",
                    "seq": 5,
                    "context": { "percent": 0.1 },
                },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        let key = records::subject_key(&seat());

        // A numbered seal issues the shell's replacement read (run 1).
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 6,
                "span": 1,
                "update": { "session_replaced": { "key": slot(), "session_id": "occ" } },
            }),
        )
        .await;
        let replacement_ask = wait_for_ask(&bridge, &key).await;
        let _ = heard_quiet(&mut server).await;
        // A second numbered seal moves the run without folding a frame.
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 7,
                "span": 1,
                "update": { "connected": { "key": slot(), "session_id": "occ" } },
            }),
        )
        .await;
        {
            let state = bridge.lock();
            assert_eq!(state.runs.get(&key).copied().unwrap_or(0), 2, "the seal bumped the run");
            assert!(
                matches!(
                    state.asks.get(&replacement_ask).map(|wire| &wire.origin),
                    Some(AskOrigin::Replacement { .. })
                ),
                "the replacement read is still outstanding",
            );
            assert_eq!(state.records.moved(&key), 0, "no frame folded past the ask");
        }
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 6 },
                "conversation": { "turns": ["stale"] },
            })),
        )
        .await;
        let ClientEvent::Inbound(stale) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(stale["ask"], json!(replacement_ask));
        assert_eq!(stale["provenance"]["kind"], json!("replacement"));
        assert_eq!(
            stale["provenance"]["fresh"],
            json!(false),
            "the moved run marked the answer stale: {stale}",
        );
        let record = bridge.lock().records.read(&key).expect("held").expect("record").clone();
        assert_eq!(record["header"]["seq"], json!(5), "the folded record kept its count: {record}");
        assert_eq!(
            record["conversation"]["turns"],
            json!([]),
            "the folded record kept its frames: {record}",
        );
    }

    /// **A same-epoch lowering with no folds since the ask is a server
    /// restart and fresh.** The record falls from seq 5 to seq 1 under the
    /// same occupant while no frame moved the fold; the answer is adopted
    /// whole and bumps the run, rather than being kept as stale.
    #[tokio::test]
    async fn a_same_epoch_lowering_with_no_folds_is_fresh() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.heartbeat(Some(true));
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 5, "context": { "percent": 0.1 } },
                "conversation": { "turns": ["before"] },
            })),
        )
        .await;
        drain(&mut rx);
        let key = records::subject_key(&seat());

        // A page ask after the seed, with no frames folded since.
        bridge.subscribe(seat(), true, false);
        let ask = wait_for_ask(&bridge, &key).await;
        {
            let state = bridge.lock();
            let wire = state.asks.get(&ask).expect("the ask is recorded at issue");
            assert_eq!(wire.run, state.runs.get(&key).copied().unwrap_or(0), "same run");
            assert_eq!(wire.folds, state.records.moved(&key), "no folds since the ask");
        }
        // A same-epoch answer that lowered the count is a server restart: fresh.
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1 },
                "conversation": { "turns": ["restarted"] },
            })),
        )
        .await;
        let ClientEvent::Inbound(fresh) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound")
        };
        assert_eq!(fresh["ask"], json!(ask));
        assert_eq!(fresh["provenance"]["kind"], json!("page"));
        assert_eq!(
            fresh["provenance"]["fresh"],
            json!(true),
            "a same-epoch lowering with no folds since the ask is a restart, not stale: {fresh}",
        );
        let state = bridge.lock();
        let record = state.records.read(&key).expect("held").expect("record");
        assert_eq!(record["header"]["seq"], json!(1), "the restarted record was adopted: {record}");
        assert_eq!(record["conversation"]["turns"], json!(["restarted"]), "whole: {record}");
        assert_eq!(
            state.runs.get(&key).copied().unwrap_or(0),
            1,
            "the restarted run moved the generation",
        );
    }

    /// **A seq-less seal resets nothing.** A parked seal crosses unnumbered
    /// and resets the run through the anchors and the hand-off; an unnumbered
    /// seal delivered live leaves the seat's run generation alone.
    #[tokio::test]
    async fn a_seq_less_seal_does_not_bump_the_run() {
        let (bridge, _rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.heartbeat(Some(true));
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ-a", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        let key = records::subject_key(&seat());
        let _ = heard_quiet(&mut server).await;
        let before = bridge.lock().runs.get(&key).copied().unwrap_or(0);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": { "session_replaced": { "key": slot(), "session_id": "occ-b" } },
            }),
        )
        .await;
        assert_eq!(
            bridge.lock().runs.get(&key).copied().unwrap_or(0),
            before,
            "a seq-less seal bumped the run",
        );
    }

    /// **The forward half runs under a state guard the caller holds.** The
    /// update arm folds the record and forwards the frame under one lock, so
    /// no visible beat can emit anchors between them; this pins the helper
    /// the arm calls and its emit-under-guard contract.
    #[test]
    fn forward_locked_emits_under_the_guard_its_caller_holds() {
        let (bridge, mut rx) = bridge();
        bridge.heartbeat(Some(true));
        let message = json!({
            "kind": "update",
            "seq": 4,
            "update": {
                "context_usage_snapshot": { "percentage": 0.5, "key": seat()["session"] },
            },
        });
        let mut state = bridge.lock();
        state
            .records
            .snapshot(&seat(), json!({ "header": { "seq": 1 }, "conversation": { "turns": [] } }));
        bridge.forward_locked(&mut state, message, None);
        drop(state);
        let inbound = inbound_frames(&mut rx);
        assert_eq!(inbound.len(), 1, "the held guard still forwards the frame: {inbound:?}");
        assert_eq!(inbound[0]["update"]["context_usage_snapshot"]["percentage"], json!(0.5),);
    }

    /// **The update and repair arms fold and forward under ONE state guard.**
    /// A per-bridge acquisition counter pins that each arm takes the lock
    /// once for the whole fold-and-forward section: dropping the guard before
    /// forwarding would buy a second acquisition and trip this.
    #[test]
    fn the_update_and_repair_arms_fold_and_forward_under_one_guard() {
        let (bridge, mut rx) = bridge();
        bridge.heartbeat(Some(true));
        let update = json!({
            "kind": "update",
            "seq": 2,
            "span": 1,
            "update": {
                "context_usage_snapshot": { "percentage": 0.5, "key": seat()["session"] },
            },
        });
        let id = bridge.lock().socket_id;
        let before = bridge.locks.load(Ordering::Relaxed);
        bridge.message(id, update, 0, 0.0);
        assert_eq!(
            bridge.locks.load(Ordering::Relaxed) - before,
            1,
            "the update arm folds and forwards under one guard",
        );
        let inbound = inbound_frames(&mut rx);
        assert_eq!(inbound.len(), 1, "the update is forwarded: {inbound:?}");

        let repair = json!({
            "kind": "seat_frames",
            "slot": slot(),
            "epoch": "occ",
            "frames": [{
                "seq": 2,
                "update": {
                    "notice": {
                        "key": seat()["session"],
                        "id": "n1",
                        "severity": "info",
                        "text": "one",
                    },
                },
            }],
        });
        let before = bridge.locks.load(Ordering::Relaxed);
        bridge.message(id, repair, 0, 0.0);
        assert_eq!(
            bridge.locks.load(Ordering::Relaxed) - before,
            1,
            "the repair arm folds and forwards under one guard",
        );
        let inbound = inbound_frames(&mut rx);
        assert_eq!(inbound.len(), 1, "the repair is forwarded: {inbound:?}");
        assert_eq!(inbound[0]["kind"], json!("seat_frames"));
    }

    /// **The socket's liveness beat reaches the page as `Alive`**, while the
    /// page is awake: it is the word that keeps an idle link from looking
    /// quiet. **A parked page hears nothing** - its clock restarts when it
    /// wakes, and a beat that passed says nothing the records could rebuild.
    #[tokio::test]
    async fn the_liveness_beat_reaches_an_awake_page_and_not_a_parked_one() {
        let (bridge, mut rx) = bridge();
        let id = bridge.lock().socket_id;
        // An awake page is a freshly beating one; the beat only speaks while
        // the page's own pulse is fresh.
        bridge.heartbeat(Some(true));
        bridge.socket_event(id, SocketEvent::Alive);
        assert!(
            matches!(
                event(&mut rx, |event| matches!(event, ClientEvent::Alive)).await,
                ClientEvent::Alive
            ),
            "an awake page was not told the link carried bytes",
        );

        park(&bridge);
        drain(&mut rx);
        bridge.socket_event(id, SocketEvent::Alive);
        assert!(rx.try_recv().is_err(), "a parked page was told the link was alive");

        // **A hidden page is parked too**, even with a pulse a reconnect just
        // stamped: the beat is a draw-path word, and a page that draws none
        // has nothing to read it.
        bridge.heartbeat(Some(false));
        bridge.socket_event(id, SocketEvent::Alive);
        assert!(rx.try_recv().is_err(), "a hidden page was told the link was alive");
    }

    /// **In-flight bytes reach the page as `Progress`, under the same parked
    /// gate as `Alive`.** The page's read bound is five seconds; a stamp
    /// delivered on wake would say the bytes crossed then.
    #[tokio::test]
    async fn byte_progress_reaches_an_awake_page_and_not_a_parked_one() {
        let (bridge, mut rx) = bridge();
        let id = bridge.lock().socket_id;
        bridge.heartbeat(Some(true));
        bridge.socket_event(id, SocketEvent::Progress);
        assert!(
            matches!(
                event(&mut rx, |event| matches!(event, ClientEvent::Progress)).await,
                ClientEvent::Progress
            ),
            "an awake page was not told bytes were moving",
        );

        park(&bridge);
        drain(&mut rx);
        bridge.socket_event(id, SocketEvent::Progress);
        assert!(rx.try_recv().is_err(), "a parked page was told bytes were moving");

        // **A hidden page is parked too**, exactly as for `Alive`.
        bridge.heartbeat(Some(false));
        bridge.socket_event(id, SocketEvent::Progress);
        assert!(rx.try_recv().is_err(), "a hidden page was told bytes were moving");
    }

    /// **The desktop shell's own subscribe frame carries the review scope.**
    /// The page's review open reaches the server through this frame; a Bridge
    /// that dropped the flag while keeping its own bookkeeping right would
    /// leave every desktop review read ordinary.
    #[tokio::test]
    async fn the_bridge_subscribe_frame_carries_the_review_scope() {
        let mut stub = stub().await;
        let (bridge, _rx) = bridge();
        bridge.connect(stub.url.clone());
        connected(&bridge).await;

        bridge.subscribe(seat(), false, true);
        let frame = stub.heard_until(|value| value["kind"] == "subscribe").await;
        assert_eq!(frame["what"], seat(), "the seat's subscribe went");
        assert_eq!(frame["review"], json!(true), "carrying the page's review scope");
    }

    /// **The review scope crosses the Bridge, not only the socket.** The
    /// page's first read, a relink and the read bound's retry all come
    /// through these calls, so a Bridge that dropped the flag would turn them
    /// into ordinary reads while every socket test stayed green.
    #[tokio::test]
    async fn the_review_scope_survives_every_bridge_ask() {
        let (bridge, _rx) = bridge();
        let key = crate::records::subject_key(&seat());
        let review =
            |bridge: &Arc<Bridge>| bridge.lock().held.get(&key).is_some_and(|watch| watch.review);

        bridge.subscribe(seat(), true, true);
        assert!(review(&bridge), "a subscribe carries the page's scope");

        // The bound's retry says nothing and must keep the held scope.
        bridge.refresh(&seat(), None);
        assert!(review(&bridge), "a scopeless refresh keeps the held scope");

        // The page lets the seat go: the declaration crosses without an ask.
        bridge.declare(seat(), false);
        assert!(!review(&bridge), "a declaration takes it back");
        bridge.refresh(&seat(), None);
        assert!(!review(&bridge), "and the unscoped re-ask uses it");

        // A relink states its own scope, which is the one a reconnect re-asks.
        bridge.relist(seat(), true, false);
        assert!(!review(&bridge), "a relist's own scope wins");
        bridge.relist(seat(), true, true);
        assert!(review(&bridge), "and raises it again");
    }

    /// A parked page's frames stop being emitted (the records still take
    /// them), and the first heartbeat after the spell answers the seat the
    /// page is drawing with the catch-up: the held record as its own snapshot,
    /// and the newest page its conversation makes.
    #[tokio::test]
    async fn a_parked_spell_reconciles_from_the_records() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "context": { "percent": 0.1 } },
                "conversation": {
                    "turns": [{ "key": "t1", "messages": [] }],
                    "cursor": "7",
                },
            })),
        )
        .await;
        event(&mut rx, is_inbound()).await;
        // The snapshot's frame facts ride beside it; drain them so the
        // park's own silence is the thing the assertion reads.
        let _ = event(&mut rx, |event| matches!(event, ClientEvent::Framed { .. })).await;
        // The page goes away: its heartbeat stops, and the next frame is
        // counted rather than emitted - but the record still takes it.
        park(&bridge);
        sent(&bridge, context_usage(0.5)).await;
        assert_eq!(bridge.lock().suppressed, 1, "the frame was counted, not forwarded");
        assert!(rx.try_recv().is_err(), "nothing was emitted while the page was away");
        // The page comes back: the heartbeat hands the park's stream-only
        // frames over first, then the records.
        bridge.heartbeat(Some(true));
        let caught = event(&mut rx, is_inbound_kind("snapshot")).await;
        let ClientEvent::Inbound(caught) = caught else { unreachable!("filtered to inbound") };
        assert_eq!(caught["subject"], seat(), "the record goes back under its own subject");
        assert_eq!(
            caught["data"]["header"]["context"]["percent"],
            json!(0.5),
            "the record folded the frame the page missed"
        );
        // **The record's own page rides the snapshot, and only the snapshot.**
        // The catch-up is one event: a second `page` carrying the same turns
        // is a second parse and a second copy of every message on the page.
        assert_eq!(
            caught["provenance"]["kind"],
            json!("handoff"),
            "the snapshot says it is the hand-off"
        );
        assert_eq!(
            caught["data"]["conversation"]["cursor"],
            json!("7"),
            "the record's own handle rides it"
        );
        assert_eq!(caught["data"]["conversation"]["turns"][0]["key"], json!("t1"));
        // **The catch-up carries its frame facts too (#2513).** Without them
        // the page's byte counters miss the read and its last-snapshot time
        // stays behind.
        let ClientEvent::Framed { subject, bytes, parse_ms, kind } =
            event(&mut rx, |event| matches!(event, ClientEvent::Framed { .. })).await
        else {
            unreachable!("filtered to framed");
        };
        assert_eq!(subject, seat(), "the catch-up's facts belong to its subject");
        assert!(bytes > 0, "and carry its own length");
        assert_eq!(parse_ms, 0.0, "nothing re-parses the record's copy");
        assert_eq!(kind, "snapshot", "the hand-off is the record, which is a snapshot");
        assert!(rx.try_recv().is_err(), "and no second event repeats the record's conversation");
        assert_eq!(bridge.lock().suppressed, 0, "the spell is spent");
    }

    /// **A frame says what it is, and a page answer is not silent** (row
    /// 193d9eac): the page's perf log called every framed message a
    /// `snapshot`, so a `patch` (a whole-field delta, often the branch diff)
    /// read as a whole read - and a trimmed seat's `page` answer carried no
    /// facts at all, so its ~1 MB parse was invisible. Both now carry their
    /// kind beside the bytes and the parse.
    #[tokio::test]
    async fn a_forwarded_frame_carries_its_kind() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        // A page names its seat by `conversation`, not `subject`: the server
        // sends the bare slot, and the shell wraps it into the canonical
        // subject the log names a session by.
        sent(
            &bridge,
            json!({ "kind": "page", "conversation": slot(), "turns": [], "cursor": null }),
        )
        .await;
        let ClientEvent::Inbound(seen) = event(&mut rx, is_inbound()).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(seen["kind"], "page", "the frame reaches the page as itself");
        assert_eq!(seen["subject"], seat(), "the shell wraps the page's slot as its subject");
        assert_eq!(
            seen["conversation"],
            slot(),
            "and leaves the conversation slot as the server sent it"
        );
        let ClientEvent::Framed { subject, kind, .. } =
            event(&mut rx, |event| matches!(event, ClientEvent::Framed { .. })).await
        else {
            unreachable!("filtered to framed");
        };
        assert_eq!(subject, seat(), "a page's facts are keyed by its conversation");
        assert_eq!(kind, "page", "and the frame says it is a page answer");

        sent(&bridge, json!({ "kind": "patch", "subject": seat(), "data": { "diff": {} } })).await;
        let _ = event(&mut rx, is_inbound()).await;
        let ClientEvent::Framed { subject, kind, .. } =
            event(&mut rx, |event| matches!(event, ClientEvent::Framed { .. })).await
        else {
            unreachable!("filtered to framed");
        };
        assert_eq!(subject, seat(), "the facts belong to the frame's subject");
        assert_eq!(kind, "patch", "the frame's own kind travels beside its facts");
    }

    /// **The settled-turn delta reaches the page with its own facts.** A turn
    /// end's `settled_turns` delta is not a record frame and is not a whole
    /// read: the shell wraps its bare slot into the canonical subject and
    /// forwards it with the bytes and parse it measured, so the page's perf
    /// log names the pushed rows instead of missing them in a default arm.
    #[tokio::test]
    async fn a_settled_turns_delta_forwards_to_the_page() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        let delta = json!({
            "kind": "settled_turns",
            "slot": slot(),
            "seq": 7,
            "reread": false,
            "turns": [{ "key": "t1", "messages": [] }],
        });
        let raw = serde_json::to_string(&delta).map_or(0, |text| text.len());
        sent(&bridge, delta.clone()).await;
        let ClientEvent::Inbound(seen) = event(&mut rx, is_inbound()).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(seen["subject"], seat(), "the shell wraps the delta's slot as its subject");
        assert_eq!(seen["kind"], delta["kind"], "and the kind reaches the page unchanged");
        assert_eq!(seen["slot"], delta["slot"], "its slot unchanged");
        assert_eq!(seen["seq"], delta["seq"], "and its seq number crosses intact");
        assert_eq!(seen["reread"], delta["reread"], "and its reread flag crosses intact");
        assert_eq!(seen["turns"], delta["turns"], "and its settled rows unchanged");
        let ClientEvent::Framed { subject, bytes, parse_ms, kind } =
            event(&mut rx, |event| matches!(event, ClientEvent::Framed { .. })).await
        else {
            unreachable!("filtered to framed");
        };
        assert_eq!(subject, seat(), "the delta's facts are keyed by its seat");
        assert_eq!(kind, "settled_turns", "and the frame says it is a settled-turn delta");
        assert_eq!(bytes, raw, "carrying the frame's raw length");
        assert_eq!(parse_ms, 0.5, "and the parse the shell took");
        // **A `reread: true` delta is an ordinary settled_turns frame** at
        // this half: it forwards with its fields intact and its own facts.
        let reread = json!({
            "kind": "settled_turns",
            "slot": slot(),
            "seq": 8,
            "reread": true,
            "turns": [{ "key": "t2", "messages": [] }],
        });
        sent(&bridge, reread.clone()).await;
        let ClientEvent::Inbound(seen) = event(&mut rx, is_inbound()).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(seen["subject"], seat(), "the reread delta is wrapped with its subject");
        assert_eq!(seen["seq"], reread["seq"], "its seq number crosses intact");
        assert_eq!(seen["reread"], json!(true), "and its reread flag stays true");
        assert_eq!(seen["turns"], reread["turns"], "and its rows cross unchanged");
        let ClientEvent::Framed { subject, kind, .. } =
            event(&mut rx, |event| matches!(event, ClientEvent::Framed { .. })).await
        else {
            unreachable!("filtered to framed");
        };
        assert_eq!(subject, seat(), "the reread delta's facts are keyed by its seat");
        assert_eq!(kind, "settled_turns", "and it is still a settled-turn delta");
    }

    /// **An over-bound record is read, not handed over.** The shell's fold of
    /// a busy seat grows without bound between reads; past the bound the
    /// catch-up asks the server for its bounded page (a refresh is
    /// unsubscribe + subscribe, and the answer re-seeds the record), so the
    /// page never parses a multi-MB copy it then holds.
    #[tokio::test]
    async fn an_over_bound_catch_up_reads_the_seat_instead_of_handing_it_over() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        // A record at the size a busy seat's fold reaches: one message well
        // past the catch-up's bound.
        let big = "x".repeat(CATCH_UP_BOUND_BYTES + 1024);
        sent(
            &bridge,
            snapshot(json!({
                "header": { "context": { "percent": 0.1 } },
                "conversation": {
                    "turns": [{
                        "key": "t1",
                        "messages": [{
                            "type": "user",
                            "uuid": "u1",
                            "message": {
                                "role": "user",
                                "content": [{ "type": "text", "text": big }],
                            },
                        }],
                    }],
                    "cursor": "7",
                },
            })),
        )
        .await;
        drain(&mut rx);
        // The subscribe and showing this seat already sent are not this
        // catch-up's: read the wire quiet first.
        let _ = heard_quiet(&mut server).await;
        // A frame lands, so the return below is owed a read: the page's own
        // subscribe answer stamped the beat, and a return with nothing since
        // is correctly skipped.
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        // The page goes away and comes back: the catch-up finds the record
        // over the bound and asks the server for the seat instead of emitting
        // it.
        park(&bridge);
        bridge.heartbeat(Some(true));
        assert!(replayed(&mut rx).is_empty(), "no synthetic snapshot is handed over");
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 1, "the catch-up read the seat: {heard:?}");
        assert!(
            heard
                .iter()
                .any(|frame| frame["kind"] == json!("unsubscribe") && frame["what"] == seat()),
            "a refresh gives the subscription up first: {heard:?}"
        );
        let read = heard
            .iter()
            .find(|frame| frame["kind"] == json!("subscribe") && frame["what"] == seat())
            .expect("the catch-up subscribed");
        assert_eq!(read["answering"], json!(true), "the read carries the seat's answering scope");
        // **The answer is the catch-up.** The page's chat lands it
        // unconditionally only when the snapshot says so; the over-bound path
        // used to forward an ordinary snapshot a dead ask could swallow.
        sent(
            &bridge,
            snapshot(json!({
                "header": { "context": { "percent": 0.1 } },
                "conversation": { "turns": [], "cursor": null },
            })),
        )
        .await;
        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(
            caught["provenance"]["kind"],
            json!("catch_up"),
            "the answer is marked as the catch-up"
        );
        assert_eq!(caught["provenance"]["fresh"], json!(true), "and it is current");
        assert_eq!(caught["subject"], seat(), "under the seat the read was for");
        assert_eq!(
            caught["data"]["conversation"]["turns"],
            json!([]),
            "the answer re-seeded the record"
        );
        // **The re-seeded record is a hand-off again.** The next catch-up
        // finds a small conversation and hands it over with no read.
        let _ = heard_quiet(&mut server).await;
        park(&bridge);
        bridge.heartbeat(Some(true));
        let ClientEvent::Inbound(handed) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(handed["provenance"]["kind"], json!("handoff"), "the hand-off is marked");
        assert_eq!(
            handed["data"]["conversation"]["turns"],
            json!([]),
            "the record is the answer's"
        );
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 0, "a small record costs no read: {heard:?}");
    }

    /// **A socket that cannot carry the read leaves the hand-off in place.**
    /// The over-bound path is a read only when there is a socket to carry it;
    /// with none, the record is handed over marked, never dropped.
    #[tokio::test]
    async fn an_over_bound_catch_up_with_no_socket_hands_the_record_over() {
        let (bridge, mut rx) = bridge();
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        // Stamp the pulse so the record's own frame is forwarded live rather
        // than parked (a snapshot is not rebuilt by the record).
        bridge.heartbeat(Some(true));
        // No socket exists to write the subscribe, so the ask is reported as
        // the socket task would report it: the answer is stamped with it.
        let key = records::subject_key(&seat());
        bridge.socket_event(0, SocketEvent::Ask { key, ask: 1, origin: AskOrigin::Page });
        let big = "x".repeat(CATCH_UP_BOUND_BYTES + 1024);
        sent(
            &bridge,
            snapshot(json!({
                "header": { "context": { "percent": 0.1 } },
                "conversation": {
                    "turns": [{
                        "key": "t1",
                        "messages": [{
                            "type": "user",
                            "uuid": "u1",
                            "message": {
                                "role": "user",
                                "content": [{ "type": "text", "text": big }],
                            },
                        }],
                    }],
                    "cursor": "7",
                },
            })),
        )
        .await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(caught["provenance"]["kind"], json!("handoff"), "the hand-off is marked");
        assert_eq!(caught["data"]["conversation"]["cursor"], json!("7"), "the record rides it");
    }

    /// **A returning over-bound seat is read once a beat, and skipped when
    /// nothing has landed.** Measured 2026-12-11: 39 unsolicited whole-session
    /// reads of one seat in 6 minutes, each a multi-MB encode that held that
    /// seat's update frames behind it (send confirmations starved). The
    /// over-bound path reads the seat rather than handing its record over, so
    /// its returns must not become a poll: one whole read per seat per beat,
    /// and none at all when the record has not moved since the last one - the
    /// page's copy is current and the read would say what it already holds.
    #[tokio::test]
    async fn an_over_bound_catch_up_is_read_once_a_beat_and_skipped_when_nothing_moved() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        // The beat is driven by this script, never by waiting: the interval
        // is a field so a test needs no thirty-second sleep.
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;

        // A frame lands, so the return is owed a read: the page's own
        // subscribe answer stamped the beat, and nothing had landed since.
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&heard, &seat()),
            1,
            "the first return of an over-bound seat reads it: {heard:?}",
        );

        // The answer lands and no frame has moved the record since: the next
        // return asks for nothing.
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        park(&bridge);
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&heard, &seat()),
            0,
            "a return with nothing landed since the last read costs no encode: {heard:?}",
        );

        // A frame lands: the record moved, so the next return reads again.
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&heard, &seat()),
            1,
            "a return that missed a frame reads the seat: {heard:?}",
        );
    }

    /// **The beat bounds a seat whose record keeps moving.** A busy seat's
    /// returns can arrive every few seconds while frames keep landing; the
    /// interval is what stops each return from becoming a whole read.
    #[tokio::test]
    async fn an_over_bound_catch_up_is_not_read_twice_inside_the_beat() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        // The first return reads only when a frame has landed, so the beat is
        // driven by this script: a frame, then the return.
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 1, "precondition: the return read the seat");
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        // An hour, not the 30 s default: the "no read" below must be the beat's
        // own doing, not the wall clock's - a descheduled runner must not turn
        // this red. A frame lands, and the page returns inside the beat: no read.
        bridge.lock().catch_up_interval = Duration::from_secs(3600);
        sent(&bridge, context_usage(0.3)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&heard, &seat()),
            0,
            "a second read inside the beat is the storm the interval bounds: {heard:?}",
        );
    }

    /// **A withheld snapshot forces the return's catch-up read even inside
    /// the beat.** The over-bound record's whole-read answer was withheld
    /// from the parked page and stamped the beat at its arrival; without the
    /// mark that return sees nothing moved and skips the read the page is
    /// owed.
    #[tokio::test]
    async fn a_withheld_snapshot_forces_the_over_bound_catch_up_read() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        bridge.lock().catch_up_interval = Duration::from_secs(3600);
        let key = records::subject_key(&seat());

        // A read the page asked for before the park: its answer is the
        // snapshot the park withholds.
        bridge.relist(seat(), true, false);
        let _ = heard_quiet(&mut server).await;
        park(&bridge);
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        assert!(inbound_frames(&mut rx).is_empty(), "the parked seat snapshot is withheld");
        {
            let state = bridge.lock();
            assert!(
                state.withheld_snapshots.contains(&key),
                "the withheld snapshot is marked for the return",
            );
            assert!(state.parked.is_empty(), "it is withheld, not parked");
            assert!(state.stream_gap, "the withheld snapshot owes anchors");
            assert!(
                state.catch_up_reads.contains_key(&key),
                "precondition: the parked answer stamped the beat",
            );
        }

        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&heard, &seat()),
            1,
            "the withheld snapshot forces the over-bound catch-up read: {heard:?}",
        );
        assert!(
            !bridge.lock().withheld_snapshots.contains(&key),
            "the read spends the withheld mark",
        );

        sent(
            &bridge,
            snapshot(json!({
                "header": { "context": { "percent": 0.1 } },
                "conversation": { "turns": [], "cursor": "caught" },
            })),
        )
        .await;
        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(
            caught["provenance"]["kind"],
            json!("catch_up"),
            "the answer lands as the catch-up"
        );
        assert_eq!(
            caught["data"]["conversation"]["cursor"],
            json!("caught"),
            "the read's answer is delivered",
        );
    }

    /// **The beat is per seat.** A switch to a second over-bound seat must
    /// read it even when the first seat's answer stamped a fold count above
    /// that seat's own: one map keyed by anything shared would compare the
    /// counts across seats and leave the second seat's missed tail unread.
    #[tokio::test]
    async fn the_catch_up_beat_is_per_seat() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let other =
            json!({ "session": { "org": "Busytools", "project": "forge", "label": "other" } });
        bridge.lock().catch_up_interval = Duration::ZERO;

        // The first seat: an answer, then two frames, so its stamp can stand
        // at two folds.
        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        sent(&bridge, context_usage(0.2)).await;
        sent(&bridge, context_usage(0.3)).await;
        drain(&mut rx);

        // The second seat: an answer and one frame, its own stamp at zero.
        bridge.subscribe(other.clone(), true, false);
        let mut b_snapshot = snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024));
        b_snapshot["subject"] = other.clone();
        sent(&bridge, b_snapshot).await;
        drain(&mut rx);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": {
                    "context_usage_snapshot": { "percentage": 0.7, "key": other["session"].clone() },
                },
            }),
        ).await;
        drain(&mut rx);

        // The first seat answers again, last: its stamp now stands above the
        // second seat's one fold. A shared key would compare against it.
        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        // The setup's own subscribes are not the switch's: read the wire quiet.
        let _ = heard_quiet(&mut server).await;

        bridge.showing(Some(other["session"].clone()));
        park(&bridge);
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&heard, &other),
            1,
            "the second seat is read inside the first seat's beat: {heard:?}",
        );
    }

    /// **The page's own whole read is its beat's whole read.** A seat the
    /// page just re-read is current; a return after that answer must not buy
    /// a second encode of the same bytes. The stamp is taken where every
    /// whole read's answer lands, so dropping it there is what a client pays
    /// for on every relist.
    #[tokio::test]
    async fn an_over_bound_page_read_counts_as_the_beat() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;

        // The page relists, and the return inside the answer's flight joins
        // the page's ask instead of issuing one of its own.
        bridge.subscribe(seat(), true, false);
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 1, "precondition: the page's ask crossed the wire");
        park(&bridge);
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 0, "the catch-up joins the page's ask: {heard:?}");

        // The answer lands; the seat is current, so the next return buys nothing.
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&heard, &seat()),
            0,
            "the page's own read counted for the beat: {heard:?}",
        );
    }

    /// **News inside the beat is deferred, not dropped.** A frame that landed
    /// while the interval held must still be read once it elapses; a skip
    /// that forgets it leaves the missed tail undrawn until the seat is left
    /// and re-shown.
    #[tokio::test]
    async fn an_over_bound_frame_inside_the_beat_is_read_once_it_elapses() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;

        // The answer above stamps the beat; a frame lands and the beat is
        // driven by this script, so the next return reads.
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 1, "precondition: the return read the seat");
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;

        // News lands inside the beat: no read, and the debt is kept.
        bridge.lock().catch_up_interval = Duration::from_secs(3600);
        sent(&bridge, context_usage(0.3)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 0, "inside the beat nothing reads: {heard:?}");

        // The beat elapses and the kept debt is read on the next plain beat -
        // no park, so no spell: the retry channel is what has to carry it.
        bridge.lock().catch_up_interval = Duration::ZERO;
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&heard, &seat()),
            1,
            "the frame that landed inside the beat is read once it elapses: {heard:?}",
        );
    }

    /// **A frame the fold ignored does not buy a whole read.** Unknown
    /// variants reach the shell addressed to a seat and fold nothing; counting
    /// them as news makes every return re-read a record the read would return
    /// unchanged.
    #[tokio::test]
    async fn an_ignored_frame_is_not_news() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;

        // The answer above stamps the beat; a frame lands and the beat is
        // driven by this script, so this return reads.
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 1, "precondition: the return read the seat");
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;

        // A frame addressed to the seat that the fold takes no action on.
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": { "an_unknown_variant": { "key": seat()["session"] } },
            }),
        )
        .await;
        drain(&mut rx);

        // Nothing real landed, so the return buys no read even past the beat.
        bridge.lock().catch_up_interval = Duration::ZERO;
        park(&bridge);
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 0, "a frame the fold ignored is not news: {heard:?}");
    }

    /// **A catch-up read already in flight is not issued twice.** A refresh's
    /// unsubscribe releases the ask already outstanding, and the server's
    /// released sentence lands where the answer was owed - the answer then
    /// arrives unmarked. The flag is raised for the in-flight answer instead,
    /// and one read answers both.
    #[tokio::test]
    async fn a_catch_up_read_in_flight_is_not_issued_twice() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        let big = "x".repeat(CATCH_UP_BOUND_BYTES + 1024);
        sent(
            &bridge,
            snapshot(json!({
                "header": { "context": { "percent": 0.1 } },
                "conversation": {
                    "turns": [{
                        "key": "t1",
                        "messages": [{
                            "type": "user",
                            "uuid": "u1",
                            "message": {
                                "role": "user",
                                "content": [{ "type": "text", "text": big }],
                            },
                        }],
                    }],
                    "cursor": "7",
                },
            })),
        )
        .await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        // The answer above stamped the beat; a frame lands and the beat is
        // driven by this script, so the next return reads.
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let first = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&first, &seat()), 1, "the first catch-up reads: {first:?}");
        // A second catch-up while the answer is out: the mark is raised and
        // no second subscribe goes out.
        bridge.showing(Some(slot()));
        let second = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&second, &seat()),
            0,
            "the in-flight read is not re-issued: {second:?}"
        );
        // The one in-flight answer is the catch-up for both asks.
        sent(
            &bridge,
            snapshot(json!({
                "header": { "context": { "percent": 0.1 } },
                "conversation": { "turns": [], "cursor": null },
            })),
        )
        .await;
        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(
            caught["provenance"]["kind"],
            json!("catch_up"),
            "the one answer is marked as the catch-up"
        );
    }

    /// **A released sentence for the catch-up read keeps the record and owes
    /// the beat a retry.** The read went with the release, so its ask leaves
    /// the ledger; no refusal is drawn, and the next visible beat asks again.
    #[tokio::test]
    async fn a_released_before_answer_refusal_keeps_the_catch_up_and_the_record() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        // The answer above stamped the beat; a frame lands and the beat is
        // driven by this script, so the next return is a catch-up read.
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;
        let key = records::subject_key(&seat());
        let catch_up_ask = bridge
            .lock()
            .asks
            .iter()
            .find(|(_, wire)| wire.key == key && matches!(wire.origin, AskOrigin::CatchUp))
            .map(|(ask, _)| *ask)
            .expect("the catch-up read's ask is in the ledger");
        // Wide from here on: the retry below must prove the failed read's
        // stamp was removed, not that the beat had already elapsed.
        bridge.lock().catch_up_interval = Duration::from_secs(3600);
        let id = bridge.lock().socket_id;
        bridge.socket_event(
            id,
            SocketEvent::Refused {
                key: key.clone(),
                why: RELEASED_BEFORE_ANSWER.to_owned(),
                ask: catch_up_ask,
            },
        );
        let mut refused = false;
        let mut lost = 0;
        while let Ok(tagged) = rx.try_recv() {
            match tagged.event {
                ClientEvent::Refused { .. } => refused = true,
                ClientEvent::AskLost { .. } => lost += 1,
                _ => {}
            }
        }
        assert!(!refused, "the released sentence draws no refusal on the page");
        assert_eq!(lost, 0, "a released catch-up ask is not a page ask-lost");
        assert!(
            bridge.lock().records.read(&key).is_some_and(|held| held.is_ok()),
            "the seat keeps its record"
        );
        assert!(
            bridge.lock().catch_up_failed.contains(&key),
            "the released catch-up read is owed a retry"
        );
        assert!(
            !bridge.lock().asks.values().any(|wire| wire.key == key),
            "the released ask left the ledger"
        );
        // The next visible beat asks again, and its answer is the catch-up.
        bridge.lock().catch_up_interval = Duration::ZERO;
        bridge.heartbeat(Some(true));
        let again = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&again, &seat()), 1, "the beat re-asked the seat: {again:?}");
        sent(
            &bridge,
            snapshot(json!({
                "header": { "context": { "percent": 0.1 } },
                "conversation": { "turns": [], "cursor": null },
            })),
        )
        .await;
        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(caught["provenance"]["kind"], json!("catch_up"), "the answer is the catch-up");
        assert_eq!(caught["provenance"]["fresh"], json!(true), "and it is current");
    }

    /// **A page ask in flight joins the catch-up, and a released catch-up ask
    /// touches no other ask.** The page's refresh issues its own ask while
    /// the catch-up read is out; the released sentence for the catch-up ask
    /// draws no refusal, leaves the page ask in the ledger, and the page's
    /// own answer lands stamped `page`.
    #[tokio::test]
    async fn a_page_ask_while_a_catch_up_read_is_out_lands_unmarked() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        // The answer above stamped the beat; a frame lands and the beat is
        // driven by this script, so the next return is a catch-up read.
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 1, "precondition: the return read: {heard:?}");
        let key = records::subject_key(&seat());
        let catch_up_ask = bridge
            .lock()
            .asks
            .iter()
            .find(|(_, wire)| wire.key == key && matches!(wire.origin, AskOrigin::CatchUp))
            .map(|(ask, _)| *ask)
            .expect("precondition: the catch-up ask is in the ledger");
        assert!(bridge.lock().behind.contains(&key), "precondition: the park marked the seat");

        // The page asks for the seat itself while the catch-up read is out.
        bridge.refresh(&seat(), None);
        let page_ask = bridge
            .lock()
            .asks
            .iter()
            .find(|(_, wire)| wire.key == key && matches!(wire.origin, AskOrigin::Page))
            .map(|(ask, _)| *ask)
            .expect("the page's ask is in the ledger");
        assert_ne!(page_ask, catch_up_ask, "the page's ask is its own id");

        // The refresh released the shell's read; the server answers it with
        // the bookkeeping sentence, which draws no refusal and touches no
        // other ask.
        let id = bridge.lock().socket_id;
        bridge.socket_event(
            id,
            SocketEvent::Refused {
                key: key.clone(),
                why: RELEASED_BEFORE_ANSWER.to_owned(),
                ask: catch_up_ask,
            },
        );
        let mut refused = false;
        while let Ok(tagged) = rx.try_recv() {
            refused |= matches!(tagged.event, ClientEvent::Refused { .. });
        }
        assert!(!refused, "the released sentence draws no refusal on the page");
        assert!(bridge.lock().asks.contains_key(&page_ask), "the page's ask stays outstanding");

        // The snapshot answering the page's ask lands as the page's own
        // answer, not as the shell's catch-up.
        sent(
            &bridge,
            snapshot(json!({
                "header": { "context": { "percent": 0.2 } },
                "conversation": { "turns": [], "cursor": "page" },
            })),
        )
        .await;
        let ClientEvent::Inbound(answer) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(answer["ask"], json!(page_ask), "the page's own ask is answered: {answer}");
        assert_eq!(
            answer["provenance"]["kind"],
            json!("page"),
            "the page's own answer is not the shell's catch-up: {answer}",
        );
        assert_eq!(
            answer["provenance"]["fresh"],
            json!(true),
            "the page's own current answer carries its freshness verdict: {answer}",
        );
        assert!(!bridge.lock().behind.contains(&key), "the park's mark is spent");
        assert!(!bridge.lock().catch_up_failed.contains(&key), "the page's answer ends the retry");
        assert!(!bridge.lock().asks.values().any(|wire| wire.key == key), "no ask left out");
    }

    /// **A refused catch-up read is retried on the next visible beat.** Its
    /// answer never landed; without the retry the page keeps the pre-park
    /// conversation until the seat is left and re-shown. The refusal draws
    /// nothing and blanks nothing.
    #[tokio::test]
    async fn a_refused_catch_up_is_retried_on_the_next_visible_beat() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        let big = "x".repeat(CATCH_UP_BOUND_BYTES + 1024);
        sent(
            &bridge,
            snapshot(json!({
                "header": { "context": { "percent": 0.1 } },
                "conversation": {
                    "turns": [{
                        "key": "t1",
                        "messages": [{
                            "type": "user",
                            "uuid": "u1",
                            "message": {
                                "role": "user",
                                "content": [{ "type": "text", "text": big }],
                            },
                        }],
                    }],
                    "cursor": "7",
                },
            })),
        )
        .await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        // The answer above stamped the beat; a frame lands and the beat is
        // driven by this script, so the next return is a read the refusal
        // below can answer.
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;
        // Wide from here on: the retry below must prove the failed read's
        // stamp was removed, not that the beat had already elapsed.
        bridge.lock().catch_up_interval = Duration::from_secs(3600);
        let key = records::subject_key(&seat());
        let catch_up_ask = bridge
            .lock()
            .asks
            .iter()
            .find(|(_, wire)| wire.key == key && matches!(wire.origin, AskOrigin::CatchUp))
            .map(|(ask, _)| *ask)
            .expect("the catch-up read's ask is in the ledger");
        let id = bridge.lock().socket_id;
        bridge.socket_event(
            id,
            SocketEvent::Refused {
                key: key.clone(),
                why: "the seat is not running".to_owned(),
                ask: catch_up_ask,
            },
        );
        let mut refused = false;
        while let Ok(tagged) = rx.try_recv() {
            refused |= matches!(tagged.event, ClientEvent::Refused { .. });
        }
        assert!(!refused, "a refused catch-up read draws no refusal on the page");
        assert!(
            bridge.lock().records.read(&key).is_some_and(|held| held.is_ok()),
            "and blanks no record"
        );
        // The next visible beat asks again: this one is not a spell, so the
        // retry is the only reason a read goes out.
        bridge.heartbeat(Some(true));
        let again = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&again, &seat()), 1, "the beat retried the read: {again:?}");
    }

    /// **A released sentence with a pending catch-up is retried.** The read
    /// went with the release, so the beat asks again; the sentence itself
    /// draws nothing.
    #[tokio::test]
    async fn a_released_sentence_with_a_pending_catch_up_is_retried() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        // The answer above stamped the beat; a frame lands and the beat is
        // driven by this script, so the next return is a read the sentence
        // below can answer.
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;
        // Wide from here on: the retry below must prove the released read's
        // stamp was removed, not that the beat had already elapsed.
        bridge.lock().catch_up_interval = Duration::from_secs(3600);
        let key = records::subject_key(&seat());
        let catch_up_ask = bridge
            .lock()
            .asks
            .iter()
            .find(|(_, wire)| wire.key == key && matches!(wire.origin, AskOrigin::CatchUp))
            .map(|(ask, _)| *ask)
            .expect("the catch-up read's ask is in the ledger");
        let id = bridge.lock().socket_id;
        bridge.socket_event(
            id,
            SocketEvent::Refused { key, why: RELEASED_BEFORE_ANSWER.to_owned(), ask: catch_up_ask },
        );
        bridge.heartbeat(Some(true));
        let again = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&again, &seat()), 1, "the beat re-asked the seat: {again:?}");
    }

    /// **One switch is one whole read.** A seat the page has to open itself -
    /// its want went with the socket that carried it - is asked for by the
    /// page first; the `showing` that follows owes the park's catch-up, and
    /// that catch-up found a read already on its way. It must join it rather
    /// than buy a second encode of the same seat (measured as two whole reads
    /// 30-150 ms apart on every third or fourth switch).
    #[tokio::test]
    async fn a_switch_to_a_behind_seat_the_page_opens_reads_it_once() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;

        // The seat is held and the shell's copy of it is over the catch-up
        // bound, so a park owes it a read rather than a hand-off.
        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;

        // The page parks with nothing shown: the mark stays for the switch.
        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;
        let key = records::subject_key(&seat());
        assert!(bridge.lock().behind.contains(&key), "precondition: the park marked the seat");

        // The switch: the page asks for the seat (its want died with the old
        // socket), then names it as the shown seat - which owes the catch-up.
        bridge.subscribe(seat(), true, false);
        let page_ask = wait_for_ask(&bridge, &key).await;
        bridge.showing(Some(slot()));
        // **The join fired**, so the read count below is the joined ask's
        // answer and not a catch-up that never ran: the park's mark is spent
        // and no shell read went out.
        {
            let state = bridge.lock();
            assert!(!state.behind.contains(&key), "the join spends the park's mark");
            assert!(
                state
                    .asks
                    .values()
                    .all(|wire| wire.key != key || matches!(wire.origin, AskOrigin::Page)),
                "no shell read joined the page's ask",
            );
            assert!(state.asks.contains_key(&page_ask), "the page's ask is still out");
        }
        let frames = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&frames, &seat()), 1, "one switch is one whole read: {frames:?}");
    }

    /// **A second page ask keeps the catch-up joined.** A switch's ask and the
    /// read bound's re-ask of the same seat can be out at once; the first
    /// answer serves one of them, and a flag would disarm the other - the
    /// showing's catch-up would then buy a third whole read of the seat.
    #[tokio::test]
    async fn a_second_page_ask_keeps_the_catch_up_joined() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;

        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;

        // Two asks out for the seat, and the first answer lands.
        bridge.subscribe(seat(), true, false);
        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 2048))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;

        // The showing still finds an ask outstanding, so it joins it.
        bridge.showing(Some(slot()));
        let frames = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&frames, &seat()),
            0,
            "the catch-up joined the ask still out: {frames:?}"
        );
    }

    /// **An ask made between dials keeps the catch-up joined.** The socket
    /// task holds an ask made while the link is down and re-asks it on the
    /// dial that opens, minting a fresh ask id; the ledger records it as the
    /// dial's write, and the showing's catch-up joins it rather than reading
    /// the seat a second time.
    #[tokio::test]
    async fn a_page_ask_made_between_dials_keeps_the_catch_up_joined() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;

        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;

        // The page asks while the link is down, and the dial that opens
        // re-asks what the socket task held with a fresh ask id.
        server.kill.send(()).expect("the stub drops its connections");
        for _ in 0..300 {
            if bridge.lock().status == "connecting" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(bridge.lock().status, "connecting", "precondition: the link is down");
        bridge.subscribe(seat(), true, false);
        let key = records::subject_key(&seat());
        // The dial that opens re-asks the held subscription with a fresh ask
        // id; wait for the re-asked ask to reach the ledger.
        let reasked = server.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(reasked["what"], seat(), "the held subscription was re-asked");
        let page_ask = wait_for_ask(&bridge, &key).await;
        assert_eq!(reasked["ask"], json!(page_ask), "the ledger holds the ask id the re-ask wrote");
        bridge.showing(Some(slot()));
        let frames = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&frames, &seat()),
            0,
            "the catch-up joined the re-asked page ask: {frames:?}"
        );
        assert!(
            matches!(
                bridge.lock().asks.get(&page_ask).map(|wire| &wire.origin),
                Some(AskOrigin::Page)
            ),
            "the re-asked page ask is still in the ledger",
        );
    }

    /// **A refused page ask leaves no ask outstanding.** The refusal is the
    /// ask's answer and takes its ledger record off; a later page ask's
    /// answer lands, and the catch-up after a frame is still asked.
    #[tokio::test]
    async fn a_refused_page_ask_leaves_the_catch_up_to_the_showing() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;

        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;

        // The page asks, and the server turns it down.
        bridge.subscribe(seat(), true, false);
        let key = records::subject_key(&seat());
        let page_ask = wait_for_ask(&bridge, &key).await;
        let id = bridge.lock().socket_id;
        bridge.socket_event(
            id,
            SocketEvent::Refused {
                key: key.clone(),
                why: "the seat is not running".to_owned(),
                ask: page_ask,
            },
        );
        let ClientEvent::Refused { key: refused_key, ask, .. } =
            event(&mut rx, |event| matches!(event, ClientEvent::Refused { .. })).await
        else {
            unreachable!("filtered to refused");
        };
        assert_eq!(refused_key, key);
        assert_eq!(ask, Some(page_ask), "the refusal names the ask the page marked");
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        // **The refusal is the ask's answer**, so no mark is left to join.
        assert!(
            !bridge.lock().asks.values().any(|wire| wire.key == key),
            "the refusal spent the page's ask"
        );
        assert!(
            bridge.lock().records.read(&key).is_some_and(|held| held.is_err()),
            "the refused record says why"
        );

        // The page asks again and the seat answers, reviving the record; a
        // frame then lands and the beat is driven by this script, so the
        // catch-up reads the seat.
        bridge.subscribe(seat(), true, false);
        let page_ask = wait_for_ask(&bridge, &key).await;
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 2048))).await;
        let ClientEvent::Inbound(answer) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(answer["ask"], json!(page_ask));
        assert_eq!(answer["provenance"]["kind"], json!("page"));
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        bridge.showing(Some(slot()));
        let frames = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&frames, &seat()),
            1,
            "the refused ask does not disarm the catch-up: {frames:?}"
        );
    }

    /// **A switch after the page's own relist reads the seat once.** The
    /// re-attach after a socket change is a relist; its whole read is the
    /// seat's, and the showing's catch-up joins it rather than asking again.
    #[tokio::test]
    async fn a_switch_after_the_pages_own_relist_reads_the_seat_once() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;

        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;

        let key = records::subject_key(&seat());
        bridge.relist(seat(), true, false);
        let _ = wait_for_ask(&bridge, &key).await;
        bridge.showing(Some(slot()));
        let frames = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&frames, &seat()), 1, "one switch, one whole read: {frames:?}");
    }

    /// **A switch after the page's own refresh reads the seat once.** A read
    /// the page re-asked for itself (a notice's, a bound's retry) is the
    /// seat's whole read, and the showing's catch-up joins it.
    #[tokio::test]
    async fn a_switch_after_the_pages_own_refresh_reads_the_seat_once() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;

        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;

        let key = records::subject_key(&seat());
        bridge.refresh(&seat(), None);
        let _ = wait_for_ask(&bridge, &key).await;
        bridge.showing(Some(slot()));
        let frames = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&frames, &seat()), 1, "one switch, one whole read: {frames:?}");
    }

    /// **A joined page answer is not stamped as the shell's catch-up.** The
    /// page's own ask is the one its answer names, and its provenance is
    /// `page` - never the shell's catch-up.
    #[tokio::test]
    async fn a_joined_page_answer_is_not_stamped_as_the_catch_up() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;

        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;
        let key = records::subject_key(&seat());

        // The page asks, and the showing joins it; the answer lands.
        bridge.subscribe(seat(), true, false);
        let page_ask = wait_for_ask(&bridge, &key).await;
        bridge.showing(Some(slot()));
        drain(&mut rx);
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 2048))).await;
        let ClientEvent::Inbound(message) = event(&mut rx, is_inbound_kind("snapshot")).await
        else {
            unreachable!("filtered to inbound")
        };
        assert_eq!(message["ask"], json!(page_ask), "the page's ask is answered: {message}");
        assert_eq!(
            message["provenance"]["kind"],
            json!("page"),
            "the page's own answer is not the shell's catch-up: {message}"
        );
    }

    /// **A socket swap between the ask and the showing does not silence the
    /// seat.** The ask was written to the connection that died, so no answer
    /// is coming; its mark dies with the wire, and the showing reads the seat
    /// rather than joining an ask nobody will answer.
    #[tokio::test]
    async fn a_socket_swap_between_the_ask_and_the_showing_still_reads_the_seat() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;

        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;

        // The page asks on a live wire, and that wire dies before its answer.
        bridge.subscribe(seat(), true, false);
        let id = bridge.lock().socket_id;
        bridge.socket_event(id, SocketEvent::Status(Status::Connecting));
        let _ = heard_quiet(&mut server).await;
        // A new wire opens; the showing owes the seat its catch-up.
        bridge.socket_event(id, SocketEvent::Status(Status::Open));
        bridge.showing(Some(slot()));
        let frames = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&frames, &seat()),
            1,
            "the dead ask does not disarm the catch-up: {frames:?}"
        );
    }

    /// **The catch-up bound is 1 MiB.** The number is a contract with the
    /// page's window and the server's page cap; a change to it is a change to
    /// what a return costs, not a tuning knob.
    #[test]
    fn the_catch_up_bound_is_one_mib() {
        assert_eq!(CATCH_UP_BOUND_BYTES, 1024 * 1024, "the catch-up bound is 1 MiB");
    }

    /// **The catch-up beat sits in the 30-60 s the read storm was fixed at.**
    /// Thirty seconds bounds 39 whole-session reads in 6 minutes; a beat that
    /// quietly shrinks to a second or five lets the storm back in while every
    /// behavioural test still passes.
    #[test]
    fn the_catch_up_read_interval_bounds_the_storm() {
        assert!(
            CATCH_UP_READ_INTERVAL >= Duration::from_secs(30)
                && CATCH_UP_READ_INTERVAL <= Duration::from_secs(60),
            "the beat sits in 30-60 s, not {CATCH_UP_READ_INTERVAL:?}",
        );
    }

    /// **A REPLACES frame during a catch-up read defers.** The read predates
    /// it (the catch-up clears the seat's replacement mark), so the frame
    /// cannot join it; it is asked once the catch-up's answer lands.
    #[tokio::test]
    async fn a_replaces_frame_during_a_catch_up_read_defers() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        // The answer above stamps the beat; a frame lands and the beat is
        // driven by this script, so this return reads.
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let first = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&first, &seat()), 1, "the catch-up read went: {first:?}");
        // The occupant moves while the read is out: the frame cannot join a
        // read that predates it, so it waits for the answer.
        sent(
            &bridge,
            json!({ "kind": "update", "update": { "session_replaced": { "key": slot() } } }),
        )
        .await;
        let meanwhile = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&meanwhile, &seat()),
            0,
            "the frame did not buy a second read: {meanwhile:?}"
        );
        // The answer lands, and the deferred replacement is asked now.
        sent(
            &bridge,
            snapshot(json!({
                "header": { "context": { "percent": 0.1 } },
                "conversation": { "turns": [], "cursor": null },
            })),
        )
        .await;
        let after = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&after, &seat()),
            1,
            "the deferred read went after the answer: {after:?}"
        );
    }

    /// **A live snapshot ends the catch-up retry.** The seat has spoken, so
    /// the next beat asks nothing.
    #[tokio::test]
    async fn a_live_snapshot_ends_the_catch_up_retry() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        // A frame lands and the beat is driven by this script, so the park
        // below buys a catch-up read the refusal can answer.
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;
        let key = records::subject_key(&seat());
        let catch_up_ask = bridge
            .lock()
            .asks
            .iter()
            .find(|(_, wire)| wire.key == key && matches!(wire.origin, AskOrigin::CatchUp))
            .map(|(ask, _)| *ask)
            .expect("the catch-up read's ask is in the ledger");
        let id = bridge.lock().socket_id;
        bridge.socket_event(
            id,
            SocketEvent::Refused {
                key,
                why: "the seat is not running".to_owned(),
                ask: catch_up_ask,
            },
        );
        // An ordinary answer lands (the page's own read): the retry is no
        // longer owed.
        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(conversation_of(1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        bridge.heartbeat(Some(true));
        let again = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&again, &seat()), 0, "the answered seat is not re-asked: {again:?}");
        assert!(
            replayed(&mut rx).is_empty(),
            "and the answered seat is not handed its record again: the retry is ended",
        );
    }

    /// **The bound measures the conversation, not the record.** A record over
    /// the bound for its file index and nothing else is still a hand-off: the
    /// server's page caps the conversation alone, so a read would shrink
    /// nothing and cost one on every return.
    #[tokio::test]
    async fn a_record_over_the_bound_for_its_file_index_is_still_handed_over() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        let mut record = conversation_of(1024);
        record["file_index"] = json!({ "files": "x".repeat(2 * CATCH_UP_BOUND_BYTES) });
        sent(&bridge, snapshot(record)).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        park(&bridge);
        bridge.heartbeat(Some(true));
        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(caught["provenance"]["kind"], json!("handoff"), "the record is handed over");
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 0, "and no read is spent: {heard:?}");
    }

    /// **The bound is exact.** A conversation at the bound is handed over; one
    /// byte over is read.
    #[tokio::test]
    async fn the_catch_up_bound_is_exact() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        park(&bridge);
        bridge.heartbeat(Some(true));
        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(
            caught["provenance"]["kind"],
            json!("handoff"),
            "at the bound the record is handed over"
        );
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 0, "and no read is spent: {heard:?}");

        // One byte over the bound: the same seat, read instead - once a frame
        // has landed, since the answer stamped the beat.
        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        assert!(replayed(&mut rx).is_empty(), "over the bound nothing is handed over");
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 1, "the seat is read: {heard:?}");
    }

    /// **The catch-up read carries the seat's review scope.** A review page's
    /// seat is read as a review read, not an ordinary one.
    #[tokio::test]
    async fn the_catch_up_read_carries_the_review_scope() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, true);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        // A frame lands, so the return is owed a read: the answer stamped the
        // beat.
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        let read = heard
            .iter()
            .find(|frame| frame["kind"] == json!("subscribe") && frame["what"] == seat())
            .expect("the catch-up subscribed");
        assert_eq!(read["review"], json!(true), "the read is the review page's: {heard:?}");
    }

    /// **The answer spends the park's mark.** The catch-up read's answer is
    /// the catch-up, and the seat is no longer behind once it lands.
    #[tokio::test]
    async fn the_catch_up_answer_spends_the_park_mark() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        // A frame lands, so the park below buys a read whose answer can spend
        // the mark: the answer stamped the beat.
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;
        let key = records::subject_key(&seat());
        assert!(bridge.lock().behind.contains(&key), "the park marked the seat");
        sent(
            &bridge,
            snapshot(json!({
                "header": { "context": { "percent": 0.1 } },
                "conversation": { "turns": [], "cursor": null },
            })),
        )
        .await;
        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(caught["provenance"]["kind"], json!("catch_up"), "the answer is the catch-up");
        assert_eq!(caught["provenance"]["fresh"], json!(true), "and it is current");
        assert!(caught["ask"].as_u64().is_some(), "and names the ask it answers");
        assert!(!bridge.lock().behind.contains(&key), "and it spends the park's mark");
    }

    /// **A hand-off names itself, and a later page answer is not the
    /// catch-up.** The folded record handed over carries provenance
    /// `handoff` and no ask; a later answer to the page's own ask carries
    /// `page` and that ask's id.
    #[tokio::test]
    async fn a_hand_off_beating_a_read_spends_its_flag() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(conversation_of(1024))).await;
        drain(&mut rx);
        let key = records::subject_key(&seat());
        bridge.lock().behind.insert(key.clone());
        // The hand-off runs (the conversation is small).
        bridge.showing(Some(slot()));
        let ClientEvent::Inbound(handed) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(handed["provenance"]["kind"], json!("handoff"), "the hand-off is marked");
        assert!(handed.get("ask").is_none(), "the hand-off answers no ask: {handed}");
        // A later live snapshot is the page's own answer.
        bridge.subscribe(seat(), true, false);
        sent(
            &bridge,
            snapshot(json!({
                "header": { "context": { "percent": 0.2 } },
                "conversation": { "turns": [], "cursor": null },
            })),
        )
        .await;
        let ClientEvent::Inbound(later) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(
            later["provenance"]["kind"],
            json!("page"),
            "the later answer is the page's, not the hand-off's: {later}"
        );
    }

    /// **The catch-up says how far the fold reached.** The page discards an
    /// answer the frames have outrun, judged by `header.seq`; a copy left at
    /// the last whole read's number would be thrown away after any frame, so
    /// the record's folded count is what makes a parked ring's repair land.
    #[tokio::test]
    async fn the_catch_up_carries_the_number_the_fold_reached() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "turn_in_flight": true, "seq": 1 },
                "conversation": { "turns": [], "compaction_count": 0 },
            })),
        )
        .await;
        event(&mut rx, is_inbound()).await;
        let _ = event(&mut rx, |event| matches!(event, ClientEvent::Framed { .. })).await;
        drain(&mut rx);

        // The seat streams a run of three numbers while the page is parked
        // (the snapshot said the next number is 1): the fold takes them even
        // though the ring holds the frame, and the copy says so.
        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 1,
                "span": 3,
                "update": { "turn_complete": { "key": seat()["session"] } },
            }),
        )
        .await;
        drain(&mut rx);
        bridge.heartbeat(Some(true));

        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(
            caught["data"]["header"]["seq"],
            json!(4),
            "a run of three advances the copy by three: {caught}",
        );
        assert_eq!(
            caught["data"]["header"]["turn_in_flight"],
            json!(false),
            "and it carries the frame's own effect",
        );
    }

    /// **An update with no number leaves the fold's count alone.** A frame
    /// the server minted unnumbered has no place in the seat's stream, so it
    /// is folded but not counted; advancing by it would make the next
    /// catch-up read as current on a number nothing covers.
    #[tokio::test]
    async fn an_unnumbered_update_does_not_advance_the_fold() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "turn_in_flight": false, "seq": 1 },
                "conversation": { "turns": [], "compaction_count": 0 },
                "state": { "queue": [] },
            })),
        )
        .await;
        event(&mut rx, is_inbound()).await;
        let _ = event(&mut rx, |event| matches!(event, ClientEvent::Framed { .. })).await;
        drain(&mut rx);

        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": {
                    "prompt_queued": {
                        "key": seat()["session"],
                        "uuid": "p9",
                        "text": "no number",
                        "source": "you",
                    },
                },
            }),
        )
        .await;
        drain(&mut rx);
        bridge.heartbeat(Some(true));

        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(
            caught["data"]["state"]["queue"][0]["uuid"],
            json!("p9"),
            "the unnumbered frame is still folded: {caught}",
        );
        assert_eq!(
            caught["data"]["header"]["seq"],
            json!(1),
            "and the count did not move: {caught}",
        );
    }

    /// **The stream-only set crosses a park.** A released seat and a dock's
    /// ending are frames no record rebuilds, so the park holds them and the
    /// reconcile flushes them first; the chat's own bulk is rebuilt from the
    /// record and is NOT replayed, because a record behind it already
    /// carries it.
    #[tokio::test]
    async fn a_parked_spell_holds_the_frames_no_record_rebuilds() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        park(&bridge);
        let releasing = json!({
            "kind": "update",
            "update": { "releasing": { "key": seat()["session"] } },
        });
        let chat = json!({
            "kind": "update",
            "update": { "chat_appended": { "msg": { "type": "user" }, "key": seat()["session"] } },
        });
        sent(&bridge, releasing.clone()).await;
        sent(&bridge, chat).await;
        assert_eq!(bridge.lock().parked.len(), 1, "the chat is rebuilt; only the release is held");
        bridge.heartbeat(Some(true));
        let ClientEvent::Inbound(first) = event(&mut rx, is_inbound()).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(
            first["update"], releasing["update"],
            "the held frame goes out first, as itself"
        );
    }

    /// **A turn end's settled delta is HELD across a park.** The record folds
    /// only `update` frames and has no `settled_turns` case, so the delta's
    /// server-folded rows - a backgrounded task's forged ending among them -
    /// are not in the record's catch-up: the delta is counted and parked like
    /// any other non-record frame, then replayed as itself on return ahead of
    /// the catch-up record (rule 25).
    #[tokio::test]
    async fn a_parked_spell_holds_the_settled_turns_delta() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "turn_in_flight": true },
                "conversation": { "turns": [], "cursor": "7" },
            })),
        )
        .await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);
        park(&bridge);
        let delta = json!({
            "kind": "settled_turns",
            "slot": slot(),
            "seq": 9,
            "reread": true,
            "turns": [{ "key": "t1", "messages": [] }],
        });
        sent(&bridge, delta.clone()).await;
        {
            let state = bridge.lock();
            assert_eq!(state.suppressed, 1, "the delta was counted, not forwarded");
            assert_eq!(state.parked.len(), 1, "the delta is held in the ring");
            let held = &state.parked.front().expect("the parked delta").0;
            assert_eq!(held["kind"], json!("settled_turns"), "as itself");
            assert_eq!(held["slot"], slot(), "with its slot");
            assert_eq!(held["seq"], delta["seq"], "with its seq number");
            assert_eq!(held["reread"], delta["reread"], "with its reread flag");
            assert_eq!(held["turns"], delta["turns"], "and its settled rows");
            assert_eq!(held["subject"], seat(), "wrapped with its canonical subject");
        }
        assert!(rx.try_recv().is_err(), "nothing was emitted while the page was away");
        // The return replays the delta first, then hands the catch-up record
        // over: the record does not carry the delta's rows.
        bridge.heartbeat(Some(true));
        let ClientEvent::Inbound(first) = event(&mut rx, is_inbound()).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(first["kind"], json!("settled_turns"), "the held delta replays first");
        assert_eq!(first["seq"], delta["seq"], "with its seq number intact");
        assert_eq!(first["reread"], delta["reread"], "with its reread flag intact");
        assert_eq!(first["turns"], delta["turns"], "with its settled rows intact");
        let ClientEvent::Inbound(second) = event(&mut rx, is_inbound()).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(second["kind"], json!("snapshot"), "then the record's catch-up follows");
        assert_eq!(
            second["provenance"]["kind"],
            json!("handoff"),
            "the return is the record's hand-off snapshot"
        );
    }

    /// A second reader is a second wire frame, and the record lives until the
    /// last one lets go - observed through what a reconcile hands back.
    #[tokio::test]
    async fn two_readers_hold_one_record_until_the_last_lets_go() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(json!({ "a": 1 }))).await;
        event(&mut rx, is_inbound()).await;
        // Both readers reached the wire as their own subscribe.
        server.heard_until(|v| v["kind"] == "subscribe").await;
        server.heard_until(|v| v["kind"] == "subscribe").await;
        bridge.unsubscribe(&seat());
        park(&bridge);
        sent(&bridge, context_usage(0.2)).await;
        bridge.heartbeat(Some(true));
        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(caught["kind"], "snapshot", "a reader is still there, so the record is");
        // The last reader lets go: the record goes with it, and the
        // reconcile hands back no copy for a seat this client no longer
        // holds (the parked frame still replays as itself; no store holds it).
        bridge.unsubscribe(&seat());
        assert!(
            bridge.lock().records.read("session:Busytools\u{0}forge\u{0}orchestrator").is_none(),
            "the last reader released the record"
        );
        park(&bridge);
        sent(&bridge, context_usage(0.3)).await;
        bridge.heartbeat(Some(true));
        while let Ok(tagged) = rx.try_recv() {
            if let ClientEvent::Inbound(message) = tagged.event {
                assert_ne!(
                    message["kind"],
                    json!("snapshot"),
                    "no record copy comes back for a released seat"
                );
            }
        }
    }

    /// A refused subscribe reaches the page with the core's own words, under
    /// the key the shim's store is held at. An ask the ledger does not track
    /// (a refusal whose origin is not the page's) carries no ask id.
    #[tokio::test]
    async fn a_refused_subscribe_reaches_the_page() {
        let (bridge, mut rx) = bridge();
        let key = "session:Busytools\u{0}forge\u{0}orchestrator";
        let id = bridge.lock().socket_id;
        bridge.socket_event(
            id,
            SocketEvent::Refused {
                key: key.to_owned(),
                why: "no session there".to_owned(),
                ask: 99,
            },
        );
        let ClientEvent::Refused { key: seen, why, ask } = event(&mut rx, |_| true).await else {
            unreachable!("the first event is the refusal");
        };
        assert_eq!(seen, key);
        assert_eq!(why, "no session there");
        assert_eq!(ask, None, "an untracked refusal carries no page ask");
        assert!(
            matches!(bridge.lock().records.read(key), Some(Err("no session there"))),
            "the record holds the refusal for the reconcile too"
        );
    }

    /// **A shell-origin refusal carries no page ask, and a page refusal
    /// carries its own.** A replacement read's refusal makes the page refuse
    /// the record without an ask-lost for an ask it never minted; the page's
    /// own refused ask names its mark.
    #[tokio::test]
    async fn a_shell_refusal_carries_no_ask_and_a_page_refusal_carries_its_own() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        let _ = heard_quiet(&mut server).await;
        drain(&mut rx);
        let key = records::subject_key(&seat());

        // A numbered seal issues the shell's replacement read.
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 2,
                "span": 1,
                "update": { "session_replaced": { "key": slot(), "session_id": "occ-2" } },
            }),
        )
        .await;
        let replacement_ask = wait_for_ask(&bridge, &key).await;
        let _ = heard_quiet(&mut server).await;
        drain(&mut rx);
        let id = bridge.lock().socket_id;
        bridge.socket_event(
            id,
            SocketEvent::Refused {
                key: key.clone(),
                why: "no such seat".to_owned(),
                ask: replacement_ask,
            },
        );
        let mut lost = false;
        let mut refused = None;
        while let Ok(tagged) = rx.try_recv() {
            match tagged.event {
                ClientEvent::AskLost { .. } => lost = true,
                ClientEvent::Refused { key, why, ask } => refused = Some((key, why, ask)),
                _ => {}
            }
        }
        assert!(!lost, "a shell refusal is not an ask-lost for the page");
        let (refused_key, why, ask) = refused.expect("the refusal reached the page");
        assert_eq!(refused_key, key);
        assert_eq!(why, "no such seat");
        assert_eq!(ask, None, "a shell refusal carries no page ask");
        assert!(
            matches!(bridge.lock().records.read(&key), Some(Err("no such seat"))),
            "the page still refuses the record",
        );

        // The page's own ask is refused: the page hears its ask id.
        bridge.subscribe(seat(), true, false);
        let page_ask = wait_for_ask(&bridge, &key).await;
        let _ = heard_quiet(&mut server).await;
        drain(&mut rx);
        bridge.socket_event(
            id,
            SocketEvent::Refused { key: key.clone(), why: "not running".to_owned(), ask: page_ask },
        );
        let ClientEvent::Refused { ask, why, .. } =
            event(&mut rx, |event| matches!(event, ClientEvent::Refused { .. })).await
        else {
            unreachable!("filtered to refused");
        };
        assert_eq!(why, "not running");
        assert_eq!(ask, Some(page_ask), "a page refusal carries its ask mark");
    }

    /// **`known` shrinks with the ledger.** A duplicate Ask event for an
    /// outstanding ask cannot re-record or replace its ledger entry, and once
    /// the ask is answered or refused its id leaves both maps.
    #[tokio::test]
    async fn an_answered_ask_leaves_known_and_a_replayed_ask_cannot_re_add_it() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        let key = records::subject_key(&seat());
        let ask = wait_for_ask(&bridge, &key).await;
        assert!(bridge.lock().known.contains(&ask), "the ask is recorded at issue");
        {
            let mut state = bridge.lock();
            state.runs.insert(key.clone(), 7);
        }
        // A replayed Ask event for the recorded ask cannot replace its entry.
        let id = bridge.lock().socket_id;
        bridge
            .socket_event(id, SocketEvent::Ask { key: key.clone(), ask, origin: AskOrigin::Page });
        {
            let state = bridge.lock();
            assert_eq!(state.asks.len(), 1, "the replayed ask added a ledger entry");
            assert_eq!(
                state.asks.get(&ask).map(|wire| wire.run),
                Some(0),
                "the replayed ask replaced the recorded entry",
            );
        }
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        {
            let state = bridge.lock();
            assert!(!state.asks.contains_key(&ask), "the answer took the ask off the ledger");
            assert!(!state.known.contains(&ask), "the answered ask stayed in known");
        }
        // A duplicate Ask event for the answered ask cannot re-add it, nor
        // announce a page mark for an id whose answer already landed.
        drain(&mut rx);
        bridge
            .socket_event(id, SocketEvent::Ask { key: key.clone(), ask, origin: AskOrigin::Page });
        let mut announced = Vec::new();
        while let Ok(tagged) = rx.try_recv() {
            if let ClientEvent::Ask { ask, .. } = tagged.event {
                announced.push(ask);
            }
        }
        assert!(
            announced.is_empty(),
            "a replayed ask for an answered ask was announced: {announced:?}",
        );
        {
            let state = bridge.lock();
            assert!(state.asks.is_empty(), "the replayed ask re-added a ledger entry");
            assert!(!state.known.contains(&ask), "the replay left the id in known");
        }

        // A refusal prunes both maps the same way.
        bridge.subscribe(seat(), true, false);
        let refused = wait_for_ask(&bridge, &key).await;
        assert_ne!(refused, ask);
        drain(&mut rx);
        bridge.socket_event(
            id,
            SocketEvent::Refused { key: key.clone(), why: "not running".to_owned(), ask: refused },
        );
        bridge.socket_event(
            id,
            SocketEvent::Ask { key: key.clone(), ask: refused, origin: AskOrigin::Page },
        );
        let mut announced = Vec::new();
        while let Ok(tagged) = rx.try_recv() {
            if let ClientEvent::Ask { ask, .. } = tagged.event {
                announced.push(ask);
            }
        }
        assert!(
            announced.is_empty(),
            "a replayed ask for a refused ask was announced: {announced:?}",
        );
        let state = bridge.lock();
        assert!(!state.asks.contains_key(&refused), "the refusal took the ask off the ledger");
        assert!(!state.known.contains(&refused), "the refused ask stayed in known");
    }

    /// **A page's own ask is announced to the page; a shell read's is not.**
    /// The page's ordering layers mark its subscribe and range asks, while a
    /// replacement or catch-up read answers by provenance and carries no page
    /// mark.
    #[tokio::test]
    async fn only_page_origin_asks_are_announced() {
        let (bridge, mut rx) = bridge();
        let key = records::subject_key(&seat());
        let id = bridge.lock().socket_id;
        for (ask, origin, kind) in
            [(1, AskOrigin::Page, "subscribe"), (2, AskOrigin::Range, "range")]
        {
            bridge.socket_event(id, SocketEvent::Ask { key: key.clone(), ask, origin });
            let ClientEvent::Ask { seat: asked_seat, ask: asked, kind: asked_kind } =
                event(&mut rx, |event| matches!(event, ClientEvent::Ask { .. })).await
            else {
                unreachable!("filtered to ask");
            };
            assert_eq!(asked_seat, slot(), "the ask names the seat slot");
            assert_eq!(asked, ask);
            assert_eq!(asked_kind, kind);
        }
        drain(&mut rx);
        for (ask, origin) in [
            (3, AskOrigin::Replacement { occupant: Some("occ".to_owned()) }),
            (4, AskOrigin::CatchUp),
        ] {
            bridge.socket_event(id, SocketEvent::Ask { key: key.clone(), ask, origin });
        }
        let mut announced = Vec::new();
        while let Ok(tagged) = rx.try_recv() {
            if let ClientEvent::Ask { ask, .. } = tagged.event {
                announced.push(ask);
            }
        }
        assert!(
            announced.is_empty(),
            "a shell read's ask was announced as a page mark: {announced:?}",
        );
    }

    /// **The retired-ask window is bounded and evicted oldest-first.** Past
    /// [`RETIRED_ASKS`] the earliest answer or refusal drops off so a long
    /// connection does not grow the set without bound.
    #[test]
    fn retire_ask_keeps_a_bounded_window() {
        let mut retired = VecDeque::new();
        let last = u64::try_from(RETIRED_ASKS).expect("fits") + 2;
        for ask in 1..=last {
            retire_ask(&mut retired, ask);
        }
        assert_eq!(retired.len(), RETIRED_ASKS, "the retired window is bounded");
        assert_eq!(retired.front().copied(), Some(3), "the two oldest ids were evicted");
        assert_eq!(retired.back().copied(), Some(last), "the newest id stays");
        assert!(!retired.contains(&1), "the oldest evicted id left the window");
        assert!(!retired.contains(&2), "the second-oldest evicted id left the window");
    }

    /// **A new connection clears the retired window.** A connect and a status
    /// transition both start from no retired ids, so the new socket's ask ids
    /// (which continue upward) are never mistaken for a retired one.
    #[tokio::test]
    async fn a_connection_reset_clears_the_retired_ask_window() {
        let (bridge, _rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        let key = records::subject_key(&seat());
        let ask = wait_for_ask(&bridge, &key).await;
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        assert!(bridge.lock().retired.contains(&ask), "the answered ask was retired");

        let live = bridge.connect(server.url.clone());
        connected(&bridge).await;
        assert!(bridge.lock().retired.is_empty(), "connect kept the retired window");

        retire_ask(&mut bridge.lock().retired, 77);
        bridge.socket_event(live, SocketEvent::Status(Status::Closed));
        assert!(bridge.lock().retired.is_empty(), "a drop kept the retired window");

        retire_ask(&mut bridge.lock().retired, 78);
        bridge.socket_event(live, SocketEvent::Status(Status::Open));
        assert!(bridge.lock().retired.is_empty(), "an open kept the retired window");
    }

    /// **A stale heartbeat reconciles the DRAWN seat even with NOTHING
    /// counted.** A spell whose frames the webview swallowed leaves no count
    /// here, and the record the page is drawing still has to come back - the
    /// count is a bound on the backlog, not the trigger.
    #[tokio::test]
    async fn a_stale_heartbeat_reconciles_with_nothing_counted() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        bridge.showing(Some(slot()));
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        assert_eq!(bridge.lock().suppressed, 0, "no frame arrived in the spell");
        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(caught["subject"], seat(), "the record comes back regardless");
    }

    /// **A hidden page is handed no record until it comes back.**
    ///
    /// A hidden window's main-thread timers throttle to about one beat a
    /// minute, so every such beat looks like a spell (15 s stale) and the
    /// reconcile used to hand the drawn seat its whole record - 23 MB on a
    /// long conversation, re-parsed on a page nobody is drawing, once per
    /// throttled beat (2026-11-27, 21:21, from system-monitor). The beat now
    /// says whether the page is visible: while it is not, the spell is not
    /// reconciled, and the one beat that carries the return is.
    #[tokio::test]
    async fn a_hidden_page_is_handed_no_record_until_it_returns() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);
        // The page goes hidden; its throttled beat arrives after a spell with
        // a board frame and a home-covered frame parked behind it.
        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": { "tasks_changed": { "key": seat()["session"], "tasks": [] } },
            }),
        )
        .await;
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": { "service_status": { "severity": "warning", "message": "a line" } },
            }),
        )
        .await;
        bridge.heartbeat(Some(false));
        assert!(
            replayed(&mut rx).is_empty(),
            "a hidden page is owed no record, whatever landed while it was away"
        );
        // The return is the beat that answers the spell, once.
        bridge.heartbeat(Some(true));
        assert_eq!(
            replayed(&mut rx),
            vec![seat()],
            "the return is handed the drawn seat's record once"
        );
        bridge.heartbeat(Some(true));
        assert!(replayed(&mut rx).is_empty(), "and a fresh beat is not a second hand-off");
    }

    /// **A hidden beat still hands over the ring.** The frames no record
    /// rebuilds - a released seat, a dictation's close, a voice frame - are
    /// owed to a page that is running even behind a hidden window; only the
    /// record hand-off waits for the return. The ring is capped, so this is
    /// best-effort rather than a stream: the oldest go first on overflow.
    #[tokio::test]
    async fn a_hidden_beat_still_hands_over_the_stream_only_frames() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);
        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": { "releasing": { "key": seat()["session"] } },
            }),
        )
        .await;
        bridge.heartbeat(Some(false));
        let ClientEvent::Inbound(first) = event(&mut rx, is_inbound()).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(
            first["update"]["releasing"]["key"],
            seat()["session"],
            "the ring goes back to a hidden page"
        );
        assert!(replayed(&mut rx).is_empty(), "and no record comes with it");
    }

    /// Every inbound frame queued so far, in emission order. The bridge emits
    /// synchronously, so a burst is already queued when the call returns.
    fn inbound_frames(rx: &mut mpsc::UnboundedReceiver<Emitted>) -> Vec<Value> {
        let mut frames = Vec::new();
        while let Ok(tagged) = rx.try_recv() {
            if let ClientEvent::Inbound(message) = tagged.event {
                frames.push(message);
            }
        }
        frames
    }

    /// **No parked `update` envelope carries its seat-stream `seq`.** A
    /// numbered non-chat update crosses the park with its envelope `seq`
    /// removed, a numbered chat and the folded frames of a repair answer are
    /// withheld, and the records keep the numbers. The hidden beat flushes
    /// the stripped frame, and the visible return emits the resume anchors
    /// first, then the catch-up snapshot.
    #[tokio::test]
    async fn a_parked_numbered_update_crosses_without_its_number() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);

        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 5,
                "span": 1,
                "update": {
                    "context_usage_snapshot": { "percentage": 0.5, "key": seat()["session"] },
                },
            }),
        )
        .await;
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 6,
                "span": 1,
                "update": {
                    "chat_appended": {
                        "msg": { "type": "user", "uuid": "u6" },
                        "key": seat()["session"],
                    },
                },
            }),
        )
        .await;
        sent(
            &bridge,
            json!({
                "kind": "seat_frames",
                "slot": slot(),
                "epoch": "occ",
                "frames": [{
                    "seq": 4,
                    "update": {
                        "chat_appended": {
                            "msg": { "type": "user", "uuid": "u4" },
                            "key": seat()["session"],
                        },
                    },
                }],
            }),
        )
        .await;
        assert!(rx.try_recv().is_err(), "nothing reaches a parked page");
        {
            let state = bridge.lock();
            assert_eq!(state.parked.len(), 1, "only the non-chat update is parked");
            assert!(
                state.parked[0].0["update"].get("context_usage_snapshot").is_some(),
                "the parked frame is the non-chat update: {:?}",
                state.parked[0],
            );
            assert!(
                state.parked[0].0.get("seq").is_none(),
                "the parked frame carries no seat number: {:?}",
                state.parked[0],
            );
            let record = state
                .records
                .read("session:Busytools\u{0}forge\u{0}orchestrator")
                .expect("the seat's record is held")
                .expect("the record was seeded");
            assert_eq!(
                record["header"]["seq"],
                json!(7),
                "the records folded every parked and withheld number: {record}",
            );
            assert!(state.stream_gap, "a numbered frame crossed the park, so anchors are owed");
        }

        bridge.heartbeat(Some(false));
        let ClientEvent::Inbound(flushed) = event(&mut rx, is_inbound()).await else {
            unreachable!("filtered to inbound");
        };
        assert!(flushed.get("seq").is_none(), "the hidden-beat flush carries no number: {flushed}");
        assert_eq!(
            flushed["update"]["context_usage_snapshot"]["percentage"],
            json!(0.5),
            "the non-chat update crosses the hidden beat: {flushed}",
        );

        bridge.heartbeat(Some(true));
        let inbound = inbound_frames(&mut rx);
        assert_eq!(
            inbound.first().map(|frame| frame["kind"].clone()),
            Some(json!("seat_anchors")),
            "the first inbound frame is the resume anchors: {inbound:?}",
        );
        let seats = inbound[0]["seats"].as_array().expect("the anchors carry seats");
        assert_eq!(seats.len(), 1, "one held seat is anchored: {inbound:?}");
        assert_eq!(seats[0]["slot"], slot());
        assert_eq!(seats[0]["session_id"], json!("occ"));
        assert_eq!(seats[0]["seq"], json!(7));
        let at = inbound
            .iter()
            .position(|frame| frame["kind"] == json!("snapshot"))
            .expect("the hand-off snapshot follows the anchors");
        assert_eq!(inbound[at]["subject"], seat());
        assert_eq!(inbound[at]["provenance"]["kind"], json!("handoff"));
        for frame in &inbound[1..at] {
            assert!(
                frame.get("seq").and_then(Value::as_u64).is_none(),
                "no frame between the anchors and the snapshot carries a number: {frame}",
            );
        }
    }

    /// **A numbered seal behind a parked page crosses unnumbered.** The
    /// seal's page effect is a replacer branch, so it is not withheld; its
    /// envelope number is stripped, the record stays readable until the
    /// replacement read answers, and the return emits the anchors before the
    /// flushed seal.
    #[tokio::test]
    async fn a_parked_numbered_seal_crosses_unnumbered_behind_the_anchors() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.heartbeat(Some(true));
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ-a", "seq": 1, "context": { "percent": 0.1 } },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;

        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 2,
                "span": 1,
                "update": {
                    "session_replaced": {
                        "key": seat()["session"],
                        "session_id": "occ-b",
                    },
                },
            }),
        )
        .await;
        let key = records::subject_key(&seat());
        let replacement_ask = wait_for_ask(&bridge, &key).await;
        {
            let state = bridge.lock();
            assert_eq!(state.parked.len(), 1, "the seal parks: {:?}", state.parked);
            assert_eq!(state.parked[0].0["kind"], json!("update"));
            assert!(
                state.parked[0].0.get("seq").is_none(),
                "the parked seal carries no envelope seq: {:?}",
                state.parked[0],
            );
            assert_eq!(
                state.parked[0].0["update"]["session_replaced"]["session_id"],
                json!("occ-b"),
                "the seal's payload rides intact: {:?}",
                state.parked[0],
            );
            assert!(state.stream_gap, "the numbered seal owes resume anchors");
            assert!(
                matches!(
                    state.asks.get(&replacement_ask).map(|wire| &wire.origin),
                    Some(AskOrigin::Replacement { occupant })
                        if occupant.as_deref() == Some("occ-b")
                ),
                "the seal asked for the replacement read",
            );
            let record = state.records.read(&key).expect("held").expect("seeded");
            assert_eq!(
                record["header"]["session_id"],
                json!("occ-a"),
                "the previous occupant's record stands until the read answers: {record}",
            );
            assert_eq!(record["header"]["seq"], json!(1), "the seal recorded no number: {record}");
        }
        assert!(inbound_frames(&mut rx).is_empty(), "nothing reaches a parked page live");

        bridge.heartbeat(Some(true));
        let inbound = inbound_frames(&mut rx);
        let kinds: Vec<Value> = inbound.iter().map(|frame| frame["kind"].clone()).collect();
        assert_eq!(
            kinds,
            vec![json!("seat_anchors"), json!("update"), json!("snapshot")],
            "anchors, the stripped seal, then the catch-up: {inbound:?}",
        );
        let seats = inbound[0]["seats"].as_array().expect("the anchors carry seats");
        assert_eq!(seats.len(), 1);
        assert_eq!(seats[0]["slot"], slot());
        assert_eq!(seats[0]["session_id"], json!("occ-a"));
        assert_eq!(seats[0]["seq"], json!(1));
        assert!(
            inbound[1].get("seq").is_none(),
            "the flushed seal is unnumbered: {:?}",
            inbound[1],
        );
        assert_eq!(
            inbound[1]["update"]["session_replaced"]["session_id"],
            json!("occ-b"),
            "the flushed seal is the seal itself",
        );
        assert_eq!(inbound[2]["provenance"]["kind"], json!("handoff"));
    }

    /// **A shell read issued before a park is stale after the return's
    /// anchors.** The anchors bump the seat's run, so a replacement read
    /// minted in the old run answers `fresh: false` even though no frame
    /// folded past its count, and the folded record is kept.
    #[tokio::test]
    async fn a_shell_read_issued_before_a_park_is_stale_after_the_anchors() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.heartbeat(Some(true));
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ-a", "seq": 1, "context": { "percent": 0.1 } },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        let key = records::subject_key(&seat());

        // A numbered seal starts the shell's replacement read before the park.
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 2,
                "span": 1,
                "update": {
                    "session_replaced": { "key": seat()["session"], "session_id": "occ-b" },
                },
            }),
        )
        .await;
        let replacement_ask = wait_for_ask(&bridge, &key).await;
        {
            let state = bridge.lock();
            assert_eq!(state.runs.get(&key).copied().unwrap_or(0), 1, "the seal starts run 1");
            assert!(
                matches!(
                    state.asks.get(&replacement_ask).map(|wire| &wire.origin),
                    Some(AskOrigin::Replacement { occupant })
                        if occupant.as_deref() == Some("occ-b")
                ),
                "the seal asked for its occupant",
            );
            assert_eq!(state.records.moved(&key), 0, "the replacement read is the first read");
        }
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;

        // The page parks and a numbered frame crosses, owing the anchors.
        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 3,
                "span": 1,
                "update": {
                    "context_usage_snapshot": { "percentage": 0.5, "key": seat()["session"] },
                },
            }),
        )
        .await;
        assert!(bridge.lock().stream_gap, "precondition: the parked number owes anchors");
        assert!(inbound_frames(&mut rx).is_empty(), "nothing reached the parked page");

        // The return's anchors bump the run the replacement read was issued in.
        bridge.heartbeat(Some(true));
        let inbound = inbound_frames(&mut rx);
        assert_eq!(
            inbound.first().map(|frame| frame["kind"].clone()),
            Some(json!("seat_anchors")),
            "the return opens with anchors: {inbound:?}",
        );
        assert_eq!(
            bridge.lock().runs.get(&key).copied().unwrap_or(0),
            2,
            "the anchors bumped the run",
        );
        assert!(
            bridge.lock().asks.contains_key(&replacement_ask),
            "precondition: the replacement read is still outstanding",
        );

        // Its answer now lands: issued in run 1, it is stale in run 2.
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ-b", "seq": 1 },
                "conversation": { "turns": ["late"] },
            })),
        )
        .await;
        let ClientEvent::Inbound(late) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound")
        };
        assert_eq!(late["ask"], json!(replacement_ask));
        assert_eq!(late["provenance"]["kind"], json!("replacement"));
        assert_eq!(
            late["provenance"]["fresh"],
            json!(false),
            "the anchors' run bump marked the pre-park read stale: {late}",
        );
        let state = bridge.lock();
        let record = state.records.read(&key).expect("held").expect("record");
        assert_eq!(
            record["header"]["session_id"],
            json!("occ-a"),
            "the folded record was kept, not replaced: {record}",
        );
        assert_eq!(record["conversation"]["turns"], json!([]), "the folded frames stood: {record}");
        assert_eq!(record["header"]["seq"], json!(4), "the folded number stood: {record}");
        assert_eq!(record["header"]["context"]["percent"], json!(0.5));
    }

    /// **An unnumbered update is parked as it is.** A voice clip and a take
    /// frame carry no seat number to strip, so the hidden beat flushes them
    /// with their payloads intact and the park owes no anchors.
    #[tokio::test]
    async fn a_parked_voice_and_take_update_is_parked_as_it_is() {
        let (bridge, mut rx) = bridge();
        park(&bridge);
        let voice = json!({
            "kind": "update",
            "update": {
                "voice_audio": {
                    "key": seat()["session"],
                    "seq": 7,
                    "sample_rate": 24_000,
                    "pcm": [1, 2],
                },
            },
        });
        let take = json!({
            "kind": "update",
            "update": {
                "dictate_ended": {
                    "key": seat()["session"],
                    "outcome": "cancelled",
                    "generation": 3,
                },
            },
        });
        sent(&bridge, voice.clone()).await;
        sent(&bridge, take.clone()).await;
        {
            let state = bridge.lock();
            assert_eq!(state.parked.len(), 2, "both unnumbered frames are parked");
            assert_eq!(state.parked[0].0, voice, "the voice clip is parked unchanged");
            assert_eq!(state.parked[1].0, take, "the take update is parked unchanged");
            assert!(state.parked[0].0.get("seq").is_none(), "no envelope number is added");
            assert!(state.parked[1].0.get("seq").is_none(), "no envelope number is added");
            assert!(!state.stream_gap, "no numbered frame, so no gap is owed");
        }

        bridge.heartbeat(Some(false));
        let ClientEvent::Inbound(first) = event(&mut rx, is_inbound()).await else {
            unreachable!("filtered to inbound");
        };
        let ClientEvent::Inbound(second) = event(&mut rx, is_inbound()).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(first, voice, "the hidden beat flushes the voice clip intact");
        assert_eq!(second, take, "and the take update intact");
        assert_eq!(bridge.lock().parked.len(), 0, "the hidden beat drained the ring");
    }

    /// **A parked seat's snapshot is withheld, not parked.** The shell's
    /// folded record already holds it and the catch-up hands it to the shown
    /// seat; flushing the snapshot after the resume anchors would land a
    /// pre-resume record after the anchor.
    #[tokio::test]
    async fn a_parked_seat_snapshot_is_withheld_and_the_catch_up_carries_it() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.heartbeat(Some(true));
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1, "context": { "percent": 0.1 } },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);

        // A read the page asked for before the park: its answer is the
        // snapshot the park withholds.
        bridge.relist(seat(), true, false);
        park(&bridge);
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 4, "context": { "percent": 0.9 } },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        assert!(inbound_frames(&mut rx).is_empty(), "a parked seat snapshot is not emitted");
        let key = records::subject_key(&seat());
        {
            let state = bridge.lock();
            assert_eq!(state.suppressed, 1, "the parked snapshot was counted");
            assert!(state.parked.is_empty(), "the seat snapshot is withheld, not parked");
            assert!(state.stream_gap, "the withheld snapshot owes resume anchors");
            assert!(
                state.withheld_snapshots.contains(&key),
                "the withheld snapshot is marked for the return",
            );
        }

        bridge.heartbeat(Some(true));
        let inbound = inbound_frames(&mut rx);
        assert_eq!(
            inbound.iter().map(|frame| frame["kind"].clone()).collect::<Vec<_>>(),
            vec![json!("seat_anchors"), json!("snapshot")],
            "anchors then the catch-up, with the withheld snapshot not flushed: {inbound:?}",
        );
        let seats = inbound[0]["seats"].as_array().expect("the anchors carry seats");
        assert_eq!(seats.len(), 1);
        assert_eq!(seats[0]["session_id"], json!("occ"));
        assert_eq!(seats[0]["seq"], json!(4), "the folded record carries the withheld snapshot");
        assert_eq!(inbound[1]["subject"], seat());
        assert_eq!(inbound[1]["provenance"]["kind"], json!("handoff"));
        assert!(
            inbound[1].get("restarted").is_none(),
            "the hand-off is the record, not a restart mark: {inbound:?}",
        );
        assert_eq!(
            inbound[1]["data"]["header"]["context"]["percent"],
            json!(0.9),
            "the catch-up carries the record the withheld snapshot seeded: {inbound:?}",
        );
        assert!(
            !bridge.lock().withheld_snapshots.contains(&key),
            "the hand-off spends the withheld mark",
        );
    }

    /// **A page ask's answer withheld from a parked page still releases the
    /// page's mark.** The snapshot never reaches the page, so an AskLost for
    /// its ask keeps the page's gate marks from orphaning while the snapshot
    /// itself stays withheld.
    #[tokio::test]
    async fn a_withheld_page_answer_releases_the_page_ask() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.heartbeat(Some(true));
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        let _ = heard_quiet(&mut server).await;
        drain(&mut rx);
        let key = records::subject_key(&seat());

        // A page ask answers while the page is parked.
        park(&bridge);
        bridge.subscribe(seat(), true, false);
        let ask = wait_for_ask(&bridge, &key).await;
        let _ = heard_quiet(&mut server).await;
        drain(&mut rx);
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 2 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        let mut lost = Vec::new();
        let mut snapshots = 0;
        while let Ok(tagged) = rx.try_recv() {
            match tagged.event {
                ClientEvent::AskLost { ask: lost_ask, kind, .. } => lost.push((lost_ask, kind)),
                ClientEvent::Inbound(message) if message["kind"] == json!("snapshot") => {
                    snapshots += 1;
                }
                _ => {}
            }
        }
        assert_eq!(lost, vec![(ask, "subscribe")], "the withheld page answer released its mark");
        assert_eq!(snapshots, 0, "the parked page was handed the snapshot");
        assert!(
            bridge.lock().withheld_snapshots.contains(&key),
            "the withheld snapshot is marked for the return",
        );
    }

    /// **A withheld replacement snapshot emits no page ask-lost.** The page
    /// never minted the replacement read's mark, so withholding its answer
    /// must not announce `AskLost`; the page-origin positive is pinned
    /// elsewhere.
    #[tokio::test]
    async fn a_withheld_replacement_snapshot_emits_no_ask_lost() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.heartbeat(Some(true));
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ-a", "seq": 1, "context": { "percent": 0.1 } },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        let key = records::subject_key(&seat());

        // A numbered seal asks the shell's replacement read.
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 2,
                "span": 1,
                "update": { "session_replaced": { "key": slot(), "session_id": "occ-b" } },
            }),
        )
        .await;
        let replacement_ask = wait_for_ask(&bridge, &key).await;
        let _ = heard_quiet(&mut server).await;
        drain(&mut rx);

        // The answer lands while the page is parked and is withheld.
        park(&bridge);
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ-b", "seq": 1, "context": { "percent": 0.2 } },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        let mut lost = Vec::new();
        let mut snapshots = 0;
        while let Ok(tagged) = rx.try_recv() {
            match tagged.event {
                ClientEvent::AskLost { ask, .. } => lost.push(ask),
                ClientEvent::Inbound(message) if message["kind"] == json!("snapshot") => {
                    snapshots += 1;
                }
                _ => {}
            }
        }
        assert!(lost.is_empty(), "a withheld replacement snapshot announced ask-lost: {lost:?}");
        assert_eq!(snapshots, 0, "the parked page was handed the replacement snapshot");
        assert!(
            !bridge.lock().asks.contains_key(&replacement_ask),
            "the withheld answer took its ask off the ledger",
        );
        assert!(
            bridge.lock().withheld_snapshots.contains(&key),
            "precondition: the replacement snapshot was withheld",
        );
    }

    /// **A withheld catch-up snapshot emits no page ask-lost.** The catch-up
    /// read is the shell's own ask; withholding its answer leaves the page's
    /// marks alone.
    #[tokio::test]
    async fn a_withheld_catch_up_snapshot_emits_no_ask_lost() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(conversation_of(CATCH_UP_BOUND_BYTES + 1024))).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        let key = records::subject_key(&seat());
        // A frame lands, so the return below reads the over-bound seat.
        bridge.lock().catch_up_interval = Duration::ZERO;
        sent(&bridge, context_usage(0.2)).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;
        let catch_up_ask = bridge
            .lock()
            .asks
            .iter()
            .find(|(_, wire)| wire.key == key && matches!(wire.origin, AskOrigin::CatchUp))
            .map(|(ask, _)| *ask)
            .expect("precondition: the catch-up read's ask is in the ledger");
        drain(&mut rx);

        // The catch-up answer lands while the page is parked again and is withheld.
        park(&bridge);
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 2, "context": { "percent": 0.2 } },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        let mut lost = Vec::new();
        let mut snapshots = 0;
        while let Ok(tagged) = rx.try_recv() {
            match tagged.event {
                ClientEvent::AskLost { ask, .. } => lost.push(ask),
                ClientEvent::Inbound(message) if message["kind"] == json!("snapshot") => {
                    snapshots += 1;
                }
                _ => {}
            }
        }
        assert!(lost.is_empty(), "a withheld catch-up snapshot announced ask-lost: {lost:?}");
        assert_eq!(snapshots, 0, "the parked page was handed the catch-up snapshot");
        assert!(
            !bridge.lock().asks.contains_key(&catch_up_ask),
            "the withheld answer took its ask off the ledger",
        );
        assert!(
            bridge.lock().withheld_snapshots.contains(&key),
            "precondition: the catch-up snapshot was withheld",
        );
    }

    /// **A released sentence names the ask it is for, not the oldest out.**
    /// Two page asks are out; the NEWER one is released, and only its mark is
    /// lost while the older ask stays outstanding. A real refusal naming a
    /// newer ask removes only that ask too.
    #[tokio::test]
    async fn a_released_sentence_spends_only_the_newer_ask() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;

        bridge.subscribe(seat(), true, false);
        bridge.subscribe(seat(), true, false);
        let key = records::subject_key(&seat());
        let mut asks: Vec<u64> = bridge
            .lock()
            .asks
            .iter()
            .filter(|(_, wire)| wire.key == key && matches!(wire.origin, AskOrigin::Page))
            .map(|(ask, _)| *ask)
            .collect();
        asks.sort_unstable();
        assert_eq!(asks.len(), 2, "precondition: two page asks are out");
        let (older, newer) = (asks[0], asks[1]);
        let _ = heard_quiet(&mut server).await;
        drain(&mut rx);

        let id = bridge.lock().socket_id;
        bridge.socket_event(
            id,
            SocketEvent::Refused {
                key: key.clone(),
                why: RELEASED_BEFORE_ANSWER.to_owned(),
                ask: newer,
            },
        );
        let mut lost = Vec::new();
        let mut refused = false;
        while let Ok(tagged) = rx.try_recv() {
            match tagged.event {
                ClientEvent::AskLost { ask, kind, .. } => lost.push((ask, kind)),
                ClientEvent::Refused { .. } => refused = true,
                _ => {}
            }
        }
        assert!(!refused, "the released sentence draws no refusal on the page");
        assert_eq!(lost, vec![(newer, "subscribe")], "only the newer ask is lost");
        {
            let state = bridge.lock();
            assert!(state.asks.contains_key(&older), "the older page ask stays outstanding");
            assert!(!state.asks.contains_key(&newer), "the newer ask left the ledger");
        }

        // A real refusal naming a newer ask removes only that ask too.
        bridge.subscribe(seat(), true, false);
        let latest = bridge
            .lock()
            .asks
            .iter()
            .filter(|(_, wire)| wire.key == key && matches!(wire.origin, AskOrigin::Page))
            .map(|(ask, _)| *ask)
            .max()
            .expect("the new page ask is in the ledger");
        assert_ne!(latest, older, "precondition: the refusal names the new ask");
        let _ = heard_quiet(&mut server).await;
        drain(&mut rx);
        bridge.socket_event(
            id,
            SocketEvent::Refused { key: key.clone(), why: "no".to_owned(), ask: latest },
        );
        let ClientEvent::Refused { ask, why, .. } =
            event(&mut rx, |event| matches!(event, ClientEvent::Refused { .. })).await
        else {
            unreachable!("filtered to refused");
        };
        assert_eq!(why, "no");
        assert_eq!(ask, Some(latest), "the refusal names the newer ask");
        let state = bridge.lock();
        assert!(state.asks.contains_key(&older), "the older page ask stays after the refusal");
        assert!(!state.asks.contains_key(&latest), "the refused ask left the ledger");
    }

    /// **A released Replacement read leaves `replace_owed` standing, and the
    /// owed read goes when the next answer for the key lands.** A REPLACES
    /// frame for a different occupant arrives while a replacement read is in
    /// flight; its released sentence touches no other ask, and a later page
    /// answer asks the owed occupant.
    #[tokio::test]
    async fn a_released_replacement_read_keeps_replace_owed() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        let key = records::subject_key(&seat());

        // A numbered seal issues the shell's replacement read for occ-1.
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 2,
                "span": 1,
                "update": { "session_replaced": { "key": slot(), "session_id": "occ-1" } },
            }),
        )
        .await;
        let in_flight = wait_for_ask(&bridge, &key).await;
        let _ = heard_quiet(&mut server).await;
        // A REPLACES frame for another occupant is owed behind it.
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": { "session_replaced": { "key": slot(), "session_id": "occ-2" } },
            }),
        )
        .await;
        let extra = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&extra, &seat()), 0, "the owed read waited: {extra:?}");
        assert_eq!(
            bridge.lock().held.get(&key).and_then(|watch| watch.replace_owed.clone()),
            Some(Some("occ-2".to_owned())),
            "precondition: the replacement is owed",
        );
        drain(&mut rx);

        // The in-flight read is released: the owed replacement survives.
        let id = bridge.lock().socket_id;
        bridge.socket_event(
            id,
            SocketEvent::Refused {
                key: key.clone(),
                why: RELEASED_BEFORE_ANSWER.to_owned(),
                ask: in_flight,
            },
        );
        let mut refused = false;
        let mut lost = 0;
        while let Ok(tagged) = rx.try_recv() {
            match tagged.event {
                ClientEvent::Refused { .. } => refused = true,
                ClientEvent::AskLost { .. } => lost += 1,
                _ => {}
            }
        }
        assert!(!refused, "the released sentence draws no refusal on the page");
        assert_eq!(lost, 0, "a released replacement ask is not a page ask-lost");
        {
            let state = bridge.lock();
            assert!(!state.asks.contains_key(&in_flight), "the released ask left the ledger");
            assert_eq!(
                state.held.get(&key).and_then(|watch| watch.replace_owed.clone()),
                Some(Some("occ-2".to_owned())),
                "the owed replacement survives the released sentence",
            );
        }

        // The next answer for the key asks the owed replacement.
        bridge.subscribe(seat(), true, false);
        let page_ask = wait_for_ask(&bridge, &key).await;
        let _ = heard_quiet(&mut server).await;
        drain(&mut rx);
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 2 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        let ClientEvent::Inbound(answer) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(answer["ask"], json!(page_ask), "the page's answer landed first");
        let after = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&after, &seat()), 1, "the owed replacement read went: {after:?}");
        let state = bridge.lock();
        assert!(
            matches!(
                state.asks.values().find(|wire| wire.key == key).map(|wire| &wire.origin),
                Some(AskOrigin::Replacement { occupant }) if occupant.as_deref() == Some("occ-2")
            ),
            "the owed read names its occupant",
        );
        assert_eq!(
            state.held.get(&key).and_then(|watch| watch.replace_owed.clone()),
            None,
            "the owed replacement was asked",
        );
    }

    /// **A non-seat snapshot still parks.** Home, board and unheld subjects
    /// are not rebuilt by a held seat record, so a snapshot for one keeps
    /// ringing for the return.
    #[tokio::test]
    async fn a_parked_non_seat_snapshot_still_flushes() {
        let (bridge, mut rx) = bridge();
        bridge.subscribe(json!("home"), true, false);
        bridge.showing(Some(slot()));

        park(&bridge);
        sent(&bridge, home_snapshot(json!({ "boot_id": "run-2", "agents": [] }))).await;
        assert!(inbound_frames(&mut rx).is_empty(), "a parked home snapshot is not emitted live");
        {
            let state = bridge.lock();
            assert_eq!(state.parked.len(), 1, "the non-seat snapshot parks as before");
            assert_eq!(state.parked[0].0["subject"], json!("home"));
            assert!(!state.stream_gap, "a non-seat snapshot is not a seat gap");
        }
        bridge.heartbeat(Some(true));
        let inbound = inbound_frames(&mut rx);
        assert_eq!(
            inbound.first().map(|frame| frame["subject"].clone()),
            Some(json!("home")),
            "the parked home snapshot goes back on return: {inbound:?}",
        );
        assert_eq!(inbound[0]["data"]["boot_id"], json!("run-2"));
    }

    /// **A parked repair answer keeps only the frames the record cannot
    /// rebuild.** The folded frame is withheld for the catch-up; a page-level
    /// event in the same answer still reaches the page, as an unnumbered
    /// `update`.
    #[tokio::test]
    async fn a_parked_repair_parks_only_its_unfolded_frames() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.heartbeat(Some(true));
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1, "context": { "percent": 0.1 } },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);

        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "seat_frames",
                "slot": slot(),
                "epoch": "occ",
                "frames": [
                    {
                        "seq": 2,
                        "update": {
                            "context_usage_snapshot": {
                                "percentage": 0.5,
                                "key": seat()["session"],
                            },
                        },
                    },
                    {
                        "seq": 3,
                        "update": {
                            "notice": {
                                "key": seat()["session"],
                                "id": "n1",
                                "severity": "info",
                                "text": "a line",
                            },
                        },
                    },
                ],
            }),
        )
        .await;
        assert!(inbound_frames(&mut rx).is_empty(), "nothing reaches a parked page");
        let key = records::subject_key(&seat());
        {
            let state = bridge.lock();
            assert_eq!(state.parked.len(), 1, "only the unfolded frame parks: {:?}", state.parked);
            assert_eq!(state.parked[0].0["kind"], json!("update"));
            assert!(state.parked[0].0["update"].get("notice").is_some());
            assert!(state.parked[0].0["update"].get("context_usage_snapshot").is_none());
            assert!(
                state.parked[0].0.get("seq").is_none(),
                "the parked update carries no seat number: {:?}",
                state.parked[0],
            );
            assert!(state.stream_gap, "a parked repair answer owes resume anchors");
            let record = state.records.read(&key).expect("held").expect("seeded");
            assert_eq!(record["header"]["seq"], json!(4), "the repair's numbers folded: {record}");
            assert_eq!(record["header"]["context"]["percent"], json!(0.5));
            assert_eq!(state.records.moved(&key), 1, "only the folded frame moved the record");
        }

        bridge.heartbeat(Some(true));
        let inbound = inbound_frames(&mut rx);
        let kinds: Vec<Value> = inbound.iter().map(|frame| frame["kind"].clone()).collect();
        assert_eq!(
            kinds,
            vec![json!("seat_anchors"), json!("update"), json!("snapshot")],
            "anchors, the unfolded frame, then the catch-up: {inbound:?}",
        );
        let seats = inbound[0]["seats"].as_array().expect("anchors");
        assert_eq!(seats[0]["seq"], json!(4));
        assert_eq!(inbound[1]["update"]["notice"]["text"], json!("a line"));
        assert!(inbound[1].get("seq").is_none(), "the flushed update is unnumbered");
        assert!(
            inbound[1]["update"].get("context_usage_snapshot").is_none(),
            "the folded frame is withheld: {inbound:?}",
        );
        assert_eq!(inbound[2]["provenance"]["kind"], json!("handoff"));
        assert_eq!(inbound[2]["data"]["header"]["context"]["percent"], json!(0.5));
        assert_eq!(inbound[2]["data"]["header"]["seq"], json!(4));
    }

    /// **`connection_failed` is rebuilt by the record; only
    /// `mcp_operation_error` still reaches a parked page from the folded
    /// arms.** The record clears the queue and writes the `queue_ended`
    /// ending line the page draws, so a parked repair withholds it like any
    /// other record-rebuilt frame; `mcp_operation_error` is folded from the
    /// frame and reset to null by a snapshot, so it parks as an unnumbered
    /// update.
    #[tokio::test]
    async fn a_parked_repair_keeps_the_page_only_folded_frames() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.heartbeat(Some(true));
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1, "context": { "percent": 0.1 } },
                "conversation": { "turns": [] },
                "state": { "queue": [{ "uuid": "p1", "source": "you", "text": "one" }] },
            })),
        )
        .await;
        drain(&mut rx);

        let failed = json!({
            "connection_failed": { "key": seat()["session"], "message": "gone" },
        });
        let mcp = json!({
            "mcp_operation_error": {
                "key": seat()["session"],
                "error": { "server_name": "srv", "operation": "status", "message": "timed out" },
            },
        });
        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "seat_frames",
                "slot": slot(),
                "epoch": "occ",
                "frames": [
                    { "seq": 2, "update": failed.clone() },
                    { "seq": 3, "update": mcp.clone() },
                    {
                        "seq": 4,
                        "update": {
                            "context_usage_snapshot": {
                                "percentage": 0.5,
                                "key": seat()["session"],
                            },
                        },
                    },
                ],
            }),
        )
        .await;
        let key = records::subject_key(&seat());
        {
            let state = bridge.lock();
            assert_eq!(
                state.parked.len(),
                1,
                "only the page-only folded frame parks: {:?}",
                state.parked,
            );
            assert_eq!(state.parked[0].0, json!({ "kind": "update", "update": mcp.clone() }));
            for (frame, _) in &state.parked {
                assert!(
                    frame.get("seq").is_none(),
                    "a parked update carries no envelope seq: {frame}",
                );
            }
            let record = state.records.read(&key).expect("held").expect("seeded");
            assert_eq!(
                record["state"]["queue"],
                json!([]),
                "connection_failed cleared the queue: {record}",
            );
            assert_eq!(
                record["state"]["queue_ended"],
                json!({
                    "text": "one",
                    "state": "not_sent",
                    "reason": "the session ended before this prompt ran",
                    "source": "you",
                }),
                "and folded its ending line: {record}",
            );
            assert_eq!(
                record["mcp_operation_error"]["server_name"],
                json!("srv"),
                "mcp_operation_error still landed: {record}",
            );
            assert_eq!(
                record["header"]["context"]["percent"],
                json!(0.5),
                "the record-rebuilt frame folded too: {record}",
            );
            assert_eq!(record["header"]["seq"], json!(5), "every repair number folded: {record}");
        }
        assert!(inbound_frames(&mut rx).is_empty(), "nothing reaches a parked page live");

        bridge.heartbeat(Some(false));
        let flushed = inbound_frames(&mut rx);
        assert_eq!(flushed.len(), 1, "the hidden beat hands the page-only frame over: {flushed:?}");
        assert_eq!(flushed[0], json!({ "kind": "update", "update": mcp.clone() }));
    }

    /// **A repair answer carrying only unfolded frames still gaps and parks
    /// them all unnumbered.** The record rebuilds none of them, so the page
    /// must get every one back on return.
    #[tokio::test]
    async fn a_parked_repair_with_only_unfolded_frames_keeps_every_frame() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.heartbeat(Some(true));
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);

        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "seat_frames",
                "slot": slot(),
                "epoch": "occ",
                "frames": [
                    {
                        "seq": 5,
                        "update": {
                            "notice": {
                                "key": seat()["session"],
                                "id": "n1",
                                "severity": "info",
                                "text": "one",
                            },
                        },
                    },
                    {
                        "seq": 6,
                        "update": {
                            "peer_envelope_appended": {
                                "key": seat()["session"],
                                "wrapped": {},
                                "uuid": "u1",
                            },
                        },
                    },
                ],
            }),
        )
        .await;
        {
            let state = bridge.lock();
            assert!(state.stream_gap, "a parked repair answer sets the gap");
            assert_eq!(state.parked.len(), 2, "both unfolded frames park");
            for (frame, _) in &state.parked {
                assert_eq!(frame["kind"], json!("update"));
                assert!(frame.get("seq").is_none(), "no envelope number is parked: {frame}");
            }
            assert!(state.parked[0].0["update"].get("notice").is_some());
            assert!(state.parked[1].0["update"].get("peer_envelope_appended").is_some());
        }
        assert!(inbound_frames(&mut rx).is_empty());

        bridge.heartbeat(Some(false));
        let flushed = inbound_frames(&mut rx);
        assert_eq!(flushed.len(), 2, "a hidden beat flushes both unfolded updates: {flushed:?}");
        assert!(flushed.iter().all(|frame| frame.get("seq").is_none()));
    }

    /// **A live frame cannot overtake the parked ring.** A non-empty ring
    /// keeps `forward_locked` parked even when the page reads fresh, so the
    /// older frames go first; the visible beat drains the ring in the same
    /// critical section that makes the page fresh.
    #[test]
    fn a_live_frame_cannot_overtake_the_parked_ring() {
        let (bridge, mut rx) = bridge();
        bridge.heartbeat(Some(true));
        park(&bridge);
        let older = json!({
            "kind": "update",
            "update": { "tasks_changed": { "key": seat()["session"], "tasks": [] } },
        });
        let newer = json!({
            "kind": "update",
            "update": { "service_status": { "severity": "info", "message": "two" } },
        });
        deliver(&bridge, older.clone());
        {
            let mut state = bridge.lock();
            assert_eq!(state.parked.len(), 1, "precondition: the older frame is parked");
            // The page reads fresh while the ring still holds a frame.
            state.visible = true;
            state.last_beat = Some(Instant::now());
            state.suppressed = 0;
        }
        deliver(&bridge, newer.clone());
        assert!(
            inbound_frames(&mut rx).is_empty(),
            "a live frame was emitted ahead of the parked ring",
        );
        {
            let state = bridge.lock();
            assert_eq!(
                state.parked.len(),
                2,
                "the live frame parked behind the older one: {:?}",
                state.parked,
            );
            assert_eq!(state.parked[0].0, older, "the older frame stays first");
            assert_eq!(state.parked[1].0, newer, "the live frame queues behind it");
        }
        bridge.heartbeat(Some(true));
        let inbound = inbound_frames(&mut rx);
        assert_eq!(
            inbound,
            vec![older, newer],
            "the visible beat drains the ring in arrival order"
        );
        assert!(bridge.lock().parked.is_empty(), "the visible beat drained the ring");
    }

    /// **No anchors without a stream gap.** A park that held only an
    /// unnumbered update crossed no numbered seat frame, `seat_frames` answer
    /// or withheld held-seat snapshot, so the page owes no resume anchors;
    /// the stale beat still reconciles the drawn seat.
    #[tokio::test]
    async fn no_anchors_without_a_stream_gap() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);

        park(&bridge);
        sent(&bridge, context_usage(0.5)).await;
        assert!(!bridge.lock().stream_gap, "an unnumbered update opens no gap");
        bridge.heartbeat(Some(true));
        let inbound = inbound_frames(&mut rx);
        assert!(
            inbound.iter().all(|frame| frame["kind"] != json!("seat_anchors")),
            "nothing numbered was parked, so no anchors are owed: {inbound:?}",
        );
        let caught = inbound
            .iter()
            .find(|frame| frame["kind"] == json!("snapshot"))
            .expect("the stale beat still catches the drawn seat up");
        assert_eq!(caught["subject"], seat());
        assert_eq!(caught["provenance"]["kind"], json!("handoff"));
    }

    /// **An open socket while visible emits the anchors a park owed.** A
    /// socket opening replays the ring without a visible heartbeat in
    /// between, so the anchors go ahead of the drained frames; and a fresh
    /// page instance (`connect`) owes no anchor for the old page's gap.
    #[tokio::test]
    async fn an_open_socket_while_visible_emits_the_anchors_a_park_owed() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);

        // A numbered frame lands while the page is stale, so it goes into the
        // parked ring stripped and opens the stream gap the open must answer.
        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 2,
                "span": 1,
                "update": {
                    "context_usage_snapshot": { "percentage": 0.25, "key": seat()["session"] },
                },
            }),
        )
        .await;
        assert!(inbound_frames(&mut rx).is_empty(), "the parked update is held, not emitted");
        {
            let state = bridge.lock();
            assert!(state.stream_gap, "the parked number owes anchors");
            assert_eq!(state.parked.len(), 1, "the stripped update is in the ring");
            assert!(state.parked[0].0.get("seq").is_none(), "the parked update is unnumbered");
        }

        let id = bridge.lock().socket_id;
        bridge.socket_event(id, SocketEvent::Status(Status::Open));
        let inbound = inbound_frames(&mut rx);
        let kinds: Vec<Value> = inbound.iter().map(|frame| frame["kind"].clone()).collect();
        assert_eq!(
            kinds,
            vec![json!("seat_anchors"), json!("update")],
            "the anchors go ahead of the drained ring: {inbound:?}",
        );
        let seats = inbound[0]["seats"].as_array().expect("the anchors carry seats");
        assert_eq!(seats.len(), 1, "one held seat is anchored: {inbound:?}");
        assert_eq!(seats[0]["slot"], slot());
        assert_eq!(seats[0]["session_id"], json!("occ"));
        assert_eq!(seats[0]["seq"], json!(3), "the record folded the parked seq 2");
        assert!(inbound[1].get("seq").is_none(), "the drained update carries no number");
        assert_eq!(
            inbound[1]["update"]["context_usage_snapshot"]["percentage"],
            json!(0.25),
            "the stripped update follows the anchors: {inbound:?}",
        );
        assert!(!bridge.lock().stream_gap, "the anchors spend the gap");

        bridge.lock().stream_gap = true;
        bridge.connect(server.url.clone());
        assert!(
            !bridge.lock().stream_gap,
            "a new page instance owes no anchor for the old page's gap",
        );
    }

    /// **A new page instance's connect clears the park's stream gap.** The
    /// parked numbered frame owes anchors to the old page; the fresh
    /// connection starts with none and its first beat emits no `seat_anchors`.
    #[tokio::test]
    async fn a_connect_clears_the_parked_stream_gap() {
        let first = stub().await;
        let second = stub().await;
        let (bridge, mut rx) = bridge();
        let old = bridge.connect(first.url.clone());
        connected(&bridge).await;
        bridge.heartbeat(Some(true));
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);

        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 2,
                "span": 1,
                "update": {
                    "context_usage_snapshot": { "percentage": 0.5, "key": seat()["session"] },
                },
            }),
        )
        .await;
        assert!(bridge.lock().stream_gap, "precondition: the parked number set the gap");

        let live = bridge.connect(second.url.clone());
        connected(&bridge).await;
        assert_ne!(old, live, "precondition: the connect replaced the socket");
        assert!(!bridge.lock().stream_gap, "connect cleared the old page's stream gap");
        drain(&mut rx);

        bridge.heartbeat(Some(true));
        let inbound = inbound_frames(&mut rx);
        assert!(
            inbound.iter().all(|frame| frame["kind"] != json!("seat_anchors")),
            "a fresh connection's first beat owes no anchors: {inbound:?}",
        );
        assert!(!bridge.lock().stream_gap, "the beat did not reopen the gap");
    }

    /// **The anchors go out before the parked ring and the catch-up.** A
    /// direct visible beat after a park emits `seat_anchors`, then the
    /// stripped parked frame, then the reconciled snapshot.
    #[tokio::test]
    async fn anchors_go_out_before_the_parked_ring_and_the_catch_up() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);

        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 2,
                "span": 1,
                "update": {
                    "context_usage_snapshot": { "percentage": 0.25, "key": seat()["session"] },
                },
            }),
        )
        .await;
        bridge.heartbeat(Some(true));
        let inbound = inbound_frames(&mut rx);
        let kinds: Vec<Value> = inbound.iter().map(|frame| frame["kind"].clone()).collect();
        assert_eq!(
            kinds,
            vec![json!("seat_anchors"), json!("update"), json!("snapshot")],
            "anchors, the stripped frame, then the catch-up: {inbound:?}",
        );
        let seats = inbound[0]["seats"].as_array().expect("the anchors carry seats");
        assert_eq!(seats.len(), 1);
        assert_eq!(seats[0]["session_id"], json!("occ"));
        assert_eq!(seats[0]["seq"], json!(3), "the record folded the seq 2 frame");
        assert!(inbound[1].get("seq").is_none(), "the flushed frame carries no number");
        assert_eq!(inbound[1]["update"]["context_usage_snapshot"]["percentage"], json!(0.25));
        assert_eq!(inbound[2]["provenance"]["kind"], json!("handoff"));
    }

    /// **Every held seat with a numbered record is anchored; non-seats and
    /// seq-less records are skipped.** `session_id` is null when the record's
    /// header has none.
    #[tokio::test]
    async fn seat_anchors_carry_every_numbered_held_seat_and_skip_the_rest() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let other =
            json!({ "session": { "org": "Busytools", "project": "forge", "label": "other" } });
        let bare =
            json!({ "session": { "org": "Busytools", "project": "forge", "label": "bare" } });
        bridge.heartbeat(Some(true));
        bridge.subscribe(seat(), true, false);
        bridge.subscribe(other.clone(), true, false);
        bridge.subscribe(json!("home"), true, false);
        bridge.subscribe(bare.clone(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": {
                    "session_id": "occ-a",
                    "seq": 5,
                    "context": { "percent": 0.1 },
                },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        sent(
            &bridge,
            json!({
                "kind": "snapshot",
                "subject": other,
                "data": {
                    "header": { "seq": 9 },
                    "conversation": { "turns": [] },
                },
            }),
        )
        .await;
        sent(&bridge, home_snapshot(json!({ "boot_id": "run-1", "agents": [] }))).await;
        sent(
            &bridge,
            json!({
                "kind": "snapshot",
                "subject": bare,
                "data": { "header": { "seq": null }, "conversation": { "turns": [] } },
            }),
        )
        .await;
        drain(&mut rx);

        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 5,
                "span": 1,
                "update": {
                    "context_usage_snapshot": { "percentage": 0.25, "key": seat()["session"] },
                },
            }),
        )
        .await;
        bridge.heartbeat(Some(true));
        let inbound = inbound_frames(&mut rx);
        let anchors = inbound
            .iter()
            .find(|frame| frame["kind"] == json!("seat_anchors"))
            .expect("the park owed anchors");
        let seats = anchors["seats"].as_array().expect("the anchors carry seats");
        assert_eq!(seats.len(), 2, "only the two numbered seats anchor: {anchors}");
        assert_eq!(
            seats[0],
            json!({ "slot": slot(), "session_id": "occ-a", "seq": 6 }),
            "the first seat carries its record's session_id and folded seq",
        );
        assert_eq!(
            seats[1],
            json!({ "slot": other["session"], "session_id": null, "seq": 9 }),
            "a header with no session_id anchors null",
        );
    }

    /// **The gap is spent by the first return.** A second visible heartbeat
    /// after anchors and catch-up emits neither a second anchors frame nor a
    /// second snapshot.
    #[tokio::test]
    async fn a_second_visible_beat_spends_the_gap_without_another_hand_off() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.heartbeat(Some(true));
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": {
                    "session_id": "occ",
                    "seq": 1,
                    "context": { "percent": 0.1 },
                },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);

        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 1,
                "span": 1,
                "update": {
                    "context_usage_snapshot": { "percentage": 0.5, "key": seat()["session"] },
                },
            }),
        )
        .await;
        bridge.heartbeat(Some(true));
        let first = inbound_frames(&mut rx);
        let kinds: Vec<Value> = first.iter().map(|frame| frame["kind"].clone()).collect();
        assert_eq!(
            kinds.first().cloned(),
            Some(json!("seat_anchors")),
            "the return opens with anchors: {first:?}",
        );
        assert!(
            first.iter().any(|frame| frame["kind"] == json!("snapshot")),
            "and hands the drawn seat its catch-up: {first:?}",
        );
        assert!(!bridge.lock().stream_gap, "the return spent the gap");

        bridge.heartbeat(Some(true));
        let second = inbound_frames(&mut rx);
        assert!(
            second.iter().all(|frame| frame["kind"] != json!("seat_anchors")),
            "a second beat emits no second anchors: {second:?}",
        );
        assert!(
            second.iter().all(|frame| frame["kind"] != json!("snapshot")),
            "and no second catch-up snapshot: {second:?}",
        );
    }

    /// **A hidden reconnect then a quick return still reconciles.** The open
    /// stamps the pulse and clears `suppressed`, so a visible beat inside
    /// `FRESH_MS` sees neither a spell nor a wake's count; the parked stream
    /// gap alone forces the anchors and the catch-up snapshot.
    #[tokio::test]
    async fn a_hidden_reconnect_then_a_quick_return_still_reconciles() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);

        park(&bridge);
        bridge.heartbeat(Some(false));
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 2,
                "span": 1,
                "update": {
                    "context_usage_snapshot": { "percentage": 0.25, "key": seat()["session"] },
                },
            }),
        )
        .await;
        assert!(bridge.lock().stream_gap, "the parked number set the gap");
        let id = bridge.lock().socket_id;
        bridge.socket_event(id, SocketEvent::Status(Status::Open));
        {
            let state = bridge.lock();
            assert!(state.stream_gap, "a hidden open leaves the gap for the return");
            assert_eq!(state.suppressed, 0, "the open cleared the count");
            assert!(
                state.last_beat.is_some_and(|at| at.elapsed() < Duration::from_millis(FRESH_MS)),
                "the open stamped the pulse, so the beat is not a spell",
            );
        }
        drain(&mut rx);

        bridge.heartbeat(Some(true));
        let inbound = inbound_frames(&mut rx);
        assert_eq!(
            inbound.first().map(|frame| frame["kind"].clone()),
            Some(json!("seat_anchors")),
            "the gap still emits the anchors: {inbound:?}",
        );
        let seats = inbound[0]["seats"].as_array().expect("the anchors carry seats");
        assert_eq!(seats.len(), 1);
        assert_eq!(seats[0]["session_id"], json!("occ"));
        assert_eq!(seats[0]["seq"], json!(3));
        let caught = inbound
            .iter()
            .find(|frame| frame["kind"] == json!("snapshot"))
            .expect("the gap forces the hand-off snapshot after the anchors");
        assert_eq!(caught["subject"], seat());
        assert_eq!(caught["provenance"]["kind"], json!("handoff"));
    }

    /// **An older page's beat still reconciles.** The visibility flag is new,
    /// and a page that does not send it must not be parked for ever: absent
    /// means visible, which is the behaviour every build had before it.
    #[tokio::test]
    async fn a_beat_with_no_visibility_flag_is_a_visible_one() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(None);
        assert_eq!(
            replayed(&mut rx),
            vec![seat()],
            "a beat that says nothing about visibility is the old page's, and reconciles"
        );
    }

    /// **A reconcile replays the drawn seat and no other** (#2944). Fifteen
    /// seats' records landing together was 34 MB folded on the page's main
    /// thread, and fourteen of them were seats nobody was drawing. A seat
    /// nobody draws is handed its copy when it is drawn, not before.
    #[tokio::test]
    async fn a_reconcile_replays_only_the_seat_on_screen() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        let other =
            json!({ "session": { "org": "Busytools", "project": "forge", "label": "other" } });
        bridge.subscribe(seat(), true, false);
        bridge.subscribe(other.clone(), true, false);
        // Both seats hold a record the reconcile could replay.
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        sent(
            &bridge,
            json!({
                "kind": "snapshot",
                "subject": other,
                "data": { "conversation": { "turns": [] } },
            }),
        )
        .await;
        bridge.showing(Some(slot()));
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        assert_eq!(
            replayed(&mut rx),
            vec![seat()],
            "the drawn seat's record is the only one that comes back"
        );
    }

    /// **A stale beat with no seat drawn replays nothing** (#2944). A visited
    /// seat stays subscribed and folded for the connection's life, so `held`
    /// is populated while the page is on the home or the board - and a wake
    /// there is a stale beat with no seat being drawn. Handing every held
    /// record back on one is the whole 34 MB burst, and no seat is owed it.
    #[tokio::test]
    async fn a_stale_beat_with_no_seat_drawn_replays_nothing() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        let other =
            json!({ "session": { "org": "Busytools", "project": "forge", "label": "other" } });
        bridge.subscribe(seat(), true, false);
        bridge.subscribe(other.clone(), true, false);
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        sent(
            &bridge,
            json!({
                "kind": "snapshot",
                "subject": other,
                "data": { "conversation": { "turns": [] } },
            }),
        )
        .await;
        // The page is on a route with no seat on it.
        bridge.showing(None);
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        assert!(replayed(&mut rx).is_empty(), "no seat is being drawn, so no record comes back");
    }

    /// **A mark waits for a record, and dies with the subscription it was
    /// about.** The handover spends it only on a record actually handed, so a
    /// seat whose read never answered keeps it for the draw that finds one;
    /// a seat let go and rejoined is answered whole by its new subscribe, so
    /// the old mark must not outlive the record it was set for.
    #[tokio::test]
    async fn a_mark_waits_for_a_record_and_dies_with_the_subscription() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        bridge.subscribe(seat(), true, false);
        let key = crate::records::subject_key(&seat());
        // Nothing answered this subscribe: the seat is held with no record.
        bridge.showing(Some(slot()));
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));
        assert!(
            bridge.lock().behind.contains(&key),
            "the drawn seat with no record keeps its mark"
        );
        assert!(replayed(&mut rx).is_empty(), "and nothing is handed for it");
        bridge.showing(Some(slot()));
        assert!(
            bridge.lock().behind.contains(&key),
            "a draw that found nothing does not spend the mark"
        );

        // The record lands: its answer spends the mark, and a draw after it
        // hands nothing over - the page's own answer was the record.
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        drain(&mut rx);
        assert!(!bridge.lock().behind.contains(&key), "the answer spends the mark");
        bridge.showing(Some(slot()));
        assert!(
            replayed(&mut rx).is_empty(),
            "the page's own answer was the record, not a second hand-off"
        );

        // Released outright, and then by its last reader: either way the
        // record the mark was about is gone. **No seat is drawn**, so the
        // stale beat marks without replaying and the mark is still standing
        // when the release lands.
        bridge.showing(None);
        park(&bridge);
        bridge.heartbeat(Some(true));
        assert!(bridge.lock().behind.contains(&key));
        bridge.release(&seat());
        assert!(!bridge.lock().behind.contains(&key), "a release takes the mark with the record");

        bridge.subscribe(seat(), true, false);
        park(&bridge);
        bridge.heartbeat(Some(true));
        assert!(bridge.lock().behind.contains(&key));
        bridge.unsubscribe(&seat());
        assert!(!bridge.lock().behind.contains(&key), "so does the last reader letting go");
    }

    /// **A seat drawn after a park is handed what it missed, at the moment it
    /// is drawn** (#2944). The reconcile no longer replays a background seat,
    /// so the record folded here while the page was away is what answers the
    /// switch - and nothing the parked stream carried is lost with it.
    #[tokio::test]
    async fn a_seat_drawn_after_a_park_is_handed_what_it_missed() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        let other =
            json!({ "session": { "org": "Busytools", "project": "forge", "label": "other" } });
        bridge.subscribe(seat(), true, false);
        bridge.subscribe(other.clone(), true, false);
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        sent(
            &bridge,
            json!({
                "kind": "snapshot",
                "subject": other,
                "data": {
                    "header": { "context": { "percent": 0.1 } },
                    "conversation": { "turns": [] },
                },
            }),
        )
        .await;
        bridge.showing(Some(slot()));
        drain(&mut rx);
        // The page goes away, and a frame for the seat it is NOT drawing
        // arrives while it is gone: the record folds it, the page does not see
        // it. The chat row is the one the ring deliberately holds back, so the
        // record's conversation is the only copy of it.
        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": {
                    "context_usage_snapshot": { "percentage": 0.5, "key": other["session"] },
                },
            }),
        )
        .await;
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": {
                    "chat_appended": {
                        "msg": {
                            "type": "user",
                            "uuid": "u1",
                            "message": {
                                "role": "user",
                                "content": [{ "type": "text", "text": "hello" }],
                            },
                        },
                        "key": other["session"],
                    },
                },
            }),
        )
        .await;
        bridge.heartbeat(Some(true));
        assert!(
            !replayed(&mut rx).contains(&other),
            "the drawn seat's reconcile does not carry the background seat's record"
        );
        // The person switches to it: the record comes back with the frame the
        // park withheld, its own page riding the same snapshot.
        bridge.showing(Some(other["session"].clone()));
        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(caught["subject"], other, "the drawn seat is handed its record");
        assert_eq!(
            caught["data"]["header"]["context"]["percent"],
            json!(0.5),
            "with the parked frame folded into the record it hands over"
        );
        assert_eq!(
            caught["provenance"]["kind"],
            json!("handoff"),
            "the snapshot is the hand-off it is"
        );
        assert_eq!(
            caught["data"]["conversation"]["turns"][0]["messages"][0]["uuid"],
            json!("u1"),
            "and it carries the chat row the park withheld"
        );
        // **The mark is spent, not standing**: a route that restates the same
        // seat is not a second catch-up.
        bridge.showing(Some(other["session"].clone()));
        assert!(replayed(&mut rx).is_empty(), "a second showing hands nothing over");
    }

    /// **A parked seat's patch is folded into the record the catch-up hands
    /// over.** The reconcile drains the parked patch frames to the page, so a
    /// record built without folding them hands back the fields from before
    /// the patch - how the review canvas came to show pre-park rounds, with
    /// no later patch to re-send them.
    #[tokio::test]
    async fn a_parked_seats_patch_is_folded_into_the_catch_up_record() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        bridge.subscribe(seat(), true, false);
        sent(
            &bridge,
            snapshot(json!({
                "conversation": { "turns": [] },
                "reviews": { "threads": { "state": "read", "value": [] } },
            })),
        )
        .await;
        bridge.showing(Some(slot()));
        drain(&mut rx);

        // The page goes away; the seat's reviews move and the move crosses as
        // a patch, parked like every other frame.
        park(&bridge);
        sent(
            &bridge,
            json!({
                "kind": "patch",
                "subject": seat(),
                "data": {
                    "reviews": {
                        "threads": {
                            "state": "read",
                            "value": [{ "id": "t-during" }],
                        },
                    },
                },
            }),
        )
        .await;
        bridge.heartbeat(Some(true));
        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(caught["subject"], seat(), "the drawn seat is handed its record");
        assert_eq!(
            caught["data"]["reviews"]["threads"]["value"][0]["id"],
            json!("t-during"),
            "the parked patch was not folded into the catch-up record",
        );
    }

    /// **A refresh re-declares what was HELD, not a capability of its own.**
    /// `(true, true)` here escalated a seat watched without flags, and the
    /// core parks turns on whatever answered.
    #[tokio::test]
    async fn a_refresh_re_declares_the_held_declaration() {
        let mut server = stub().await;
        let (bridge, mut rx) = bridge();
        bridge.connect(server.url.clone());
        bridge.subscribe(seat(), false, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;
        sent(&bridge, snapshot(json!({ "a": 1 }))).await;
        event(&mut rx, is_inbound()).await;
        // A REPLACES frame: the seat is asked for again.
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": { "session_replaced": { "key": seat()["session"] } },
            }),
        )
        .await;
        let _ = server.heard_until(|v| v["kind"] == "unsubscribe").await;
        let again = server.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(again["what"], seat(), "the same subject comes back");
        assert_eq!(again["answering"], false, "with the declaration it was held under");
    }

    /// **A refresh for an unkeyable subject is dropped whole and answers
    /// false.** A malformed subject keys empty, and minting an ask for a
    /// frame the socket will drop would leave a ledger entry nothing ever
    /// answers; the false return lets the page stop re-arming its read bound,
    /// and the WARN names the bounded subject and the page instance. A keyed
    /// refresh still answers true and records its ask.
    #[tokio::test]
    async fn an_empty_key_refresh_records_no_ask() {
        let mut server = stub().await;
        let (bridge, _rx) = bridge();
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let live = bridge.lock().socket_id;
        let before = {
            let state = bridge.lock();
            (state.asks.len(), state.known.len())
        };
        let long = json!({ "session": { "org": "o".repeat(500) } });
        let logged: Vec<String> = {
            let _held = crate::log_capture::capture();
            assert_eq!(
                bridge.refresh(&json!(""), None),
                RefreshOutcome::EmptyKey,
                "an empty-key refresh reported an ask went",
            );
            assert_eq!(
                bridge.refresh(&json!({}), None),
                RefreshOutcome::EmptyKey,
                "a keyless refresh reported an ask went",
            );
            assert!(
                !crate::commands::refresh_and_log(&bridge, &json!(""), None, Some(live)),
                "an empty-key refresh answered the page true",
            );
            assert!(
                !crate::commands::refresh_and_log(&bridge, &long, None, None),
                "a long keyless refresh answered the page true",
            );
            crate::log_capture::lines()
                .into_iter()
                .filter(|line| line.contains("event_name bridge_refresh_empty_key"))
                .collect()
        };
        let after = {
            let state = bridge.lock();
            (state.asks.len(), state.known.len())
        };
        assert_eq!(after, before, "an empty-key refresh grew the ask ledger");
        assert_eq!(logged.len(), 2, "each dropped refresh logged once: {logged:?}");
        assert!(
            logged.iter().all(|line| line.contains("subject")),
            "the warning names the subject: {logged:?}",
        );
        assert!(
            logged.iter().any(|line| line.contains(&format!("instance Some({live})"))),
            "the warning names the page instance: {logged:?}",
        );
        assert!(
            logged.iter().any(|line| line.contains("instance None")),
            "the warning names an absent instance: {logged:?}",
        );
        assert!(
            logged.iter().all(|line| line.len() < 400),
            "the malformed subject is bounded: {logged:?}",
        );
        assert!(
            logged.iter().all(|line| !line.contains(&"o".repeat(201))),
            "the raw unbounded subject reached the log: {logged:?}",
        );
        assert!(
            logged.iter().any(|line| line.contains("...")),
            "a bounded subject says it was cut: {logged:?}",
        );
        let heard = heard_quiet(&mut server).await;
        assert!(heard.is_empty(), "an empty-key refresh crossed the wire: {heard:?}");
        assert_eq!(
            bridge.refresh(&seat(), None),
            RefreshOutcome::Sent,
            "a keyed refresh reported its ask went",
        );
        assert!(
            bridge.lock().asks.values().any(|wire| wire.key == records::subject_key(&seat())),
            "a keyed refresh recorded its ask",
        );
    }

    /// **A refresh answers the cause it was dropped for**: `Sent` for the
    /// live socket, `StaleInstance` for a replaced page instance, `EmptyKey`
    /// for a subject naming nothing, and `NoSocket` when no connection is
    /// open. Only `Sent` is the bool the page receives.
    #[tokio::test]
    async fn refresh_answers_the_cause_it_dropped_for() {
        let offline = bridge().0;
        assert_eq!(
            offline.refresh_if(None, &json!("home"), None),
            RefreshOutcome::NoSocket,
            "a refresh with no socket is named no-socket",
        );
        assert_eq!(
            offline.refresh_if(Some(9), &json!("home"), None),
            RefreshOutcome::StaleInstance,
            "a refresh naming an instance with no live socket is stale",
        );
        assert_eq!(
            offline.refresh(&json!(""), None),
            RefreshOutcome::EmptyKey,
            "an unkeyable refresh is named empty-key",
        );
        assert_eq!(offline.refresh(&json!("home"), None), RefreshOutcome::NoSocket);
        assert!(!RefreshOutcome::NoSocket.sent(), "only Sent is the page's true");
        assert!(!RefreshOutcome::StaleInstance.sent());
        assert!(!RefreshOutcome::EmptyKey.sent());
        assert!(RefreshOutcome::Sent.sent());

        let server = stub().await;
        let (bridge, _rx) = bridge();
        let live = bridge.connect(server.url.clone());
        connected(&bridge).await;
        assert_eq!(
            bridge.refresh_if(Some(live), &json!("home"), None),
            RefreshOutcome::Sent,
            "the live instance's refresh is sent",
        );
        assert_eq!(
            bridge.refresh_if(Some(live.wrapping_add(1)), &json!("home"), None),
            RefreshOutcome::StaleInstance,
            "a replaced instance's refresh is named stale",
        );
        assert_eq!(
            bridge.refresh(&json!(""), None),
            RefreshOutcome::EmptyKey,
            "an unkeyable refresh is named empty-key",
        );
        assert_eq!(
            bridge.refresh(&json!("home"), None),
            RefreshOutcome::Sent,
            "a keyed refresh on an open socket is sent",
        );
    }

    /// **Each dropped refresh cause logs as itself with its instance**: a
    /// stale instance and an absent socket at `debug` on the bridge target
    /// (kept readable in `forge.log`), an unkeyable subject at `warn`; a
    /// sent refresh logs no drop line and answers the page true.
    #[tokio::test]
    async fn refresh_causes_log_distinctly_and_answer_the_page_bool() {
        let offline = bridge().0;
        let server = stub().await;
        let (bridge, _rx) = bridge();
        let live = bridge.connect(server.url.clone());
        connected(&bridge).await;
        let records: Vec<crate::log_capture::Line> = {
            let _held = crate::log_capture::capture();
            assert!(
                crate::commands::refresh_and_log(&bridge, &json!("home"), None, Some(live)),
                "a sent refresh answered the page false",
            );
            assert!(
                !crate::commands::refresh_and_log(
                    &bridge,
                    &json!("home"),
                    None,
                    Some(live.wrapping_add(1)),
                ),
                "a stale refresh answered the page true",
            );
            assert!(
                !crate::commands::refresh_and_log(&offline, &json!("home"), None, None),
                "a no-socket refresh answered the page true",
            );
            assert!(
                !crate::commands::refresh_and_log(&offline, &json!(""), None, None),
                "an empty-key refresh answered the page true",
            );
            crate::log_capture::records()
        };
        let refresh_lines: Vec<&crate::log_capture::Line> = records
            .iter()
            .filter(|line| {
                line.message.contains("client_refresh_") || line.message.contains("bridge_refresh_")
            })
            .collect();
        assert_eq!(
            refresh_lines.len(),
            3,
            "sent logs nothing and each drop logs one line: {records:?}",
        );
        let stale = refresh_lines
            .iter()
            .find(|line| line.message.contains("event_name client_refresh_stale"))
            .unwrap_or_else(|| panic!("the stale cause is missing: {records:?}"));
        assert_eq!(stale.level, tauri_plugin_log::log::Level::Debug, "a replaced page is debug");
        assert!(
            stale.message.contains(&format!("instance Some({})", live.wrapping_add(1))),
            "the stale line names the page instance: {}",
            stale.message,
        );
        let no_socket = refresh_lines
            .iter()
            .find(|line| line.message.contains("event_name client_refresh_no_socket"))
            .unwrap_or_else(|| panic!("the no-socket cause is missing: {records:?}"));
        assert_eq!(no_socket.level, tauri_plugin_log::log::Level::Debug);
        assert!(
            no_socket.message.contains("instance None"),
            "the no-socket line names the page instance: {}",
            no_socket.message,
        );
        let empty = refresh_lines
            .iter()
            .find(|line| line.message.contains("event_name bridge_refresh_empty_key"))
            .unwrap_or_else(|| panic!("the empty-key cause is missing: {records:?}"));
        assert_eq!(
            empty.level,
            tauri_plugin_log::log::Level::Warn,
            "an unkeyable subject is the actionable drop",
        );
        assert!(
            empty.message.contains("instance None"),
            "the empty-key line names the page instance: {}",
            empty.message,
        );
        assert!(
            empty.message.contains("subject"),
            "the empty-key line names the dropped subject: {}",
            empty.message,
        );
    }

    /// **An ask frame is answered by the home patch, not by a whole roster
    /// read.** The shell already forwards the delta stream (#3102), and the
    /// server marks the home dirty for every ask, so the read here was a
    /// second whole encode of a roster the patch had already moved. The
    /// held copy must still take the row, or a parked page's banner never
    /// raises.
    #[tokio::test]
    async fn an_ask_frame_issues_no_home_read_and_its_patch_raises_it() {
        let (bridge, mut rx, recorded) = bridge_recording();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("home"), true, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;
        // A beat this instant is what the page's timer wrote before the
        // display slept - and the page is already frozen behind it.
        bridge.heartbeat(Some(true));

        // The launch's own read seeds and announces nothing.
        sent(&bridge, home_snapshot(json!({ "boot_id": "run-1", "agents": [] }))).await;
        assert!(recorded.take().is_empty(), "launch is not news");

        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": {
                    "permission_request": {
                        "key": seat()["session"],
                        "tool_id": "tu-1",
                        "request": {},
                    }
                },
            }),
        )
        .await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), server.heard.recv()).await.is_err(),
            "the ask frame asks for no whole roster read",
        );

        sent(
            &bridge,
            home_patch(&json!({
                "agents": [{
                    "op": "set",
                    "id": slot(),
                    "record": {
                        "slot": slot(),
                        "pending": "permission",
                        "pending_depth": 1,
                        "pending_seq": 1,
                    },
                }],
            })),
        )
        .await;
        assert_eq!(
            recorded.take(),
            vec![(
                SessionSlot::orchestrator("Busytools", "forge"),
                crate::notify::AskKind::Permission
            )],
            "the patch the shell forwarded moved the held roster, and the ask is raised",
        );
        // Rule 25: the page still sees the frame itself.
        let ClientEvent::Inbound(seen) = event(&mut rx, is_inbound_kind("patch")).await else {
            unreachable!("filtered to a patch");
        };
        assert_eq!(seen["subject"], json!("home"), "the page draws the home patch as itself");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), server.heard.recv()).await.is_err(),
            "the folded patch issues no whole roster read",
        );
    }

    /// **A home patch this build cannot place is answered with one whole
    /// read**, the way the page's own fold answers the same shape: the held
    /// roster must not stand a field behind everything a newer server writes.
    /// **One read per gap**: a second unreadable patch behind the first waits
    /// for its answer rather than buying a whole encode each.
    #[tokio::test]
    async fn an_unreadable_home_patch_asks_for_one_whole_read() {
        let mut server = stub().await;
        let (bridge, _rx) = bridge();
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("home"), true, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;
        sent(&bridge, home_snapshot(json!({ "boot_id": "run-1", "agents": [] }))).await;

        let unreadable = || home_patch(&json!({ "agents": [{ "op": "weird", "id": slot() }] }));
        sent(&bridge, unreadable()).await;
        sent(&bridge, unreadable()).await;
        let _ = server.heard_until(|v| v["kind"] == "unsubscribe").await;
        let again = server.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(again["what"], json!("home"), "the patch that could not be folded is re-read");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), server.heard.recv()).await.is_err(),
            "the second unreadable patch waited for the read it already had",
        );

        // **The answer takes the mark off.** A gap after it is a fresh read,
        // which is what proves the coalescing cannot strand its mark.
        sent(&bridge, home_snapshot(json!({ "boot_id": "run-1", "agents": [] }))).await;
        sent(&bridge, unreadable()).await;
        let _ = server.heard_until(|v| v["kind"] == "unsubscribe").await;
        let third = server.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(third["what"], json!("home"), "the gap after the answer is read anew");
    }

    /// **A screen holding no home reads nothing.** The connect screen has no
    /// roster behind it, so an unplaceable home patch there must put no read
    /// on the wire: the shell would otherwise subscribe a subject the view
    /// never asked for.
    #[tokio::test]
    async fn an_unreadable_home_patch_on_a_screen_holding_no_home_reads_nothing() {
        let mut server = stub().await;
        let (bridge, _rx) = bridge();
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        // **The control**: this bridge does put frames on the wire, so the
        // silence below is the home guard's and not a dead connection.
        bridge.subscribe(seat(), false, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;

        sent(&bridge, home_patch(&json!({ "agents": [{ "op": "weird", "id": slot() }] }))).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), server.heard.recv()).await.is_err(),
            "a screen holding no home asks for no read",
        );
    }

    /// **A gap read is pinned to the socket the patch arrived on.** The arm
    /// re-checks the connection under the same guard that mints the ask, so
    /// a connect swap between the fold and the read can no longer put a home
    /// subscribe on the fresh connection for a patch the old one carried.
    #[tokio::test]
    async fn a_superseded_sockets_home_patch_gap_mints_no_read() {
        let first = stub().await;
        let mut second = stub().await;
        let (bridge, mut rx) = bridge();
        let old = bridge.connect(first.url.clone());
        connected(&bridge).await;
        let live = bridge.connect(second.url.clone());
        connected(&bridge).await;
        assert_ne!(old, live, "precondition: the connect replaced the socket");
        bridge.subscribe(json!("home"), true, false);
        let _ = second.heard_until(|v| v["kind"] == "subscribe").await;
        let ask = wait_for_ask(&bridge, "home").await;
        let mut answer = home_snapshot(json!({ "boot_id": "run-1", "agents": [] }));
        answer["ask"] = json!(ask);
        sent(&bridge, answer).await;
        drain(&mut rx);
        let _ = heard_quiet(&mut second).await;
        assert!(bridge.lock().asks.is_empty(), "precondition: no ask is outstanding");

        {
            let mut state = bridge.lock();
            let minted = Bridge::refresh_if_socket(&mut state, old, &json!("home"), None);
            assert!(!minted, "a superseded socket's gap minted a read");
            assert!(state.asks.is_empty(), "a superseded socket's gap recorded an ask");
        }
        let heard = heard_quiet(&mut second).await;
        assert!(heard.is_empty(), "a superseded socket's gap crossed the live wire: {heard:?}");
        assert!(inbound_frames(&mut rx).is_empty(), "a superseded socket's gap reached the page");

        // The live socket's own gap read still goes.
        {
            let mut state = bridge.lock();
            assert!(
                Bridge::refresh_if_socket(&mut state, live, &json!("home"), None),
                "the live gap read was dropped",
            );
        }
        let heard = heard_quiet(&mut second).await;
        assert_eq!(reads_of(&heard, &json!("home")), 1, "the live gap read crossed: {heard:?}");
        assert!(
            bridge.lock().asks.values().any(|wire| wire.key == "home"),
            "the live gap recorded its ask",
        );
    }

    /// **A task change is the wait's door, and its patch is the door.**
    /// `tasks_changed` marks the home too, so the fleet row's waits arrive in
    /// a home patch - a whole roster read per task set was the second encode
    /// this deletes. The held copy must still take the fleet row.
    #[tokio::test]
    async fn a_task_change_issues_no_home_read_and_its_patch_raises_the_wait() {
        let (bridge, _rx, recorded) = bridge_recording();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("home"), true, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;
        bridge.heartbeat(Some(true));

        sent(&bridge, home_snapshot(waiting_home(&json!([])))).await;
        assert!(recorded.waits().is_empty(), "launch is not news");

        sent(&bridge, board_frame("forge", &json!([{ "id": "t-1", "project_name": "forge" }])))
            .await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), server.heard.recv()).await.is_err(),
            "the task change asks for no whole roster read",
        );

        sent(
            &bridge,
            home_patch(&json!({
                "fleet": [{
                    "op": "set",
                    "id": "forge",
                    "record": {
                        "project": "forge",
                        "attention": [wait("t1", "orchestrator", "sign this off")],
                    },
                }],
            })),
        )
        .await;
        assert_eq!(
            recorded.waits(),
            vec![crate::notify::WaitNotice {
                slot: SessionSlot::orchestrator("Busytools", "forge"),
                task: "t1".to_owned(),
                words: "sign this off".to_owned(),
                more: 0,
            }],
            "the fleet row the patch carried raised its decision wait",
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(200), server.heard.recv()).await.is_err(),
            "the folded patch issues no whole roster read",
        );
    }

    /// **A home read raises the ask it carries.** Deleting the home arm's
    /// raise would leave the roster current and the banner unsent.
    #[tokio::test]
    async fn a_home_read_raises_a_new_ask() {
        let (bridge, _rx, recorded) = bridge_recording();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("home"), true, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;

        // The launch's own read seeds and announces nothing.
        sent(&bridge, home_snapshot(json!({ "boot_id": "run-1", "agents": [] }))).await;
        assert!(recorded.take().is_empty(), "launch is not news");

        sent(
            &bridge,
            home_snapshot(json!({ "boot_id": "run-1", "agents": [asking_row("w1", 1)] })),
        )
        .await;
        assert_eq!(
            recorded.take(),
            vec![(
                SessionSlot::thread("Busytools", "forge", "w1"),
                crate::notify::AskKind::Question
            )],
            "the new ask is the one raised",
        );
    }

    /// One decision wait, as the fleet row carries it.
    fn wait(task: &str, owner: &str, words: &str) -> Value {
        json!({
            "task": task,
            "owner": owner,
            "subject": "the parser",
            "words": words,
            "at": { "secs_since_epoch": 5, "nanos_since_epoch": 0 },
        })
    }

    /// A `tasks_changed` frame for `project`.
    fn board_frame(project: &str, tasks: &Value) -> Value {
        json!({
            "kind": "update",
            "update": {
                "tasks_changed": { "key": { "project": project }, "tasks": tasks },
            },
        })
    }

    /// A home read whose one project holds `waits`.
    fn waiting_home(waits: &Value) -> Value {
        json!({
            "boot_id": "run-1",
            "agents": [],
            "projects": [{ "project": { "org": "Busytools", "name": "forge" } }],
            "fleet": [{ "project": "forge", "attention": waits }],
        })
    }

    /// **A decision wait is news once**, on the same home read the asks ride:
    /// the launch announces none, a raise announces one, and the re-read that
    /// still carries it announces nothing.
    #[tokio::test]
    async fn a_home_read_raises_a_new_decision_wait_once() {
        let (bridge, _rx, recorded) = bridge_recording();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("home"), true, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;

        sent(&bridge, home_snapshot(waiting_home(&json!([])))).await;
        assert!(recorded.waits().is_empty(), "launch is not news");

        sent(
            &bridge,
            home_snapshot(waiting_home(&json!([wait("t1", "orchestrator", "sign this off")]))),
        )
        .await;
        assert_eq!(
            recorded.waits(),
            vec![crate::notify::WaitNotice {
                slot: SessionSlot::orchestrator("Busytools", "forge"),
                task: "t1".to_owned(),
                words: "sign this off".to_owned(),
                more: 0,
            }],
            "the new wait is the one raised",
        );
        sent(
            &bridge,
            home_snapshot(waiting_home(&json!([wait("t1", "orchestrator", "sign this off")]))),
        )
        .await;
        assert_eq!(recorded.waits().len(), 1, "the same wait is not news");
    }

    /// **Clearing the shown seat is what announces the ask it held.** The ask
    /// arrived while the seat was on screen and looked at, so the home read
    /// left it unannounced; the showing that takes it off screen raises it.
    #[tokio::test]
    async fn looking_away_from_the_shown_seat_raises_its_ask() {
        let (bridge, _rx, recorded) = bridge_recording();
        bridge.review_asks(true);
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("home"), true, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;
        bridge.showing(Some(
            json!({ "org": "Busytools", "project": "forge", "label": "orchestrator" }),
        ));

        sent(&bridge, home_snapshot(json!({ "boot_id": "run-1", "agents": [] }))).await;
        sent(
            &bridge,
            home_snapshot(json!({ "boot_id": "run-1", "agents": [asking_row("orchestrator",1)] })),
        )
        .await;
        assert!(recorded.take().is_empty(), "looked at, not announced");

        bridge.showing(None);
        assert_eq!(
            recorded.take(),
            vec![(
                SessionSlot::orchestrator("Busytools", "forge"),
                crate::notify::AskKind::Question
            )],
            "the seat left the screen, so its ask is news",
        );
    }

    /// **A focus event re-evaluates the roster.** The ask on the shown seat
    /// arrived while it was looked at; the event that says the person looked
    /// away is the one that raises it.
    #[tokio::test]
    async fn a_focus_change_raises_the_shown_seats_ask() {
        let (bridge, _rx, recorded) = bridge_recording();
        bridge.review_asks(true);
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("home"), true, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;
        bridge.showing(Some(
            json!({ "org": "Busytools", "project": "forge", "label": "orchestrator" }),
        ));

        sent(&bridge, home_snapshot(json!({ "boot_id": "run-1", "agents": [] }))).await;
        sent(
            &bridge,
            home_snapshot(json!({ "boot_id": "run-1", "agents": [asking_row("orchestrator",1)] })),
        )
        .await;
        assert!(recorded.take().is_empty(), "looked at, not announced");

        bridge.review_asks(false);
        assert_eq!(
            recorded.take(),
            vec![(
                SessionSlot::orchestrator("Busytools", "forge"),
                crate::notify::AskKind::Question
            )],
            "the focus event is what raises the glance",
        );
    }

    /// **A fresh bridge treats the person as looking.** The window is what
    /// activated the app, so the seed is `true` and no event has to arrive
    /// before the first judged roster read. Seeding `false` would announce
    /// every ask on the shown seat as if the person had looked away.
    #[tokio::test]
    async fn a_fresh_bridge_treats_the_person_as_looking() {
        let (bridge, _rx, recorded) = bridge_recording();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("home"), true, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;
        bridge.showing(Some(
            json!({ "org": "Busytools", "project": "forge", "label": "orchestrator" }),
        ));

        sent(&bridge, home_snapshot(json!({ "boot_id": "run-1", "agents": [] }))).await;
        sent(
            &bridge,
            home_snapshot(json!({ "boot_id": "run-1", "agents": [asking_row("orchestrator",1)] })),
        )
        .await;
        assert!(
            recorded.take().is_empty(),
            "no review_asks reached this bridge, so the seed alone keeps the looked-at seat silent",
        );
    }

    /// A subject two page readers hold is re-asked once per OPEN one when the
    /// socket retries: the count is the server's, and one ask would leave the
    /// subject half-watched. **A page re-attach is not that**: the readers
    /// the replaced page left are spent by `Bridge::connect`, and the new
    /// page's own mounts are the attach's reads
    /// (`a_page_reattach_reads_each_subject_once`).
    #[tokio::test]
    async fn a_subject_two_readers_hold_is_re_asked_per_reader() {
        let mut server = stub().await;
        let (bridge, _rx) = bridge();
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("home"), true, false);
        bridge.subscribe(json!("home"), true, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;
        // The socket's own retry: the bridge is told nothing, so the held
        // count is what re-asks.
        server.kill.send(()).expect("the stub drops its connections");
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;
        let second = server.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(second["what"], json!("home"), "the second ask is the same subject");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), server.heard.recv()).await.is_err(),
            "exactly two: one per open subscription"
        );
    }

    /// **A replaced socket's late events are not the live connection's.** The
    /// bridge closes the old socket at the swap, but its task can still
    /// deliver a queued `Status::Open`; counting it would bump the generation
    /// the page reads and synthesize a reconnect pair on a live wire - which
    /// zeroes every visited seat's subscription count and clears a running
    /// take. The socket's own id is what tells the two apart.
    #[tokio::test]
    async fn a_replaced_sockets_late_open_does_not_touch_the_live_connection() {
        let server = stub().await;
        let (bridge, _rx) = bridge();
        bridge.connect(server.url.clone());
        let first = bridge.lock().socket_id;
        connected(&bridge).await;

        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let second = bridge.lock().socket_id;
        assert_ne!(first, second, "precondition: the bridge swapped sockets");
        let generation = bridge.lock().generation;

        bridge.socket_event(first, SocketEvent::Status(Status::Open));
        bridge.socket_event(first, SocketEvent::Status(Status::Connecting));
        let state = bridge.lock();
        assert_eq!(state.generation, generation, "a replaced socket's open bumped the generation");
        assert_eq!(state.status, "open", "a replaced socket's drop moved the live connection");
    }

    /// **Events carry the connection epoch they were emitted under, and a
    /// connect moves the fence past the queued ones.** A queued event from the
    /// old connection keeps the old tag, so the pump drops it even though it
    /// reached the channel; the new connection's events carry the new epoch.
    #[tokio::test]
    async fn a_connect_moves_the_event_fence_past_queued_events() {
        let (bridge, mut rx) = bridge();
        let first = bridge.lock().socket_id;
        bridge.mic_frame(vec![1]);
        let queued = rx.try_recv().expect("the event is queued");
        assert_eq!(queued.epoch, Some(first), "the event carries the current epoch");
        assert!(matches!(queued.event, ClientEvent::Mic(_)));

        let server = stub().await;
        let second = bridge.connect(server.url.clone());
        let fence = bridge.epoch_fence();
        assert_eq!(
            fence.load(Ordering::Acquire),
            second,
            "connect moved the fence to the new socket",
        );
        assert_ne!(
            queued.epoch,
            Some(fence.load(Ordering::Acquire)),
            "the queued event is superseded by the connect",
        );
        bridge.mic_frame(vec![2]);
        let mut fresh = None;
        while let Ok(tagged) = rx.try_recv() {
            assert_eq!(
                tagged.epoch,
                Some(second),
                "every post-connect event carries the new epoch",
            );
            if matches!(tagged.event, ClientEvent::Mic(_)) {
                fresh = tagged.epoch;
            }
        }
        assert_eq!(fresh, Some(second), "the new connection's event crossed under the new epoch");
    }

    /// **A parked ring frame survives a double connect.** The ring's hand-over
    /// is emitted unfenced, so a second connect that moves the epoch fence
    /// before the pump drains the queue cannot drop the parked frames
    /// (page-only frames and patches among them), while the first connection's
    /// own live events still drop.
    #[tokio::test]
    async fn a_double_connect_does_not_drop_the_parked_ring_handover() {
        let (bridge, mut rx) = bridge();
        bridge.heartbeat(Some(true));
        park(&bridge);
        let releasing = json!({
            "kind": "update",
            "update": { "releasing": { "key": seat()["session"] } },
        });
        deliver(&bridge, releasing.clone());
        assert_eq!(bridge.lock().parked.len(), 1, "precondition: the release is parked");
        drain(&mut rx);

        let first = stub().await;
        let second = stub().await;
        let first_id = bridge.connect(first.url.clone());
        bridge.mic_frame(vec![1]);
        let second_id = bridge.connect(second.url.clone());
        assert_ne!(first_id, second_id, "precondition: the second connect moved the socket");
        let fence = bridge.epoch_fence();
        assert_eq!(fence.load(Ordering::Acquire), second_id);

        let queued: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        let handed_over = queued.iter().any(|tagged| {
            matches!(&tagged.event, ClientEvent::Inbound(message) if *message == releasing)
        });
        assert!(handed_over, "the first connect handed the parked frame over: {queued:?}");
        let delivered: Vec<_> = queued
            .into_iter()
            .filter_map(|tagged| crate::commands::deliverable(tagged, &fence))
            .collect();
        assert!(
            delivered.iter().any(|event| matches!(
                event,
                ClientEvent::Inbound(message) if *message == releasing
            )),
            "the parked frame was dropped after the second connect moved the fence",
        );
        assert!(
            !delivered.iter().any(|event| matches!(event, ClientEvent::Mic(_))),
            "an old connection's live event crossed the moved fence: {delivered:?}",
        );
    }

    /// **An open socket's parked hand-over also crosses a later fence.** The
    /// `Status::Open` drain emits the ring unfenced, so a connect that moves
    /// the fence before the pump reads the frame does not drop it.
    #[tokio::test]
    async fn an_open_sockets_parked_handover_crosses_a_later_fence() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        drain(&mut rx);
        park(&bridge);
        let releasing = json!({
            "kind": "update",
            "update": { "releasing": { "key": seat()["session"] } },
        });
        deliver(&bridge, releasing.clone());
        let id = bridge.lock().socket_id;
        bridge.socket_event(id, SocketEvent::Status(Status::Open));
        let queued: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();

        let other = stub().await;
        let live = bridge.connect(other.url.clone());
        let fence = bridge.epoch_fence();
        assert_eq!(fence.load(Ordering::Acquire), live);
        let delivered: Vec<_> = queued
            .into_iter()
            .filter_map(|tagged| crate::commands::deliverable(tagged, &fence))
            .collect();
        assert!(
            delivered.iter().any(|event| matches!(
                event,
                ClientEvent::Inbound(message) if *message == releasing
            )),
            "an open socket's parked frame was dropped after the fence moved: {delivered:?}",
        );
    }

    /// **A visible beat's parked hand-over crosses a later fence.** The
    /// heartbeat drains the ring unfenced (`emit_parked`), so a connect that
    /// moves the fence before the pump reads the queued frames does not drop
    /// them.
    #[tokio::test]
    async fn a_visible_beats_parked_handover_crosses_a_later_fence() {
        let (bridge, mut rx) = bridge();
        bridge.heartbeat(Some(true));
        park(&bridge);
        let releasing = json!({
            "kind": "update",
            "update": { "releasing": { "key": seat()["session"] } },
        });
        deliver(&bridge, releasing.clone());
        assert_eq!(bridge.lock().parked.len(), 1, "precondition: the release is parked");
        drain(&mut rx);

        bridge.heartbeat(Some(true));
        let queued: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(
            queued.iter().any(|tagged| {
                tagged.epoch.is_none()
                    && matches!(&tagged.event, ClientEvent::Inbound(message) if *message == releasing)
            }),
            "the visible beat handed the parked frame over fenced: {queued:?}",
        );

        let other = stub().await;
        let live = bridge.connect(other.url.clone());
        let fence = bridge.epoch_fence();
        assert_eq!(fence.load(Ordering::Acquire), live);
        let delivered: Vec<_> = queued
            .into_iter()
            .filter_map(|tagged| crate::commands::deliverable(tagged, &fence))
            .collect();
        assert!(
            delivered.iter().any(|event| matches!(
                event,
                ClientEvent::Inbound(message) if *message == releasing
            )),
            "the visible beat's parked frame was dropped after the fence moved: {delivered:?}",
        );
    }

    /// **A hidden beat's parked hand-over crosses a later fence.** The idle
    /// flush (`flush_parked`) emits the ring unfenced, so a connect that
    /// moves the fence before the pump reads the frames does not drop them.
    #[tokio::test]
    async fn a_hidden_beats_flush_crosses_a_later_fence() {
        let (bridge, mut rx) = bridge();
        bridge.heartbeat(Some(true));
        park(&bridge);
        let releasing = json!({
            "kind": "update",
            "update": { "releasing": { "key": seat()["session"] } },
        });
        deliver(&bridge, releasing.clone());
        assert_eq!(bridge.lock().parked.len(), 1, "precondition: the release is parked");
        drain(&mut rx);

        // Hidden and past the fresh window: the beat takes the spell's flush
        // path.
        bridge.heartbeat(Some(false));
        let queued: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(
            queued.iter().any(|tagged| {
                tagged.epoch.is_none()
                    && matches!(&tagged.event, ClientEvent::Inbound(message) if *message == releasing)
            }),
            "the hidden beat flushed the parked frame fenced: {queued:?}",
        );

        let other = stub().await;
        let live = bridge.connect(other.url.clone());
        let fence = bridge.epoch_fence();
        assert_eq!(fence.load(Ordering::Acquire), live);
        let delivered: Vec<_> = queued
            .into_iter()
            .filter_map(|tagged| crate::commands::deliverable(tagged, &fence))
            .collect();
        assert!(
            delivered.iter().any(|event| matches!(
                event,
                ClientEvent::Inbound(message) if *message == releasing
            )),
            "the hidden beat's parked frame was dropped after the fence moved: {delivered:?}",
        );
    }

    /// **A replaced socket's late snapshot, refusal or status cannot touch the
    /// live connection's ledger or records.** The old socket's ask ids restart
    /// under its own counter, so an old answer naming the new ledger's id must
    /// not consume it, refuse the live seat, or write a record.
    #[tokio::test]
    async fn a_replaced_sockets_late_events_cannot_spend_the_live_ledger() {
        let first = stub().await;
        let mut second = stub().await;
        let (bridge, mut rx) = bridge();
        let old = bridge.connect(first.url.clone());
        connected(&bridge).await;
        bridge.connect(second.url.clone());
        connected(&bridge).await;
        let live = bridge.lock().socket_id;
        assert_ne!(old, live, "precondition: the bridge swapped sockets");
        let generation = bridge.lock().generation;
        bridge.subscribe(seat(), true, false);
        let key = records::subject_key(&seat());
        let new_ask = wait_for_ask(&bridge, &key).await;
        let frame = second.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(frame["ask"], json!(new_ask), "the live ask reached the wire");
        drain(&mut rx);

        let mut answer = snapshot(json!({
            "header": { "session_id": "occ", "seq": 4 },
            "conversation": { "turns": ["old"] },
        }));
        answer["ask"] = json!(new_ask);
        bridge.socket_event(old, SocketEvent::Message { value: answer, bytes: 10, parse_ms: 0.0 });
        bridge.socket_event(
            old,
            SocketEvent::Refused { key: key.clone(), why: "no".to_owned(), ask: new_ask },
        );
        bridge.socket_event(old, SocketEvent::Status(Status::Open));
        {
            let state = bridge.lock();
            assert!(
                state.asks.contains_key(&new_ask),
                "the old socket's snapshot consumed the live ask",
            );
            assert!(state.records.read(&key).is_none(), "the old socket's events wrote a record");
            assert_eq!(
                state.generation, generation,
                "the old socket's open bumped the live generation",
            );
        }
        while let Ok(tagged) = rx.try_recv() {
            assert!(
                !matches!(
                    tagged.event,
                    ClientEvent::Inbound(_) | ClientEvent::Refused { .. } | ClientEvent::Connection
                ),
                "an event from the replaced socket reached the page: {:?}",
                tagged.event,
            );
        }
    }

    /// **A superseded socket's browser and terminal arms leave no trace.** An
    /// old connection's late frame cannot write the view profile, reach the
    /// page, or run a shell effect against the fresh connection.
    #[tokio::test]
    async fn a_superseded_sockets_browser_arms_leave_no_trace() {
        let first = stub().await;
        let second = stub().await;
        let (bridge, mut rx) = bridge();
        let old = bridge.connect(first.url.clone());
        connected(&bridge).await;
        let live = bridge.connect(second.url.clone());
        connected(&bridge).await;
        assert_ne!(old, live, "precondition: the connect replaced the socket");
        bridge.lock().view_profile = Some("busy".to_owned());
        drain(&mut rx);
        for message in [
            json!({ "kind": "browser_view", "id": 1, "tab": 2, "profile": "other" }),
            json!({ "kind": "browser_tabs", "tabs": [] }),
            json!({ "kind": "terminal_view", "id": 1 }),
            json!({ "kind": "terminal_control", "id": 1, "take": true }),
            json!({ "kind": "browser_nav_state", "can_back": true }),
            json!({ "kind": "browser_download", "name": "a", "tab": 2 }),
            json!({ "kind": "browser_file_dialog", "id": 9, "tab": 2 }),
            json!({ "kind": "error", "what": "browser_view", "why": "no" }),
            json!({ "kind": "browser_surface_failed", "id": 1, "tab": 2, "reason": "stopped" }),
        ] {
            bridge.message(old, message, 0, 0.0);
        }
        assert!(inbound_frames(&mut rx).is_empty(), "a superseded socket's arm reached the page");
        assert_eq!(
            bridge.lock().view_profile.as_deref(),
            Some("busy"),
            "a superseded frame wrote the live view profile",
        );
    }

    /// **Each browser and terminal arm gates, takes its shell effect and
    /// forwards under one state guard.** A dropped guard between the gate and
    /// the effect is the window a connect swap can land in; the per-bridge
    /// acquisition counter pins that the whole arm takes the lock once.
    #[test]
    fn the_browser_arms_gate_effect_and_forward_under_one_guard() {
        let (bridge, mut rx) = bridge();
        bridge.heartbeat(Some(true));
        let id = bridge.lock().socket_id;
        // A browser_view push is only accepted while an attach is active.
        bridge.lock().attach = Some(Attach { seat: seat(), tab: Some(2), page: None });
        drain(&mut rx);
        let cases = [
            json!({ "kind": "browser_view", "id": 1, "tab": 2, "profile": "p" }),
            json!({ "kind": "browser_tabs", "tabs": [] }),
            json!({ "kind": "terminal_view", "id": 1 }),
            json!({ "kind": "terminal_control", "id": 1, "take": true }),
            json!({ "kind": "browser_nav_state", "can_back": true, "can_forward": false }),
            json!({ "kind": "browser_download", "name": "a" }),
            json!({ "kind": "browser_file_dialog", "id": 9 }),
            json!({ "kind": "error", "what": "browser_view", "why": "no" }),
            json!({ "kind": "browser_surface_failed", "id": 1, "tab": 2, "reason": "stopped" }),
        ];
        for message in &cases {
            let before = bridge.locks.load(Ordering::Relaxed);
            bridge.message(id, message.clone(), 0, 0.0);
            assert_eq!(
                bridge.locks.load(Ordering::Relaxed) - before,
                1,
                "the {} arm took more than one guard",
                message["kind"],
            );
        }
        let inbound = inbound_frames(&mut rx);
        assert_eq!(inbound.len(), cases.len(), "each arm forwards its frame: {inbound:?}");
    }

    /// **Payload-sized browser and terminal frames still cross under one
    /// guard.** The frame the page listens for is cloned or built before the
    /// guard, so a large payload adds no second acquisition, and the whole
    /// payload reaches both the shell event and the forwarded frame.
    #[test]
    fn payload_sized_browser_and_terminal_frames_cross_under_one_guard() {
        let (bridge, mut rx) = bridge();
        bridge.heartbeat(Some(true));
        let id = bridge.lock().socket_id;
        // A browser_view push is only accepted while an attach is active.
        bridge.lock().attach = Some(Attach { seat: seat(), tab: Some(2), page: None });
        drain(&mut rx);
        let big = "x".repeat(64 * 1024);
        let cases = [
            (
                json!({ "kind": "browser_view", "id": 1, "tab": 2, "profile": "p", "pad": big }),
                "browser_view",
                true,
            ),
            (json!({ "kind": "browser_tabs", "tabs": [{ "pad": big }] }), "browser_tabs", true),
            (json!({ "kind": "terminal_view", "id": 1, "screen": big }), "terminal_view", true),
            (
                json!({ "kind": "terminal_control", "id": 1, "take": true, "pad": big }),
                "terminal_control",
                true,
            ),
            (
                json!({
                    "kind": "browser_nav_state",
                    "can_back": true,
                    "can_forward": false,
                    "pad": big,
                }),
                "browser_nav_state",
                false,
            ),
            (
                json!({
                    "kind": "browser_surface_failed",
                    "id": 1,
                    "tab": 2,
                    "reason": "stopped",
                    "pad": big,
                }),
                "browser_surface_failed",
                false,
            ),
            (
                json!({ "kind": "error", "what": "browser_view", "why": "no", "pad": big }),
                "browser_surface_failed",
                false,
            ),
        ];
        for (message, expected, mirrors) in &cases {
            let before = bridge.locks.load(Ordering::Relaxed);
            bridge.message(id, message.clone(), 0, 0.0);
            assert_eq!(
                bridge.locks.load(Ordering::Relaxed) - before,
                1,
                "the {} arm took more than one guard on a payload-sized frame",
                message["kind"],
            );
            let shell = rx.try_recv().expect("the shell event crossed the sink");
            match &shell.event {
                ClientEvent::Shell { event, payload } => {
                    assert_eq!(
                        *event, *expected,
                        "the arm's shell event is named: {}",
                        message["kind"]
                    );
                    if *mirrors {
                        assert_eq!(
                            payload, message,
                            "the {} arm's shell payload was altered",
                            message["kind"],
                        );
                    }
                }
                other => panic!("expected a shell event, got {other:?}"),
            }
            let frame = rx.try_recv().expect("the frame crossed after the shell event");
            match &frame.event {
                ClientEvent::Inbound(forwarded) => assert_eq!(
                    forwarded, message,
                    "the {} arm altered its forwarded frame",
                    message["kind"],
                ),
                other => panic!("expected an inbound frame, got {other:?}"),
            }
        }
    }

    /// **A shell event is queued under the connection epoch, not emitted
    /// under the state guard.** The browser and terminal frames the page
    /// listens for by name leave through the fenced sink: the guard only
    /// takes the gate and moves the prebuilt payload, the pump emits it, and
    /// a queued event from a replaced connection is dropped at the fence.
    #[test]
    fn a_shell_event_rides_the_fenced_sink_and_drops_with_its_epoch() {
        let (bridge, mut rx) = bridge();
        bridge.heartbeat(Some(true));
        let id = bridge.lock().socket_id;
        let before = bridge.locks.load(Ordering::Relaxed);
        bridge.message(
            id,
            json!({ "kind": "terminal_view", "id": 1, "screen": "x".repeat(2048) }),
            0,
            0.0,
        );
        assert_eq!(bridge.locks.load(Ordering::Relaxed) - before, 1, "the arm takes its one guard");
        let shell = rx.try_recv().expect("the shell event crossed the sink");
        let fence = bridge.epoch_fence();
        let epoch = shell.epoch.expect("the shell event is fenced");
        assert_eq!(epoch, fence.load(Ordering::Acquire), "the shell event carries the epoch");
        match &shell.event {
            ClientEvent::Shell { event, payload } => {
                assert_eq!(*event, "terminal_view", "the page's shell event name");
                assert_eq!(payload["screen"], json!("x".repeat(2048)), "the whole payload crosses");
            }
            other => panic!("expected a shell event, got {other:?}"),
        }
        let frame = rx.try_recv().expect("the frame crossed after the shell event");
        assert!(
            matches!(frame.event, ClientEvent::Inbound(_)),
            "the frame follows the shell event"
        );
        fence.store(epoch.wrapping_add(1), Ordering::Release);
        assert!(
            crate::commands::deliverable(shell, &fence).is_none(),
            "a shell event from a replaced connection was not dropped at the fence",
        );

        // A superseded socket's arm queues neither the shell event nor the frame.
        bridge.message(id.wrapping_add(999), json!({ "kind": "terminal_view", "id": 1 }), 0, 0.0);
        assert!(rx.try_recv().is_err(), "a superseded socket's shell event reached the sink");
    }

    /// **A replacement read from a superseded socket mints no ask on the
    /// live connection.** An update arm that folded before a connect swap
    /// calls `acted` after its guard dropped; the read re-checks the socket
    /// id under the lock it issues the ask under.
    #[tokio::test]
    async fn a_superseded_sockets_acted_read_mints_no_replacement_ask() {
        let first = stub().await;
        let mut second = stub().await;
        let (bridge, mut rx) = bridge();
        let old = bridge.connect(first.url.clone());
        connected(&bridge).await;
        let live = bridge.connect(second.url.clone());
        connected(&bridge).await;
        assert_ne!(old, live, "precondition: the connect replaced the socket");
        bridge.subscribe(seat(), true, false);
        let key = records::subject_key(&seat());
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ-a", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);
        let _ = heard_quiet(&mut second).await;
        assert!(bridge.lock().asks.is_empty(), "precondition: no ask is outstanding");

        bridge.acted(old, vec![key.clone()], Some("occ-2"));
        assert!(bridge.lock().asks.is_empty(), "a superseded acted minted a replacement ask");
        let heard = heard_quiet(&mut second).await;
        assert!(
            heard.iter().all(|frame| frame["kind"] != json!("subscribe")),
            "the superseded read crossed the live socket: {heard:?}",
        );

        // The live socket still asks its replacement read.
        bridge.acted(live, vec![key.clone()], Some("occ-2"));
        assert!(
            matches!(
                bridge.lock().asks.values().find(|wire| wire.key == key).map(|wire| &wire.origin),
                Some(AskOrigin::Replacement { occupant })
                    if occupant.as_deref() == Some("occ-2")
            ),
            "the live acted read minted its replacement ask",
        );
        let heard = heard_quiet(&mut second).await;
        assert_eq!(reads_of(&heard, &seat()), 1, "the live read crossed the wire: {heard:?}");
    }

    /// **Every direct arm rejects a superseded socket's frame.** After a
    /// second connect, the old connection's snapshot, update, replacement,
    /// repair, browser, status, liveness and progress calls leave the live
    /// ledger, records, generation, replacement reads and event stream
    /// untouched.
    #[tokio::test]
    async fn a_superseded_socket_id_leaves_every_arm_inert() {
        let first = stub().await;
        let mut second = stub().await;
        let (bridge, mut rx) = bridge();
        let old = bridge.connect(first.url.clone());
        connected(&bridge).await;
        let live = bridge.connect(second.url.clone());
        connected(&bridge).await;
        assert_ne!(old, live, "precondition: the connect replaced the socket");
        bridge.subscribe(seat(), true, false);
        let key = records::subject_key(&seat());
        let ask = wait_for_ask(&bridge, &key).await;
        let generation = bridge.lock().generation;
        let _ = heard_quiet(&mut second).await;
        drain(&mut rx);

        let mut answer = snapshot(json!({
            "header": { "session_id": "occ", "seq": 4 },
            "conversation": { "turns": ["old"] },
        }));
        answer["ask"] = json!(ask);
        bridge.message(old, answer, 0, 0.0);
        bridge.message(old, context_usage(0.5), 0, 0.0);
        bridge.message(
            old,
            json!({
                "kind": "update",
                "seq": 6,
                "span": 1,
                "update": {
                    "session_replaced": { "key": slot(), "session_id": "occ-2" },
                },
            }),
            0,
            0.0,
        );
        bridge.message(
            old,
            json!({ "kind": "seat_frames", "slot": slot(), "epoch": "occ", "frames": [] }),
            0,
            0.0,
        );
        bridge.message(old, json!({ "kind": "browser_view", "id": 1, "tab": 2 }), 0, 0.0);
        bridge.message(old, json!({ "kind": "error", "what": "browser_view" }), 0, 0.0);
        bridge.status_moved(old, Status::Open);
        bridge.alive(old);
        bridge.progress(old);
        bridge.acted(old, vec![key.clone()], Some("occ-2"));

        {
            let state = bridge.lock();
            assert!(state.asks.contains_key(&ask), "the old socket consumed the live ask");
            assert!(
                !state
                    .asks
                    .values()
                    .any(|wire| matches!(wire.origin, AskOrigin::Replacement { .. })),
                "the old socket minted a replacement read",
            );
            assert!(state.records.read(&key).is_none(), "the old socket wrote the record");
            assert_eq!(state.records.moved(&key), 0, "the old socket folded a frame");
            assert_eq!(state.generation, generation, "the old socket bumped the generation");
        }
        assert!(inbound_frames(&mut rx).is_empty(), "an old socket's frame reached the page");
        let heard = heard_quiet(&mut second).await;
        assert!(
            heard.iter().all(|frame| frame["kind"] != json!("subscribe")),
            "an old socket's arm crossed the live wire: {heard:?}",
        );
    }

    /// **Ask ids advance across sockets and are never reused.** The bridge
    /// holds one counter for its life, so a new connection's first ask does
    /// not restart at one and can never alias a page mark from the last one.
    #[tokio::test]
    async fn successive_connects_mint_increasing_ask_ids() {
        let mut first = stub().await;
        let mut second = stub().await;
        let (bridge, _rx) = bridge();
        bridge.connect(first.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        let one = first.heard_until(|v| v["kind"] == "subscribe").await;
        let first_ask = one["ask"].as_u64().expect("the first socket's ask id");

        bridge.connect(second.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        let two = second.heard_until(|v| v["kind"] == "subscribe").await;
        let second_ask = two["ask"].as_u64().expect("the second socket's ask id");
        assert!(
            second_ask > first_ask,
            "the connect reused an ask id: {first_ask} then {second_ask}",
        );
    }

    /// **A page connection that has been replaced cannot close the one that
    /// replaced it.**
    ///
    /// The page dials the next address before it gives the old connection
    /// back: `Shell.take` closes the connection it replaced only after the
    /// new attempt has greeted, and the greeting is proof the new socket is
    /// the bridge's current one. So the old `client_close` lands on a
    /// connection that is not its own - and closing it there leaves the new
    /// page subscribed on a dead wire, its fleet read never answered. That is
    /// the stall an address change leaves behind until the app restarts.
    #[tokio::test]
    async fn a_replaced_page_connections_close_leaves_the_new_socket_alone() {
        let mut first = stub().await;
        let (bridge, mut rx) = bridge();
        let old = bridge.connect(first.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("home"), true, false);
        let _ = first.heard_until(|v| v["kind"] == "subscribe").await;
        first
            .say
            .send(json!({
                "kind": "snapshot",
                "subject": "home",
                "data": { "fleet": ["alpha"] },
            }))
            .expect("the first stub still feeding");
        let ClientEvent::Inbound(snapshot) = event(&mut rx, is_inbound_kind("snapshot")).await
        else {
            unreachable!("filtered to snapshot");
        };
        assert_eq!(snapshot["data"]["fleet"], json!(["alpha"]), "precondition: A's fleet drew");

        // **The address change, in the page's own order.** The new attempt
        // connects and greets first; only then does the shell close the
        // connection it replaced, and only then does the new page subscribe
        // the home it draws.
        let mut second = stub().await;
        bridge.connect(second.url.clone());
        connected(&bridge).await;
        bridge.close(old);
        bridge.subscribe(json!("home"), true, false);

        // **One read, the new page's own.** The replaced page's reader was
        // spent by the connect above, so nothing else asks for the home; the
        // subscribe below is the fresh page's whole read and must reach the
        // live socket.
        let mut subscribed = 0;
        let read_by = tokio::time::Instant::now() + Duration::from_secs(2);
        while subscribed < 1 {
            let left = read_by.saturating_duration_since(tokio::time::Instant::now());
            let Ok(heard) = tokio::time::timeout(left, second.heard.recv()).await else {
                panic!(
                    "the new socket never heard the fresh page's subscribe (the old page's close killed it)"
                );
            };
            let Some(heard) = heard else { break };
            if heard["kind"] == json!("subscribe") && heard["what"] == json!("home") {
                subscribed += 1;
            }
        }
        assert_eq!(subscribed, 1, "the new page's subscribe never reached the new server");
        // And nothing else follows: the replaced page's reader was spent by
        // the connect, so a late re-ask beside the new page's mount would be
        // the second whole read this pins against.
        let quiet = heard_quiet(&mut second).await;
        assert_eq!(
            reads_of(&quiet, &json!("home")),
            0,
            "a second read reached the live socket: {quiet:?}",
        );
        assert_eq!(
            bridge.lock().status,
            "open",
            "the replaced connection's close shut the live socket"
        );
    }

    /// **The close that does name the live connection still ends it.** The
    /// id guards against a replaced connection's close; it is not a way to
    /// ignore one. A shell that goes takes its socket with it.
    #[tokio::test]
    async fn a_close_naming_the_live_connection_ends_it() {
        let server = stub().await;
        let (bridge, _rx) = bridge();
        let live = bridge.connect(server.url.clone());
        connected(&bridge).await;

        bridge.close(live);
        let by = tokio::time::Instant::now() + Duration::from_secs(5);
        while bridge.lock().status != "closed" {
            assert!(
                tokio::time::Instant::now() < by,
                "the live connection's own close left it open",
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// **A page-driven reconnect re-attaches no seat by itself.** Only the
    /// shown seat comes back live, through the page's own `relist`; every
    /// other visited seat waits for its next click, so a reconnect does not
    /// pay a whole record each for seats nobody is looking at.
    #[tokio::test]
    async fn a_reconnect_from_the_connect_screen_asks_for_no_seat() {
        let mut server = stub().await;
        let (bridge, _rx) = bridge();
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;

        bridge.connect(server.url.clone());
        // **Wait for the new socket to be up**, or the absence proves nothing:
        // an assertion 200 ms after a dial that never landed reads the same as
        // a resume that stayed quiet.
        connected(&bridge).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), server.heard.recv()).await.is_err(),
            "a seat re-attached itself on resume instead of waiting for a click",
        );
    }

    /// **A subject subscribed with no socket is carried by the next one**, and
    /// a seat is among them.
    ///
    /// A page can subscribe before its own `client_connect` has made a socket.
    /// That watch has never been on a wire - the server holds nothing, and
    /// the page has no record of a subscription it never got - so the
    /// reconnect's own rule ("a seat is the page's to re-open after a socket
    /// change") would leave it subscribed nowhere for the connection's life
    /// (#3002). It goes out with the subjects a reconnect already re-asks.
    #[tokio::test]
    async fn a_seat_subscribed_with_no_socket_is_carried_by_the_next_one() {
        let mut server = stub().await;
        let (bridge, _rx) = bridge();
        assert!(bridge.lock().socket.is_none(), "precondition: no socket at all");
        bridge.subscribe(seat(), true, false);

        bridge.connect(server.url.clone());
        let carried = server.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(carried["what"], seat(), "the seat reached the first socket it ever had");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), server.heard.recv()).await.is_err(),
            "the watch asked once, not once per reader and once again",
        );

        // **The carry happens once.** A watch a socket has carried is the
        // page's to re-open; re-asking it on the next socket would be a
        // server entry nobody asked for.
        let mut second = stub().await;
        bridge.connect(second.url.clone());
        connected(&bridge).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), second.heard.recv()).await.is_err(),
            "a carried watch was re-asked on the next socket",
        );
    }

    /// **A relist is an accepted ask like a subscribe.** The page's recovery
    /// for a watch the shell never took is a relist (#3002); a relist that
    /// created no watch would be a frame the shell's own accounting never
    /// learns, so the next connect could never carry it and a later refresh
    /// would lose its declaration.
    #[tokio::test]
    async fn a_relist_with_no_socket_is_carried_by_the_next_one() {
        let mut server = stub().await;
        let (bridge, _rx) = bridge();
        bridge.relist(seat(), true, false);
        assert!(
            bridge.lock().held.contains_key(&records::subject_key(&seat())),
            "the relist left the shell no watch to carry",
        );

        bridge.connect(server.url.clone());
        let carried = server.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(carried["what"], seat(), "the relist reached the first socket it ever had");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), server.heard.recv()).await.is_err(),
            "the relist asked once, not once per reader and once again",
        );
    }

    /// **The page's replacement discriminator is the socket task's own id.**
    /// A status cannot name the task, and the page keys its seat wants on
    /// this id: renamed or dropped, a replacement would read as a same-task
    /// retry and the seat the new task skipped would never be re-asked
    /// (#3002).
    #[tokio::test]
    async fn state_carries_the_socket_task_id() {
        let server = stub().await;
        let (bridge, _rx) = bridge();
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let id = bridge.lock().socket_id;
        assert_ne!(id, 0, "precondition: a socket task exists");
        assert_eq!(
            bridge.state()["connection"],
            json!(id),
            "the state does not name the task the page must key on",
        );
    }

    /// **A seat the old socket carried is the page's to re-attach, and the
    /// shell does not double it.**
    ///
    /// This is the window a replaced page leaves: its first subscribes land
    /// while the previous page's socket is still the bridge's, and
    /// `client_connect` then replaces that socket. The new socket re-asks the
    /// string subjects it owns (none here) and leaves the seat to the page,
    /// whose own relist is the one subscribe the new server sees - two would
    /// be two server entries and a second whole record.
    #[tokio::test]
    async fn a_seat_wired_on_the_old_socket_waits_for_the_pages_own_relist() {
        let mut first = stub().await;
        let mut second = stub().await;
        let (bridge, _rx) = bridge();
        bridge.connect(first.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        let heard = first.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(heard["what"], seat(), "precondition: the old socket carried the seat");

        bridge.connect(second.url.clone());
        connected(&bridge).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), second.heard.recv()).await.is_err(),
            "the shell re-asked a seat the page owns after a socket change",
        );

        bridge.relist(seat(), true, false);
        let again = second.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(again["what"], seat(), "the page's own re-attach asked the seat");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), second.heard.recv()).await.is_err(),
            "the page's re-attach is one subscribe, not two",
        );
    }

    /// **The showing crosses as the frame the server reads**, `null`
    /// included: it is a state assertion, and "nothing of mine is on screen"
    /// is one of its states.
    #[tokio::test]
    async fn a_showing_crosses_as_its_own_frame() {
        let mut server = stub().await;
        let (bridge, _rx) = bridge();
        bridge.connect(server.url.clone());
        connected(&bridge).await;

        bridge.showing(Some(seat()["session"].clone()));
        let shown = server.heard_until(|v| v["kind"] == "showing").await;
        assert_eq!(shown["seat"], seat()["session"], "the seat rode the frame");

        bridge.showing(None);
        let cleared = server.heard_until(|v| v["kind"] == "showing").await;
        assert_eq!(cleared["seat"], Value::Null, "nothing on screen crosses as null");
    }

    /// **A showing is answered on the thread that dispatched it**, so two
    /// rapid invokes stay in order and the last seat is the one recorded. An
    /// `(async)` command hands its body to the runtime instead, and the
    /// answer arrives from another thread after the dispatch has returned.
    #[test]
    fn a_showing_is_answered_on_the_dispatching_thread() {
        use tauri::test::{MockRuntime, mock_builder, mock_context, noop_assets};

        let (tx, _rx) = mpsc::unbounded_channel();
        let bridge = Bridge::new(None, tx);
        let app = mock_builder()
            .manage(Arc::clone(&bridge))
            .invoke_handler(tauri::generate_handler![crate::commands::client_showing])
            .build(mock_context(noop_assets()))
            .expect("a mock app builds");
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
            .build()
            .expect("a mock window builds")
            .as_ref()
            .clone();

        let dispatch = std::thread::current().id();
        let answered = Arc::new(Mutex::new(Vec::new()));
        let send = |seat: Value| {
            let answered = Arc::clone(&answered);
            let responder: Box<tauri::ipc::OwnedInvokeResponder<MockRuntime>> =
                Box::new(move |_webview, _cmd, _response, _callback, _error| {
                    answered
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(std::thread::current().id());
                });
            webview.clone().on_message(
                tauri::webview::InvokeRequest {
                    cmd: "client_showing".into(),
                    callback: tauri::ipc::CallbackFn(0),
                    error: tauri::ipc::CallbackFn(1),
                    url: "tauri://localhost".parse().expect("a local url"),
                    body: tauri::ipc::InvokeBody::Json(json!({ "seat": seat })),
                    headers: tauri::http::HeaderMap::default(),
                    invoke_key: tauri::test::INVOKE_KEY.to_string(),
                },
                responder,
            );
        };

        send(seat()["session"].clone());
        assert_eq!(
            bridge.lock().shown,
            Some(SessionSlot::orchestrator("Busytools", "forge")),
            "the first showing landed before the second was dispatched",
        );
        send(Value::Null);

        assert_eq!(
            *answered.lock().unwrap_or_else(PoisonError::into_inner),
            vec![dispatch, dispatch],
            "each showing is answered before its dispatch returns, in arrival order",
        );
        assert_eq!(bridge.lock().shown, None, "the last showing is the seat recorded");
    }

    /// **A relist asks again without counting a reader.** The page's store
    /// survived the drop, so only the wire's half went; counting a second
    /// reader here would leave an unsubscribe one short for the life of the
    /// connection.
    #[tokio::test]
    async fn a_relist_asks_without_counting_a_reader() {
        let mut server = stub().await;
        let (bridge, _rx) = bridge();
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;

        bridge.relist(seat(), false, false);
        let again = server.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(again["what"], seat(), "the relist asked for the same subject");
        assert_eq!(again["answering"], true, "the held declaration was not raised into the relist");

        let key = records::subject_key(&seat());
        assert_eq!(
            bridge.lock().held.get(&key).map(|watch| watch.readers),
            Some(1),
            "the relist counted a second reader",
        );
    }

    /// **A release gives back what the WIRE holds, not what the page holds.**
    /// A relist raises the socket's count without raising this side's
    /// readers, so a release that looped the readers would leave one server
    /// subscription - and its work-watch hold - standing until the
    /// connection closed.
    #[tokio::test]
    async fn a_release_gives_back_the_wire_count_after_a_relist() {
        let mut server = stub().await;
        let (bridge, _rx) = bridge();
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), false, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;
        // A relist asks once more on the wire while the reader count stays 1.
        bridge.relist(seat(), false, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;

        bridge.release(&seat());
        let _ = server.heard_until(|v| v["kind"] == "unsubscribe").await;
        let _ = server.heard_until(|v| v["kind"] == "unsubscribe").await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), server.heard.recv()).await.is_err(),
            "the release gave back fewer entries than the wire held",
        );
    }

    /// **A subject that is not a seat is not re-read on a return either.**
    /// Its changes arrive as frames like every other subject's, so the ring
    /// is the whole of what a park owed it: a reconcile asks the server for
    /// nothing at all (rule 32). `dictate` is the one every desktop holds.
    #[tokio::test]
    async fn a_return_does_not_re_read_a_subject_that_is_not_a_seat() {
        let mut server = stub().await;
        let (bridge, _rx) = bridge();
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("dictate"), true, false);
        let _ = server.heard_until(|v| v["kind"] == "subscribe").await;
        park(&bridge);
        bridge.heartbeat(Some(true));
        let heard = heard_quiet(&mut server).await;
        assert!(heard.is_empty(), "the reconcile re-read dictate: {heard:?}");
    }

    /// A fresh heartbeat reconciles NOTHING: the reconcile answers a spell,
    /// it is not a per-beat copy of the records. The connection's own status
    /// events are not the subject - only an Inbound frame would be.
    #[tokio::test]
    async fn a_fresh_heartbeat_reconciles_nothing() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        bridge.subscribe(seat(), true, false);
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        bridge.heartbeat(Some(true));
        let deadline = tokio::time::Instant::now() + Duration::from_millis(300);
        while tokio::time::Instant::now() < deadline {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(left, rx.recv()).await {
                Ok(Some(tagged)) => {
                    if let ClientEvent::Inbound(message) = tagged.event {
                        panic!("a record copy on a beat that found the page alive: {message}");
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
    }

    /// The ring is bounded and the OLDEST goes when it overflows - the
    /// newest are the frames a returning page would still be meeting.
    #[tokio::test]
    async fn the_ring_drops_the_oldest_when_full() {
        let (bridge, _rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        park(&bridge);
        for at in 0..=PARKED_RING {
            sent(
                &bridge,
                json!({
                    "kind": "update",
                    "update": { "releasing": { "key": seat()["session"], "at": at } },
                }),
            )
            .await;
        }
        let state = bridge.lock();
        assert_eq!(state.parked.len(), PARKED_RING, "the cap holds");
        assert_eq!(
            state
                .parked
                .front()
                .and_then(|(message, _)| message["update"]["releasing"]["at"].as_u64()),
            Some(1),
            "the oldest went, not the newest"
        );
    }

    /// **One overflow warning per parked repair answer**, not one per dropped
    /// frame: the drop account keeps the count and a bounded sample of what
    /// went, and logs once for the whole answer.
    #[test]
    fn a_parked_repair_answer_logs_one_overflow_line() {
        let _held = crate::log_capture::capture();
        let (bridge, _rx) = bridge();
        park(&bridge);
        let frames: Vec<Value> = (0..=PARKED_RING)
            .map(|at| {
                json!({
                    "seq": at + 1,
                    "update": { "notice": {
                        "key": seat()["session"],
                        "id": format!("n{at}"),
                        "severity": "info",
                        "text": "a line",
                    } },
                })
            })
            .collect();
        deliver(
            &bridge,
            json!({
                "kind": "seat_frames",
                "slot": slot(),
                "epoch": "occ",
                "frames": frames,
            }),
        );
        let lines: Vec<String> = crate::log_capture::lines()
            .into_iter()
            .filter(|line| line.contains("bridge_parked_ring_full"))
            .collect();
        assert_eq!(lines.len(), 1, "one summary line for the whole answer: {lines:?}");
        assert!(lines[0].contains("dropped 1"), "the line names the count: {lines:?}");
    }

    /// **The drop account is bounded**: an answer overflowing by several
    /// frames logs one line naming the first three targets and the rest as a
    /// count, rather than holding every evicted value until the loop ends.
    #[test]
    fn a_parked_repair_answer_overflow_keeps_a_bounded_sample() {
        let _held = crate::log_capture::capture();
        let (bridge, _rx) = bridge();
        park(&bridge);
        let frames: Vec<Value> = (0..PARKED_RING + 5)
            .map(|at| {
                json!({
                    "seq": at + 1,
                    "update": { "notice": {
                        "key": seat()["session"],
                        "id": format!("n{at}"),
                        "severity": "info",
                        "text": "a line",
                    } },
                })
            })
            .collect();
        deliver(
            &bridge,
            json!({
                "kind": "seat_frames",
                "slot": slot(),
                "epoch": "occ",
                "frames": frames,
            }),
        );
        let lines: Vec<String> = crate::log_capture::lines()
            .into_iter()
            .filter(|line| line.contains("bridge_parked_ring_full"))
            .collect();
        assert_eq!(lines.len(), 1, "one summary line for the whole answer: {lines:?}");
        assert!(lines[0].contains("dropped 5"), "the line names the total: {lines:?}");
        assert!(lines[0].contains("(+2 more)"), "only a sample is named: {lines:?}");
        assert_eq!(
            lines[0].matches("update notice").count(),
            3,
            "the sample is bounded to three targets: {lines:?}",
        );
    }

    /// **The drop account is bounded in itself**, not only the line it logs:
    /// recording more than three drops keeps the total and the first three
    /// described targets, so an answer overflowing by thousands holds a few
    /// strings rather than every evicted value until the loop ends. It calls
    /// the bounded account directly, which the old unbounded drop list could
    /// not satisfy.
    #[test]
    fn parked_drops_keeps_a_bounded_sample() {
        let mut drops = ParkedDrops::new();
        for at in 0..10 {
            drops.record(&json!({
                "kind": "update",
                "update": { "notice": {
                    "key": { "org": "Busytools", "project": "forge", "label": format!("s{at}") },
                    "id": format!("n{at}"),
                    "severity": "info",
                    "text": "a line",
                } },
            }));
        }
        assert_eq!(drops.count, 10, "every drop is counted");
        assert_eq!(drops.sample.len(), 3, "the sample is capped at three");
        assert_eq!(drops.sample.len(), ParkedDrops::NAMED, "at its named bound");
        assert!(
            drops.sample[0].contains("slot Busytools/forge/s0"),
            "the first drop is kept: {:?}",
            drops.sample,
        );
        assert!(
            drops.sample[2].contains("slot Busytools/forge/s2"),
            "the third drop is kept: {:?}",
            drops.sample,
        );
        assert!(
            drops.sample.iter().all(|target| !target.contains("/s3")),
            "drops past the bound are counted, not kept: {:?}",
            drops.sample,
        );
    }

    /// **The ring's byte budget bounds large settled_turns deltas.** A delta
    /// may carry `more_page_cap_kb` bytes of settled rows, so frame count
    /// alone does not bound the ring's memory: the OLDEST parked deltas go
    /// when a new one would push the ring over [`PARKED_RING_BYTES`], each
    /// drop logged, and the newest stays. The budget counts charged bytes,
    /// twice the compact JSON length (an estimate of retained heap), so the
    /// 32 MiB budget holds three 4 MiB deltas (about 8 MiB charged each).
    #[tokio::test]
    async fn the_ring_drops_the_oldest_when_the_byte_budget_is_exceeded() {
        let (bridge, _rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        park(&bridge);
        // 4 MiB of settled rows per delta, charged at twice its compact JSON
        // length (about 8 MiB): three fit under the 32 MiB charged budget,
        // four do not, so by the ninth send six oldest frames have gone.
        let rows = "x".repeat(4 * 1024 * 1024);
        let _held = crate::log_capture::capture();
        for at in 0..9 {
            deliver(
                &bridge,
                json!({
                    "kind": "settled_turns",
                    "slot": slot(),
                    "at": at,
                    "turns": [{ "key": format!("t{at}"), "messages": [{ "text": rows.as_str() }] }],
                }),
            );
        }
        let state = bridge.lock();
        assert_eq!(state.parked.len(), 3, "three 4 MiB deltas fit the 32 MiB charged budget");
        assert!(
            state.parked_bytes <= PARKED_RING_BYTES,
            "the ring stays under its byte budget: {}",
            state.parked_bytes
        );
        assert!(
            state.parked.iter().all(|(_, charge)| *charge > 2 * rows.len()),
            "each frame is charged above twice its compact rows"
        );
        assert_eq!(
            state.parked.iter().map(|(_, charge)| charge).sum::<usize>(),
            state.parked_bytes,
            "the stored charges are the ring's byte total"
        );
        assert_eq!(
            state.parked.front().and_then(|(message, _)| message["at"].as_u64()),
            Some(6),
            "the six oldest went, not the newest"
        );
        assert_eq!(
            state.parked.back().and_then(|(message, _)| message["at"].as_u64()),
            Some(8),
            "the newest is kept"
        );
        drop(state);
        let drops: Vec<String> = crate::log_capture::lines()
            .into_iter()
            .filter(|line| line.contains("bridge_parked_ring_bytes_full"))
            .collect();
        assert_eq!(drops.len(), 6, "each overflow drop is logged: {drops:?}");
        assert!(
            drops.iter().all(|line| line.contains("settled_turns")),
            "and says what was dropped: {drops:?}"
        );
        bridge.heartbeat(Some(true));
        assert_eq!(bridge.lock().parked_bytes, 0, "flushing the ring resets its byte count");
    }

    /// **A frame larger than the whole budget is dropped, not parked.** It
    /// could never fit, even on an empty ring, so the ring is left intact and
    /// the warn line names the frame. With `more_page_cap_kb = 0` the server
    /// serves a `settled_turns` delta whole and unsplit, so one delta can
    /// reach this path.
    #[tokio::test]
    async fn a_frame_larger_than_the_whole_budget_is_dropped_not_parked() {
        let (bridge, _rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        park(&bridge);
        // Over 16 MiB of compact JSON charges past the 32 MiB budget at twice
        // its length.
        let rows = "x".repeat(17 * 1024 * 1024);
        let _held = crate::log_capture::capture();
        deliver(
            &bridge,
            json!({
                "kind": "settled_turns",
                "slot": slot(),
                "seq": 1,
                "reread": true,
                "turns": [{ "key": "t0", "messages": [{ "text": rows.as_str() }] }],
            }),
        );
        {
            let state = bridge.lock();
            assert_eq!(state.suppressed, 1, "the frame was counted");
            assert_eq!(state.parked.len(), 0, "the oversize frame is not parked on an empty ring");
            assert_eq!(state.parked_bytes, 0, "and the ring's byte total stays zero");
        }
        // A frame already in the ring is left intact by a later oversize drop.
        deliver(
            &bridge,
            json!({
                "kind": "update",
                "update": { "releasing": { "key": seat()["session"], "at": 1 } },
            }),
        );
        let kept_bytes = {
            let state = bridge.lock();
            assert_eq!(state.parked.len(), 1, "the small frame is parked");
            state.parked_bytes
        };
        deliver(
            &bridge,
            json!({
                "kind": "settled_turns",
                "slot": slot(),
                "seq": 2,
                "reread": true,
                "turns": [{ "key": "t1", "messages": [{ "text": rows.as_str() }] }],
            }),
        );
        {
            let state = bridge.lock();
            assert_eq!(state.suppressed, 3, "every frame was counted");
            assert_eq!(state.parked.len(), 1, "the oversize frame is not parked");
            assert_eq!(state.parked_bytes, kept_bytes, "and the ring's byte total is unchanged");
            assert_eq!(
                state
                    .parked
                    .front()
                    .and_then(|(message, _)| message["update"]["releasing"]["at"].as_u64()),
                Some(1),
                "the parked frame is intact"
            );
        }
        let drops: Vec<String> = crate::log_capture::lines()
            .into_iter()
            .filter(|line| line.contains("bridge_parked_ring_bytes_full"))
            .collect();
        assert_eq!(drops.len(), 2, "each oversize frame is logged: {drops:?}");
        assert!(
            drops.iter().all(|line| line.contains("dropping the frame")
                && line.contains("settled_turns")
                && line.contains("charged bytes")),
            "and each line names the frame it dropped: {drops:?}"
        );
    }

    /// Answer one attach the stub heard, as the server's `ok` reply naming
    /// the profile and tab it attached (tab 1 when the request named none).
    async fn answer_attach(server: &mut crate::socket::tests::Stub) {
        let sent = server.heard_until(|v| v["kind"] == "browser_view").await;
        let id = sent["reply_to"].as_u64().expect("the asker minted a reply id");
        let tab = sent["tab"].as_u64().unwrap_or(1);
        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": tab },
            }))
            .expect("broadcast");
    }

    /// One relayed browser frame on the socket's binary wire: the kind tag,
    /// the host's header and the encoded pixels.
    fn relayed_frame(profile: u16, tab: u16, seq: u32) -> Vec<u8> {
        let mut bytes = vec![1_u8];
        bytes.extend_from_slice(&profile.to_le_bytes());
        bytes.extend_from_slice(&tab.to_le_bytes());
        bytes.extend_from_slice(&seq.to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.push(1);
        bytes.push(1);
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&[4, 3, 2, 1]);
        bytes
    }

    /// **A live takeover's viewer dies with the socket it attached on.** The
    /// server drops a viewer with its connection, so a reconnect that said
    /// nothing left the surface drawing the page's last frame while every
    /// gesture went nowhere - a picture that reads as alive over dead input.
    /// The reconnect asks again, with the seat and the tab that landed.
    #[tokio::test]
    async fn a_live_takeover_reattaches_after_a_reconnect() {
        let (bridge, _rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let opening = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        answer_attach(&mut server).await;
        opening.await.expect("the task joins").expect("the attach landed");

        // The connection drops, and the bridge dials again on its own.
        server.kill.send(()).expect("the stub drops its connections");
        let again = server.heard_until(|v| v["kind"] == "browser_view").await;
        assert_eq!(again["seat"], seat(), "the same seat is asked for");
        assert_eq!(again["tab"], json!(4), "and the same tab");
    }

    /// **Every attach path stamps its claimed token into the viewer before
    /// its push goes out.** The viewer's own token is what refuses a stale
    /// lower while the attach is in flight, so a path that skipped the claim
    /// would leave the old viewer's token standing until the push lands.
    #[tokio::test]
    async fn browser_view_stamps_its_claimed_token_before_the_push() {
        let (bridge, _rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let opening = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        let sent = server.heard_until(|v| v["kind"] == "browser_view").await;
        let generation = bridge.lock().attach_generation;
        assert_eq!(
            *bridge.claims.lock().unwrap_or_else(PoisonError::into_inner),
            vec![generation],
            "browser_view did not stamp its claimed token before the push",
        );
        let id = sent["reply_to"].as_u64().expect("the asker minted a reply id");
        let tab = sent["tab"].as_u64().unwrap_or(1);
        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": tab },
            }))
            .expect("broadcast");
        opening.await.expect("the task joins").expect("the attach landed");
    }

    #[tokio::test]
    async fn browser_view_page_stamps_its_claimed_token_before_the_push() {
        let (bridge, _rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let opening = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view_page(seat(), "https://example.test".to_owned()).await }
        });
        let sent = server.heard_until(|v| v["kind"] == "browser_view_page").await;
        let generation = bridge.lock().attach_generation;
        assert_eq!(
            *bridge.claims.lock().unwrap_or_else(PoisonError::into_inner),
            vec![generation],
            "browser_view_page did not stamp its claimed token before the push",
        );
        let id = sent["reply_to"].as_u64().expect("the asker minted a reply id");
        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": 1 },
            }))
            .expect("broadcast");
        opening.await.expect("the task joins").expect("the attach landed");
    }

    #[tokio::test]
    async fn a_reconnect_reattach_stamps_its_claimed_token_before_the_push() {
        let (bridge, _rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let opening = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        answer_attach(&mut server).await;
        opening.await.expect("the task joins").expect("the attach landed");
        let before = bridge.claims.lock().unwrap_or_else(PoisonError::into_inner).len();

        server.kill.send(()).expect("the stub drops its connections");
        let again = server.heard_until(|v| v["kind"] == "browser_view").await;
        assert_eq!(again["tab"], json!(4), "the re-attach asks for the landed tab");
        let generation = bridge.lock().attach_generation;
        let claims = bridge.claims.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(claims.len(), before + 1, "the re-attach did not stamp a claimed token");
        assert_eq!(
            claims[before], generation,
            "the re-attach did not stamp its claimed token before the push",
        );
    }

    /// **A re-attach the server refuses fails the surface**, rather than
    /// leaving it live over the last kept frame: a takeover the server will
    /// not put a viewer on has no page behind it, and the picture must say so.
    #[tokio::test]
    async fn a_refused_reattach_fails_the_surface() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let opening = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        answer_attach(&mut server).await;
        opening.await.expect("the task joins").expect("the attach landed");

        server.kill.send(()).expect("the stub drops its connections");
        let again = server.heard_until(|v| v["kind"] == "browser_view").await;
        let id = again["reply_to"].as_u64().expect("the asker minted a reply id");
        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": id,
                "body": { "ok": false, "why": "the browser could not be attached" },
            }))
            .expect("broadcast");
        let caught = event(&mut rx, is_inbound_kind("browser_surface_failed")).await;
        let ClientEvent::Inbound(frame) = caught else { unreachable!("filtered to inbound") };
        assert_eq!(frame["reason"], json!("the browser could not be attached"));
        assert!(
            bridge.lock().attach.is_none(),
            "a failed attach is not asked for again on the next reconnect"
        );
    }

    /// **A re-attach pinned to a replaced socket touches nothing on the live
    /// connection.** A connect that swapped the socket while an attach was in
    /// flight owns the attachment: the old connection's refusal neither
    /// clears nor fails the fresh attachment, and the live socket's own
    /// re-attach still fails the surface when refused.
    #[tokio::test]
    async fn a_reattach_on_a_superseded_socket_leaves_the_live_connection_alone() {
        let mut first = stub().await;
        let mut second = stub().await;
        let (bridge, mut rx) = bridge();
        let old = bridge.connect(first.url.clone());
        connected(&bridge).await;
        let opening = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        answer_attach(&mut first).await;
        opening.await.expect("the task joins").expect("the attach landed");

        let live = bridge.connect(second.url.clone());
        connected(&bridge).await;
        assert_ne!(old, live, "precondition: the connect replaced the socket");
        // The fresh connection's open re-attaches the recorded viewer by tab.
        let asked = second.heard_until(|v| v["kind"] == "browser_view").await;
        assert_eq!(asked["seat"], seat(), "the re-attach asked for the recorded seat");
        assert_eq!(asked["tab"], json!(4), "and the tab it landed on");
        drain(&mut rx);
        let generation = bridge.lock().attach_generation;
        bridge.reattach_failed(old, generation, "the browser could not be attached");
        bridge.reattach_failed(
            live,
            generation.wrapping_sub(1),
            "the browser could not be attached",
        );
        assert!(inbound_frames(&mut rx).is_empty(), "a superseded re-attach reached the page");
        {
            let state = bridge.lock();
            assert_eq!(
                state.attach.as_ref().and_then(|attach| attach.tab),
                Some(4),
                "a superseded re-attach cleared the live attach",
            );
            assert_eq!(
                state.attach_generation, generation,
                "a superseded re-attach moved the generation",
            );
        }

        // The live socket's own re-attach still fails the surface when refused.
        let id = asked["reply_to"].as_u64().expect("the asker minted a reply id");
        second
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": id,
                "body": { "ok": false, "why": "the browser could not be attached" },
            }))
            .expect("broadcast");
        let ClientEvent::Inbound(frame) =
            event(&mut rx, is_inbound_kind("browser_surface_failed")).await
        else {
            unreachable!("filtered to inbound")
        };
        assert_eq!(frame["reason"], json!("the browser could not be attached"));
        assert!(bridge.lock().attach.is_none(), "the refused live attach was kept");
    }

    /// **A refusal for a superseded attach generation neither lowers nor
    /// fails the surface now up.** The failure is pinned to the socket and
    /// attach token the re-attach started under: the check, the shell event
    /// and the frame share the one guard, while the lower runs after it,
    /// pinned to the same token in the viewer's own state.
    #[test]
    fn a_superseded_reattach_failure_leaves_the_live_attach_alone() {
        let (bridge, mut rx) = bridge();
        bridge.heartbeat(Some(true));
        {
            let mut state = bridge.lock();
            state.socket_id = 42;
            state.attach = Some(Attach { seat: seat(), tab: Some(7), page: None });
            state.attach_generation = 4;
        }
        bridge.reattach_failed(42, 3, "the browser could not be attached");
        bridge.reattach_failed(41, 4, "the browser could not be attached");
        {
            let state = bridge.lock();
            assert_eq!(
                state.attach.as_ref().and_then(|attach| attach.tab),
                Some(7),
                "a superseded re-attach's refusal cleared the live attach",
            );
            assert_eq!(state.attach_generation, 4, "a superseded refusal moved the generation");
        }
        assert!(rx.try_recv().is_err(), "a superseded refusal queued a shell event or a frame");

        let before = bridge.locks.load(Ordering::Relaxed);
        bridge.reattach_failed(42, 4, "the browser could not be attached");
        assert_eq!(bridge.locks.load(Ordering::Relaxed) - before, 1, "the refusal takes one guard");
        {
            let state = bridge.lock();
            assert!(state.attach.is_none(), "the live refusal kept the dead attach");
            assert_eq!(state.attach_in_flight, None, "the refusal left an attach in flight");
            assert_eq!(state.attach_generation, 4, "the live refusal moved the generation");
        }
        let shell = rx.try_recv().expect("the failure's shell event crossed the sink");
        match &shell.event {
            ClientEvent::Shell { event, payload } => {
                assert_eq!(*event, "browser_surface_failed", "the failure reaches the shell");
                assert_eq!(payload["id"], Value::Null, "a refused re-attach names no tab");
                assert_eq!(payload["tab"], Value::Null, "a refused re-attach names no tab");
                assert_eq!(
                    payload["reason"],
                    json!("the browser could not be attached"),
                    "the shell event carries the refusal's reason",
                );
            }
            other => panic!("expected a shell event, got {other:?}"),
        }
        let frames = inbound_frames(&mut rx);
        assert_eq!(frames.len(), 1, "the live refusal reaches the page once: {frames:?}");
        assert_eq!(frames[0]["kind"], json!("browser_surface_failed"));
        assert_eq!(frames[0]["reason"], json!("the browser could not be attached"));
    }

    /// **Overlapping attach answers answered in request order keep the last
    /// attach.** Each attach claims a fresh token when it starts, so the
    /// earlier answer is already superseded when it lands and cannot leave
    /// the bridge recording the earlier tab while the page shows the later.
    #[tokio::test]
    async fn overlapping_in_order_attach_answers_keep_the_last_attach() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let generation = bridge.lock().attach_generation;
        drain(&mut rx);

        let early = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        let asked = server.heard_until(|v| v["kind"] == "browser_view").await;
        let early_id = asked["reply_to"].as_u64().expect("the early asker minted a reply id");
        let late = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(7)).await }
        });
        let asked = server.heard_until(|v| v["kind"] == "browser_view").await;
        let late_id = asked["reply_to"].as_u64().expect("the late asker minted a reply id");
        assert_eq!(
            asked["tab"],
            json!(7),
            "the wire order follows the generation order: the later request went out second",
        );

        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": early_id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": 4 },
            }))
            .expect("broadcast");
        early.await.expect("the task joins").expect("the early attach answered");
        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": late_id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": 7 },
            }))
            .expect("broadcast");
        late.await.expect("the late task joins").expect("the late attach landed");
        {
            let state = bridge.lock();
            assert_eq!(
                state.attach.as_ref().and_then(|attach| attach.tab),
                Some(7),
                "the earlier answer overwrote the later attach",
            );
            assert_eq!(
                state.attach_generation,
                generation + 2,
                "both starts claimed a token and the last one owns the surface",
            );
            assert_eq!(state.attach_in_flight, None, "the landed attach left a mark in flight");
        }
        assert!(inbound_frames(&mut rx).is_empty(), "a landed attach emitted a failure");
    }

    /// **An earlier refused attach does not clear or lower a later one.** The
    /// later attach claimed a newer token, so the earlier refusal is stale:
    /// it clears nothing, lowers nothing and reaches no page.
    #[tokio::test]
    async fn a_refused_early_attach_does_not_clear_a_later_one() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        drain(&mut rx);

        let early = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        let asked = server.heard_until(|v| v["kind"] == "browser_view").await;
        let early_id = asked["reply_to"].as_u64().expect("the early asker minted a reply id");
        let late = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(7)).await }
        });
        let asked = server.heard_until(|v| v["kind"] == "browser_view").await;
        let late_id = asked["reply_to"].as_u64().expect("the late asker minted a reply id");

        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": early_id,
                "body": { "ok": false, "why": "tab 4 is not open" },
            }))
            .expect("broadcast");
        assert!(
            early.await.expect("the task joins").is_err(),
            "the refusal is the caller's answer",
        );
        assert!(
            inbound_frames(&mut rx).is_empty(),
            "a superseded attach's refusal reached the page",
        );
        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": late_id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": 7 },
            }))
            .expect("broadcast");
        late.await.expect("the task joins").expect("the late attach landed");
        {
            let state = bridge.lock();
            assert_eq!(
                state.attach.as_ref().and_then(|attach| attach.tab),
                Some(7),
                "the earlier refusal cleared the later attach",
            );
            assert_eq!(state.attach_in_flight, None, "the landed attach left a mark in flight");
        }
        assert!(inbound_frames(&mut rx).is_empty(), "the refused attach reached the page");
    }

    /// **A stale re-attach answer sends no detach.** The server's
    /// `BrowserDetach` detaches the whole connection's viewer; a re-attach
    /// whose answer lands after a newer attach owns the socket must leave it
    /// alone, since the newer attach's request is already ordered behind it
    /// on the wire.
    #[tokio::test]
    async fn a_stale_reattach_answer_does_not_detach_a_newer_attach() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let opening = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        answer_attach(&mut server).await;
        opening.await.expect("the task joins").expect("the attach landed");

        server.kill.send(()).expect("the stub drops its connections");
        let reattached = server.heard_until(|v| v["kind"] == "browser_view").await;
        let reattach_id = reattached["reply_to"].as_u64().expect("the re-attach minted a reply id");
        assert_eq!(reattached["tab"], json!(4), "the reconnect re-attached the recorded tab");

        let newer = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(7)).await }
        });
        let asked = server.heard_until(|v| v["kind"] == "browser_view").await;
        let newer_id = asked["reply_to"].as_u64().expect("the newer asker minted a reply id");
        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": newer_id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": 7 },
            }))
            .expect("broadcast");
        newer.await.expect("the task joins").expect("the newer attach landed");
        drain(&mut rx);

        let before = bridge.locks.load(Ordering::Relaxed);
        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": reattach_id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": 4 },
            }))
            .expect("broadcast");
        past_lock(&bridge, before).await;
        let heard = heard_quiet(&mut server).await;
        assert!(
            heard.iter().all(|frame| frame["kind"] != json!("browser_detach")),
            "a stale re-attach answer detached the newer viewer: {heard:?}",
        );
        assert_eq!(
            bridge.lock().attach.as_ref().and_then(|attach| attach.tab),
            Some(7),
            "a stale re-attach answer overwrote the newer attach",
        );
        assert!(inbound_frames(&mut rx).is_empty(), "a stale re-attach answer reached the page");
    }

    /// **A superseded re-attach failure does not fail the surface a later
    /// re-attach restored.** Each re-attach claims a fresh token when it
    /// starts, so the earlier failure holds an older token and reaches
    /// nothing.
    #[tokio::test]
    async fn a_superseded_reattach_failure_leaves_the_restored_surface_alone() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let opening = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        answer_attach(&mut server).await;
        opening.await.expect("the task joins").expect("the attach landed");

        server.kill.send(()).expect("the stub drops its connections");
        let first = server.heard_until(|v| v["kind"] == "browser_view").await;
        let first_id = first["reply_to"].as_u64().expect("the first re-attach minted a reply id");
        let live = bridge.lock().socket_id;
        bridge.socket_event(live, SocketEvent::Status(Status::Open));
        let second = server.heard_until(|v| v["kind"] == "browser_view").await;
        let second_id = second["reply_to"].as_u64().expect("the later re-attach minted a reply id");

        let before = bridge.locks.load(Ordering::Relaxed);
        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": second_id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": 4 },
            }))
            .expect("broadcast");
        past_lock(&bridge, before).await;
        drain(&mut rx);

        let before = bridge.locks.load(Ordering::Relaxed);
        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": first_id,
                "body": { "ok": false, "why": "the browser could not be attached" },
            }))
            .expect("broadcast");
        past_lock(&bridge, before).await;
        {
            let state = bridge.lock();
            assert_eq!(
                state.attach.as_ref().and_then(|attach| attach.tab),
                Some(4),
                "a superseded re-attach's failure cleared the restored attach",
            );
        }
        assert!(
            inbound_frames(&mut rx).is_empty(),
            "a superseded re-attach's failure reached the page",
        );
    }

    /// **A refused Open is the surface's failure, not the last tab's
    /// picture.** The page's own Open asks directly; its refusal must lower
    /// the overlay and clear the attach, exactly as a reconnect's does.
    #[tokio::test]
    async fn a_refused_open_lowers_the_previous_surface() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let opening = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        answer_attach(&mut server).await;
        opening.await.expect("the task joins").expect("the attach landed");

        let refused = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(9)).await }
        });
        let asked = server.heard_until(|v| v["kind"] == "browser_view").await;
        let id = asked["reply_to"].as_u64().expect("the asker minted a reply id");
        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": id,
                "body": { "ok": false, "why": "tab 9 is not open" },
            }))
            .expect("broadcast");

        assert!(
            refused.await.expect("the task joins").is_err(),
            "the refusal is the caller's answer"
        );
        let caught = event(&mut rx, is_inbound_kind("browser_surface_failed")).await;
        let ClientEvent::Inbound(frame) = caught else { unreachable!("filtered to inbound") };
        assert_eq!(frame["reason"], json!("tab 9 is not open"));
        assert!(bridge.lock().attach.is_none(), "the dead tab is not asked for again");
    }

    /// **An attach answer belongs to the connection and attach generation it
    /// started under.** Two raises in flight, the later's answer landing
    /// first: the earlier answer must not overwrite the attachment the later
    /// one owns, though its caller still receives its own answer.
    #[tokio::test]
    async fn an_attach_answer_is_pinned_to_the_generation_it_started_under() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let generation = bridge.lock().attach_generation;
        drain(&mut rx);

        let early = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        let asked = server.heard_until(|v| v["kind"] == "browser_view").await;
        let early_id = asked["reply_to"].as_u64().expect("the early asker minted a reply id");
        let late = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(7)).await }
        });
        let asked = server.heard_until(|v| v["kind"] == "browser_view").await;
        let late_id = asked["reply_to"].as_u64().expect("the late asker minted a reply id");

        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": late_id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": 7 },
            }))
            .expect("broadcast");
        late.await.expect("the late task joins").expect("the late attach landed");
        {
            let state = bridge.lock();
            assert_eq!(
                state.attach.as_ref().and_then(|attach| attach.tab),
                Some(7),
                "the late attach landed its own tab",
            );
            assert_eq!(
                state.attach_generation,
                generation + 2,
                "each attach claimed a token when it started; the later one owns the surface",
            );
        }

        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": early_id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": 4 },
            }))
            .expect("broadcast");
        let answered =
            early.await.expect("the early task joins").expect("the early attach answered");
        assert_eq!(answered["tab"], json!(4), "the caller still receives its own answer");
        {
            let state = bridge.lock();
            assert_eq!(
                state.attach.as_ref().and_then(|attach| attach.tab),
                Some(7),
                "a superseded attach answer overwrote the live attach",
            );
            assert_eq!(
                state.attach_generation,
                generation + 2,
                "a superseded attach answer moved the generation",
            );
        }
    }

    /// **A refused attach belongs to the connection and attach generation it
    /// started under.** A refusal for a superseded generation, or one naming
    /// a superseded socket, must not clear the live attach, move its
    /// generation, lower the overlay or reach the page.
    #[tokio::test]
    async fn a_refused_attach_is_pinned_to_its_socket_and_generation() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let generation = bridge.lock().attach_generation;
        drain(&mut rx);

        let early = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        let asked = server.heard_until(|v| v["kind"] == "browser_view").await;
        let early_id = asked["reply_to"].as_u64().expect("the early asker minted a reply id");
        let late = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(7)).await }
        });
        let asked = server.heard_until(|v| v["kind"] == "browser_view").await;
        let late_id = asked["reply_to"].as_u64().expect("the late asker minted a reply id");

        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": late_id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": 7 },
            }))
            .expect("broadcast");
        late.await.expect("the late task joins").expect("the late attach landed");
        drain(&mut rx);

        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": early_id,
                "body": { "ok": false, "why": "tab 4 is not open" },
            }))
            .expect("broadcast");
        assert!(
            early.await.expect("the early task joins").is_err(),
            "the refusal is the caller's answer",
        );
        {
            let state = bridge.lock();
            assert_eq!(
                state.attach.as_ref().and_then(|attach| attach.tab),
                Some(7),
                "a superseded attach's refusal cleared the live attach",
            );
            assert_eq!(
                state.attach_generation,
                generation + 2,
                "a superseded attach's refusal moved the generation",
            );
        }
        assert!(
            inbound_frames(&mut rx).is_empty(),
            "a superseded attach's refusal reached the page",
        );

        let live = bridge.lock().socket_id;
        let token = bridge.lock().attach_generation;
        bridge.drop_attach(live.wrapping_add(999), token, "the old socket went");
        {
            let state = bridge.lock();
            assert_eq!(
                state.attach.as_ref().and_then(|attach| attach.tab),
                Some(7),
                "a superseded socket's refusal cleared the live attach",
            );
            assert_eq!(
                state.attach_generation,
                generation + 2,
                "a superseded socket's refusal moved the generation",
            );
        }
        assert!(
            inbound_frames(&mut rx).is_empty(),
            "a superseded socket's refusal reached the page",
        );
    }

    /// **A refused attach clears the attach and fails the surface under one
    /// guard; the lower sits outside it.** The state change and the failure
    /// frame share the guard, while the viewer's state lock and the overlay
    /// draw the lower takes are never held under the bridge lock.
    #[test]
    fn a_refused_attach_clears_and_fails_under_one_guard() {
        let (bridge, mut rx) = bridge();
        {
            let mut state = bridge.lock();
            state.socket_id = 7;
            state.attach = Some(Attach { seat: seat(), tab: Some(2), page: None });
            state.attach_generation = 3;
            state.attach_in_flight = Some(AttachOp::Attach);
        }
        let before = bridge.locks.load(Ordering::Relaxed);
        bridge.drop_attach(7, 3, "tab 2 is not open");
        assert_eq!(
            bridge.locks.load(Ordering::Relaxed) - before,
            1,
            "the refusal's state change takes one guard; the lower is not behind a second",
        );
        {
            let state = bridge.lock();
            assert!(state.attach.is_none(), "the refused attach was kept");
            assert!(state.attach_in_flight.is_none(), "the refused attach stayed in flight");
            assert_eq!(state.attach_generation, 3, "the refusal moved its own token");
        }
        let frames = inbound_frames(&mut rx);
        assert_eq!(frames.len(), 1, "the refusal reaches the page once: {frames:?}");
        assert_eq!(frames[0]["kind"], json!("browser_surface_failed"));
        assert_eq!(frames[0]["reason"], json!("tab 2 is not open"));
    }

    /// **A refused attach pins its lower to its own token in the viewer's
    /// state.** The bridge releases its guard before lowering, so the token
    /// travels to the viewer's own check; a newer attach's viewer is never
    /// cleared by an earlier refusal.
    #[test]
    fn a_refused_attach_pins_its_lower_to_its_own_token() {
        let (bridge, _rx) = bridge();
        {
            let mut state = bridge.lock();
            state.socket_id = 7;
            state.attach = Some(Attach { seat: seat(), tab: Some(2), page: None });
            state.attach_generation = 3;
            state.attach_in_flight = Some(AttachOp::Attach);
        }
        bridge.drop_attach(7, 3, "tab 2 is not open");
        assert_eq!(
            *bridge.lowers.lock().unwrap_or_else(PoisonError::into_inner),
            vec![ViewerLower::IfToken(3)],
            "the refusal asks the viewer to lower pinned to its own token",
        );

        // A superseded refusal reaches the viewer no further.
        bridge.lock().attach_generation = 4;
        bridge.drop_attach(7, 3, "tab 2 is not open");
        assert_eq!(
            bridge.lowers.lock().unwrap_or_else(PoisonError::into_inner).len(),
            1,
            "a superseded refusal asked the viewer to lower",
        );
    }

    /// **Every browser failure path lowers the viewer off the bridge guard.**
    /// The viewer lower takes the viewer's surface lock, and a main-thread
    /// layout (`surface::attach` in `show`/`set_rect`) can hold it; a lower
    /// under the bridge guard would stall every bridge user behind it. The
    /// viewer's state lock is released before every surface call. Each path
    /// also carries the attach token it read under the guard.
    #[test]
    fn the_browser_failure_lowers_run_off_the_bridge_guard() {
        let (bridge, mut rx) = bridge();
        bridge.heartbeat(Some(true));
        {
            let mut state = bridge.lock();
            state.socket_id = 7;
            state.attach = Some(Attach { seat: seat(), tab: Some(2), page: None });
            state.attach_generation = 3;
            state.attach_in_flight = Some(AttachOp::Attach);
        }
        let before = bridge.lowers.lock().unwrap_or_else(PoisonError::into_inner).len();
        let before_unlocked = bridge.lowers_unlocked.load(Ordering::Relaxed);

        bridge.drop_attach(7, 3, "tab 2 is not open");
        {
            let mut state = bridge.lock();
            state.attach = Some(Attach { seat: seat(), tab: Some(2), page: None });
            state.attach_generation = 4;
        }
        bridge.reattach_failed(7, 4, "the browser could not be attached");
        deliver(&bridge, json!({ "kind": "error", "what": "browser_view", "why": "no" }));
        deliver(
            &bridge,
            json!({
                "kind": "browser_surface_failed",
                "id": 1,
                "tab": 2,
                "reason": "stopped",
            }),
        );
        drain(&mut rx);

        let lowers = bridge.lowers.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(
            &lowers[before..],
            &[
                ViewerLower::IfToken(3),
                ViewerLower::IfToken(4),
                ViewerLower::IfToken(4),
                ViewerLower::For { id: Some(1), tab: Some(2), token: 4 },
            ],
            "each failure path pins its lower to the attach token it read under the guard",
        );
        assert_eq!(
            bridge.lowers_unlocked.load(Ordering::Relaxed) - before_unlocked,
            4,
            "a browser failure lowered the viewer under the bridge guard",
        );
    }

    /// **A failure processed after a new claim pins its lower to the
    /// generation that installed the pair the viewer still shows, not the
    /// freshly claimed one.** The pump and the attach command run
    /// concurrently: an old pair's failure read after the next attach
    /// claimed its token must not name the new generation, or the claimed
    /// attach's viewer is lowered.
    #[test]
    fn a_failure_after_a_new_claim_pins_the_installed_pairs_generation() {
        let (bridge, mut rx) = bridge();
        bridge.heartbeat(Some(true));
        {
            let mut state = bridge.lock();
            state.socket_id = 7;
            state.attach = Some(Attach { seat: seat(), tab: Some(2), page: None });
            state.attach_generation = 3;
        }
        deliver(&bridge, json!({ "kind": "browser_view", "id": 5, "tab": 2, "profile": "p" }));
        let pair = bridge.lock().viewer_pair;
        assert_eq!(pair, Some((5, 2)), "the push named the viewed pair");
        drain(&mut rx);

        let claimed = {
            let mut state = bridge.lock();
            claim_attach(&mut state, AttachOp::Attach, Some(3))
        };
        assert_eq!(claimed, 4, "the new attach claimed the next generation");
        assert_eq!(bridge.lock().viewer_pair, None, "the claim clears the pending pair");

        let before = bridge.lowers.lock().unwrap_or_else(PoisonError::into_inner).len();
        deliver(
            &bridge,
            json!({ "kind": "browser_surface_failed", "id": 5, "tab": 2, "reason": "stopped" }),
        );
        deliver(&bridge, json!({ "kind": "error", "what": "browser_view", "why": "no" }));
        drain(&mut rx);
        let lowers = bridge.lowers.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(
            &lowers[before..],
            &[ViewerLower::For { id: Some(5), tab: Some(2), token: 3 }, ViewerLower::IfToken(3)],
            "a failure after a new claim pinned its lower to the freshly claimed generation",
        );
    }

    /// **A detach keeps the installed pair's generation for a stale
    /// failure's lower.** The viewer still holds the old pair and token after
    /// the takeover lowers, so a failure processed after the next attach
    /// claimed a fresh generation pins to the installed pair's generation
    /// instead. The genuine refusals still lower: the pushed pair's own
    /// failure, the claimed attach's reply-routed refusal, and an
    /// identity-less failure once no newer claim is pending (the refusal
    /// cleared the installed generation, or no pair was installed). While a
    /// newer claim is pending, an identity-less failure pins to the
    /// installed pair's generation and is refused by the viewer's token pin,
    /// leaving the claimed viewer to the claim's own resolution.
    #[test]
    fn a_detach_keeps_the_installed_pairs_generation_for_a_stale_failure() {
        let (bridge, mut rx) = bridge();
        bridge.heartbeat(Some(true));
        {
            let mut state = bridge.lock();
            state.socket_id = 7;
            state.attach = Some(Attach { seat: seat(), tab: Some(2), page: None });
            state.attach_generation = 3;
        }
        deliver(&bridge, json!({ "kind": "browser_view", "id": 5, "tab": 2, "profile": "p" }));
        assert_eq!(
            bridge.lock().viewer_pair_generation,
            Some(3),
            "the push records the generation that installed the pair",
        );
        drain(&mut rx);

        bridge.browser_detach();
        assert_eq!(bridge.lock().attach_generation, 4, "the detach bumps the generation");
        assert_eq!(
            bridge.lock().viewer_pair_generation,
            Some(3),
            "the detach dropped the installed pair's generation while the viewer kept the pair",
        );
        let claimed = {
            let mut state = bridge.lock();
            claim_attach(&mut state, AttachOp::Attach, Some(2))
        };
        assert_eq!(claimed, 5, "the new attach claimed the next generation");

        let before = bridge.lowers.lock().unwrap_or_else(PoisonError::into_inner).len();
        deliver(&bridge, json!({ "kind": "error", "what": "browser_view", "why": "no" }));
        deliver(
            &bridge,
            json!({ "kind": "browser_surface_failed", "id": 5, "tab": 2, "reason": "stopped" }),
        );
        drain(&mut rx);
        let lowers = bridge.lowers.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(
            &lowers[before..],
            &[ViewerLower::IfToken(3), ViewerLower::For { id: Some(5), tab: Some(2), token: 3 }],
            "a stale failure after a detach pinned its lower to the freshly claimed generation",
        );

        // While the claim is still pending, an identity-less failure is not
        // filtered by the pair check but still pins to the installed pair's
        // generation, which the viewer's token pin refuses.
        let before = lowers.len();
        deliver(&bridge, json!({ "kind": "browser_surface_failed", "reason": "stopped" }));
        drain(&mut rx);
        let lowers = bridge.lowers.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(
            &lowers[before..],
            &[ViewerLower::For { id: None, tab: None, token: 3 }],
            "an identity-less failure during the claim did not pin to the installed pair's generation",
        );

        // The claimed attach's push names its pair, and that pair's own
        // failure lowers it.
        let before = lowers.len();
        deliver(&bridge, json!({ "kind": "browser_view", "id": 5, "tab": 2, "profile": "p" }));
        assert_eq!(
            bridge.lock().viewer_pair_generation,
            Some(5),
            "the claimed attach's push replaced the installed pair's generation",
        );
        deliver(
            &bridge,
            json!({ "kind": "browser_surface_failed", "id": 5, "tab": 2, "reason": "stopped" }),
        );
        drain(&mut rx);
        let lowers = bridge.lowers.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(
            &lowers[before..],
            &[ViewerLower::For { id: Some(5), tab: Some(2), token: 5 }],
            "the pushed pair's own failure did not lower at its generation",
        );

        // A reply-routed refused attach clears the pair generation and lowers
        // pinned to the claimed token.
        let before = lowers.len();
        bridge.drop_attach(7, 5, "tab 2 is not open");
        assert_eq!(
            bridge.lock().viewer_pair_generation,
            None,
            "the refused attach kept the pair generation",
        );
        let lowers = bridge.lowers.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(
            &lowers[before..],
            &[ViewerLower::IfToken(5)],
            "the refused attach did not lower pinned to its claimed token",
        );

        // With the refusal cleared the installed pair's generation and no
        // newer claim pending, an identity-less failure pins to the attach
        // generation and lowers.
        let before = lowers.len();
        deliver(&bridge, json!({ "kind": "browser_surface_failed", "reason": "stopped" }));
        drain(&mut rx);
        let lowers = bridge.lowers.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(
            &lowers[before..],
            &[ViewerLower::For { id: None, tab: None, token: 5 }],
            "an identity-less failure did not pin to the attach generation",
        );
    }

    /// **A connect keeps the installed pair's generation for a stale
    /// failure's lower.** The viewer still holds the old pair and token
    /// across the reconnect; the open claims the next generation for the
    /// re-attach, and a stale failure before the push pins to the installed
    /// pair's generation rather than the claimed one. While that claim is
    /// pending, an identity-less failure pins to the installed pair's
    /// generation too and is refused by the viewer's token pin, leaving the
    /// claimed viewer to the claim's own resolution.
    #[tokio::test]
    async fn a_connect_keeps_the_installed_pairs_generation_for_a_stale_failure() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.heartbeat(Some(true));
        {
            let mut state = bridge.lock();
            state.attach = Some(Attach { seat: seat(), tab: Some(2), page: None });
            state.attach_generation = 3;
        }
        deliver(&bridge, json!({ "kind": "browser_view", "id": 5, "tab": 2, "profile": "p" }));
        assert_eq!(
            bridge.lock().viewer_pair_generation,
            Some(3),
            "the push records the generation that installed the pair",
        );
        drain(&mut rx);

        bridge.connect(server.url.clone());
        connected(&bridge).await;
        {
            let state = bridge.lock();
            assert_eq!(
                state.attach_generation, 4,
                "the open claimed the next generation for the re-attach",
            );
            assert_eq!(state.viewer_pair, None, "the connect cleared the pending pair");
            assert_eq!(
                state.viewer_pair_generation,
                Some(3),
                "the connect dropped the installed pair's generation while the viewer kept the pair",
            );
        }
        drain(&mut rx);

        let before = bridge.lowers.lock().unwrap_or_else(PoisonError::into_inner).len();
        deliver(&bridge, json!({ "kind": "error", "what": "browser_view", "why": "no" }));
        deliver(
            &bridge,
            json!({ "kind": "browser_surface_failed", "id": 5, "tab": 2, "reason": "stopped" }),
        );
        drain(&mut rx);
        let lowers = bridge.lowers.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(
            &lowers[before..],
            &[ViewerLower::IfToken(3), ViewerLower::For { id: Some(5), tab: Some(2), token: 3 }],
            "a stale failure after a connect pinned its lower to the freshly claimed generation",
        );

        // While the re-attach's claim is still pending, an identity-less
        // failure pins to the installed pair's generation too.
        let before = lowers.len();
        deliver(&bridge, json!({ "kind": "browser_surface_failed", "reason": "stopped" }));
        drain(&mut rx);
        let lowers = bridge.lowers.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(
            &lowers[before..],
            &[ViewerLower::For { id: None, tab: None, token: 3 }],
            "an identity-less failure during the re-attach claim did not pin to the installed pair's generation",
        );
    }

    /// **A lowered takeover stays lowered across a reconnect.** The re-attach
    /// follows the surface, not the profile: asking again after Done would put
    /// a viewer on a browser nobody is looking at, keeping the profile warm
    /// against the idle clock it just gave up.
    #[tokio::test]
    async fn a_lowered_takeover_does_not_reattach() {
        let (bridge, _rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("home"), false, false);
        let opening = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        answer_attach(&mut server).await;
        opening.await.expect("the task joins").expect("the attach landed");
        bridge.browser_detach();
        let _ = server.heard_until(|v| v["kind"] == "browser_detach").await;

        server.kill.send(()).expect("the stub drops its connections");
        // The reconnect's re-ask proves the connection is back; every frame
        // from there through the window is inspected for a second attach.
        let mut kinds = Vec::new();
        loop {
            let heard = server.next_heard().await;
            kinds.push(heard["kind"].clone());
            if heard["kind"] == json!("subscribe") {
                break;
            }
        }
        while let Ok(Some(heard)) =
            tokio::time::timeout(Duration::from_millis(500), server.heard.recv()).await
        {
            kinds.push(heard["kind"].clone());
        }
        assert!(
            !kinds.contains(&json!("browser_view")),
            "a lowered takeover is not attached again: {kinds:?}"
        );
    }

    /// **A lower with nothing attached says nothing.** The page lowers from
    /// more than one path for one takeover; each used to tell the server to
    /// detach an attachment that was already gone.
    #[test]
    fn a_detach_sends_only_when_a_takeover_was_attached() {
        let (bridge, _rx) = bridge();
        assert!(take_attach(&mut bridge.lock()).is_none(), "nothing was attached");
        bridge.lock().attach = Some(Attach { seat: seat(), tab: None, page: None });
        assert!(take_attach(&mut bridge.lock()).is_some(), "the first lower finds it");
        assert!(take_attach(&mut bridge.lock()).is_none(), "the second finds nothing");
    }

    /// **The lower takes one guard and sends the detach under it.** The
    /// socket post is non-blocking, so holding the state guard across it pins
    /// the lower between the attach it took and the wire: a newer attach
    /// cannot slip in between and be detached by this lower.
    #[tokio::test]
    async fn a_lower_takes_one_guard_and_sends_its_detach_under_it() {
        let (bridge, _rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        let opening = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        answer_attach(&mut server).await;
        opening.await.expect("the task joins").expect("the attach landed");

        let before = bridge.locks.load(Ordering::Relaxed);
        bridge.browser_detach();
        assert_eq!(
            bridge.locks.load(Ordering::Relaxed) - before,
            1,
            "the lower takes one guard and posts the detach under it",
        );
        server.heard_until(|v| v["kind"] == "browser_detach").await;
        assert!(bridge.lock().attach.is_none(), "the lower kept the attach");
    }

    /// **A lower during an in-flight attach is ordered behind it on the wire
    /// and its landing does not bring the attach back.** The attach request
    /// went out under its own guard, the detach posts behind it, and the
    /// attach's late answer holds a superseded token.
    #[tokio::test]
    async fn a_lower_during_an_attach_detaches_it_and_discards_its_answer() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        drain(&mut rx);
        let opening = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(5)).await }
        });
        let asked = server.heard_until(|v| v["kind"] == "browser_view").await;
        let id = asked["reply_to"].as_u64().expect("the asker minted a reply id");

        let before = bridge.locks.load(Ordering::Relaxed);
        bridge.browser_detach();
        assert_eq!(
            bridge.locks.load(Ordering::Relaxed) - before,
            1,
            "the lower takes one guard and posts the detach under it",
        );
        let sent = server.heard_until(|v| v["kind"] == "browser_detach").await;
        assert_eq!(sent["kind"], json!("browser_detach"), "the in-flight attach is detached");

        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": 5 },
            }))
            .expect("broadcast");
        let landed =
            opening.await.expect("the task joins").expect("the late answer is still the caller's");
        assert_eq!(landed["tab"], json!(5), "the caller receives its own answer");
        assert!(bridge.lock().attach.is_none(), "a lowered attach came back");
        assert!(inbound_frames(&mut rx).is_empty(), "a lowered attach reached the page");
    }

    /// **A lowered attach's late push and kept frame are dropped.** The
    /// server sends its `browser_view` push and the kept frame before the
    /// reply; a lower that landed while the attach was in flight owns the
    /// viewer, so both are dropped even though they arrive before the reply.
    #[tokio::test]
    async fn a_lowered_attachs_push_and_kept_frame_are_dropped() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        drain(&mut rx);
        let opening = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        let asked = server.heard_until(|v| v["kind"] == "browser_view").await;
        let id = asked["reply_to"].as_u64().expect("the asker minted a reply id");
        bridge.browser_detach();
        server.heard_until(|v| v["kind"] == "browser_detach").await;

        server
            .say
            .send(json!({
                "kind": "browser_view",
                "id": 1,
                "tab": 4,
                "profile": "Busytools/work",
                "controller": null,
                "viewers": 1,
                "viewer": 1,
                "editable": false,
            }))
            .expect("broadcast");
        server.send_binary(&relayed_frame(1, 4, 1));
        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": 4 },
            }))
            .expect("broadcast");
        // A later push is the pump's barrier: everything the socket read
        // before it has been processed once this reaches the page.
        server.say.send(json!({ "kind": "browser_tabs", "tabs": [] })).expect("broadcast");
        let landed =
            opening.await.expect("the task joins").expect("the reply is still the caller's");
        assert_eq!(landed["tab"], json!(4), "the caller receives its own answer");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut seen = Vec::new();
        loop {
            let tagged = tokio::time::timeout_at(deadline, rx.recv())
                .await
                .expect("an event within the bound")
                .expect("the bridge still feeding");
            if matches!(
                &tagged.event,
                ClientEvent::Inbound(message) if message["kind"] == json!("browser_tabs")
            ) {
                break;
            }
            seen.push(tagged.event);
        }
        assert!(
            seen.iter().all(|event| {
                !matches!(
                    event,
                    ClientEvent::Inbound(message) if message["kind"] == json!("browser_view")
                ) && !matches!(
                    event,
                    ClientEvent::Shell { event, .. } if *event == "browser_view"
                )
            }),
            "a lowered attach's push reached the page: {seen:?}",
        );
        assert_eq!(
            bridge.frames_passed.load(Ordering::Relaxed),
            0,
            "a lowered attach's kept frame passed the attach gate",
        );
        assert!(bridge.lock().attach.is_none(), "a lowered attach came back");
    }

    /// **A live attach accepts the push and kept frame that precede its
    /// reply.** The push names the requested tab and the kept frame belongs
    /// to it, so both pass the attach gate while the attach is in flight.
    #[tokio::test]
    async fn a_live_attach_accepts_its_push_and_kept_frame_before_the_reply() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        drain(&mut rx);
        let opening = tokio::spawn({
            let bridge = Arc::clone(&bridge);
            async move { bridge.browser_view(seat(), Some(4)).await }
        });
        let asked = server.heard_until(|v| v["kind"] == "browser_view").await;
        let id = asked["reply_to"].as_u64().expect("the asker minted a reply id");
        server
            .say
            .send(json!({
                "kind": "browser_view",
                "id": 1,
                "tab": 4,
                "profile": "Busytools/work",
                "controller": null,
                "viewers": 1,
                "viewer": 1,
                "editable": false,
            }))
            .expect("broadcast");
        server.send_binary(&relayed_frame(1, 4, 1));
        let caught = event(&mut rx, is_inbound_kind("browser_view")).await;
        let ClientEvent::Inbound(frame) = caught else { unreachable!("filtered to inbound") };
        assert_eq!(frame["tab"], json!(4), "the push names the attached tab");
        // The kept frame is read on the socket task before the barrier push
        // that follows it, so by the time the barrier lands the gate has run.
        server.say.send(json!({ "kind": "browser_tabs", "tabs": [] })).expect("broadcast");
        let _ = event(&mut rx, is_inbound_kind("browser_tabs")).await;
        assert_eq!(
            bridge.frames_passed.load(Ordering::Relaxed),
            1,
            "the kept frame passed the attach gate",
        );
        server
            .say
            .send(json!({
                "kind": "reply",
                "reply_to": id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": 4 },
            }))
            .expect("broadcast");
        opening.await.expect("the task joins").expect("the attach landed");
        assert_eq!(
            bridge.lock().attach.as_ref().and_then(|attach| attach.tab),
            Some(4),
            "the attach landed its tab",
        );
    }

    /// **A download or a file ask belongs to the tab on screen.** The shell
    /// forwards another tab's to the page so a strip can draw it, but opening
    /// the save dialog or the picker would take over the person's view of a
    /// page they are not looking at.
    #[test]
    fn a_message_for_another_tab_is_not_the_viewed_pages() {
        let (bridge, _rx) = bridge();
        bridge.lock().attach = Some(Attach { seat: seat(), tab: Some(2), page: None });
        assert!(
            viewed_tab_allows(&bridge.lock(), &json!({ "tab": 2 })),
            "the viewed tab's message",
        );
        assert!(
            !viewed_tab_allows(&bridge.lock(), &json!({ "tab": 3 })),
            "another tab's is not the page's",
        );
        assert!(
            viewed_tab_allows(&bridge.lock(), &json!({})),
            "a message that names no tab is not filtered",
        );
        bridge.lock().attach = Some(Attach { seat: seat(), tab: None, page: None });
        assert!(
            viewed_tab_allows(&bridge.lock(), &json!({ "tab": 3 })),
            "before an attach names its tab, nothing is another tab's",
        );
    }

    /// **One panel at a time.** A newer ask that arrives while a picker is
    /// open does not stack a second panel; the open panel answers it.
    #[test]
    fn a_second_picker_claim_is_refused_while_one_is_open() {
        let flag = std::sync::atomic::AtomicBool::new(false);
        assert!(claim_picker(&flag), "the first ask opens the panel");
        assert!(!claim_picker(&flag), "a second ask does not open a panel of its own");
        flag.store(false, std::sync::atomic::Ordering::Release);
        assert!(claim_picker(&flag), "and the next ask after it opens one again");
    }

    /// **The open panel answers the newest ask.** The host cancels the
    /// callback the panel was opened for as soon as a second chooser arrives,
    /// so the panel's answer must follow the live id; `pick_files` takes no
    /// id for that reason and reads this one when the panel resolves.
    #[test]
    fn an_open_pickers_answer_follows_the_newest_ask() {
        let (bridge, _rx) = bridge();
        bridge.live_file.store(4, std::sync::atomic::Ordering::Release);
        assert_eq!(bridge.live_file.load(std::sync::atomic::Ordering::Acquire), 4);
        bridge.live_file.store(9, std::sync::atomic::Ordering::Release);
        assert_eq!(
            bridge.live_file.load(std::sync::atomic::Ordering::Acquire),
            9,
            "the newest ask is the one the panel's answer belongs to"
        );
    }

    /// **The page sees the file's own name.** A path answer keeps its
    /// basename, and a URI answer falls back to its last segment until
    /// Android's resolver names the document.
    #[test]
    fn a_chosen_files_name_is_its_own() {
        use tauri_plugin_fs::FilePath;

        assert_eq!(local_name(&FilePath::Path("/tmp/resume.pdf".into())), "resume.pdf");
        assert_eq!(local_name(&FilePath::Path("/tmp/0-resume.pdf".into())), "0-resume.pdf");
        let url =
            tauri::Url::parse("content://com.android.providers/document/msf%3A42").expect("a uri");
        assert_eq!(local_name(&FilePath::Url(url)), "msf%3A42");
    }

    /// **A file whose size is past the budget is refused before a byte is
    /// read**, and the running total is checked the same way; a client that
    /// read first would pull a huge file into memory only to refuse it.
    #[test]
    fn a_file_past_the_budget_is_refused_before_it_is_read() {
        let cap = forge_primitives::browser::MAX_UPLOAD_BYTES;
        assert!(!past_budget(0, 0, Some(cap)), "exactly the cap fits");
        assert!(past_budget(0, 0, Some(cap + 1)), "one byte over is refused");
        assert!(past_budget(0, cap, Some(1)), "the running total counts");
        assert!(!past_budget(0, 0, None), "an unknown size is read within the budget instead");
        assert!(
            past_budget(forge_primitives::browser::MAX_UPLOAD_FILES, 0, Some(1)),
            "past the file count is refused whatever its size"
        );
    }

    /// **The read stops one byte past the budget.** A reader with no end is
    /// asked for `remaining + 1` and no further, which is how a file that
    /// grew past the cap is told from one that fits.
    #[test]
    fn a_read_stops_one_byte_past_the_budget() {
        struct Endless {
            given: usize,
        }
        impl std::io::Read for Endless {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.given >= 9 {
                    return Err(std::io::Error::other("read past the budget"));
                }
                let count = buf.len().min(9 - self.given);
                buf[..count].fill(b'x');
                self.given += count;
                Ok(count)
            }
        }

        let bytes = read_within(Endless { given: 0 }, 8)
            .expect("the endless reader is asked for one byte past the budget");
        assert_eq!(bytes.len(), 9, "one byte past the budget is the answer");
    }

    /// **The picker's answer crosses under the dialog's id**, with the file
    /// name and base64 bytes the server decodes into the upload.
    #[tokio::test]
    async fn a_file_answer_crosses_the_socket_under_its_id() {
        let (bridge, _rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;

        bridge.answer_files(4, vec![json!({ "name": "cv.pdf", "data": "aGVsbG8=" })]);

        let heard = server.heard_until(|value| value["kind"] == "browser_file_answer").await;
        assert_eq!(heard["id"], 4, "under the id the chooser was asked with");
        assert_eq!(heard["files"][0]["name"], "cv.pdf");
        assert_eq!(heard["files"][0]["data"], "aGVsbG8=", "the bytes cross base64");
    }

    /// **A return reads no whole subject.** One socket connection multiplexes
    /// every subscription as a stream, so the home, the board and the seat all
    /// kept moving while the page was away: the beat that finds it back
    /// reconciles from what this half already holds, and nothing on this path
    /// asks the server for a whole subject (rule 32).
    #[tokio::test]
    async fn a_return_reads_no_whole_subject() {
        let (bridge, _rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("home"), true, false);
        bridge.subscribe(json!("board"), true, false);
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        // Drain what the setup wrote: the three subscribes and the showing.
        let _ = heard_quiet(&mut server).await;

        // A long background: the first beat back is a spell, and every beat
        // after it is ordinary. None of them touches the wire.
        park(&bridge);
        for _ in 0..3 {
            bridge.heartbeat(Some(true));
            let heard = heard_quiet(&mut server).await;
            assert!(heard.is_empty(), "a return spoke to the server: {heard:?}");
        }
    }

    /// **A return catches the drawn seat up from the record this half
    /// folded.** The copy, never an ask: the chat frames a park drops are
    /// rebuilt by the record, and nothing else rebuilds them.
    #[tokio::test]
    async fn a_return_hands_the_drawn_seat_its_record_without_asking() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);
        server.heard_until(|frame| frame["kind"] == "subscribe").await;

        // The page goes away: the chat frame the park counted is the one only
        // the record rebuilds.
        bridge.heartbeat(Some(false));
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": {
                    "chat_appended": {
                        "msg": { "type": "user", "message": { "content": [] } },
                        "key": seat()["session"],
                    },
                },
            }),
        )
        .await;
        assert_eq!(bridge.lock().suppressed, 1, "the frame was counted");

        // A wake is the same return: the record goes back, and the server is
        // asked for nothing.
        bridge.heartbeat(Some(true));
        assert_eq!(replayed(&mut rx), vec![seat()], "the seat is caught up");
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 0, "the catch-up asked the server: {heard:?}");
    }

    /// **A replacement is one whole read of the seat it names, and nothing
    /// else.** The frame carries the new occupant's session facts and no
    /// transcript, so the seat's record is owed one read; the home and the
    /// board moved by their own patches and are not the occupant's to read.
    #[tokio::test]
    async fn a_replacement_reads_the_seat_once_and_no_home_or_board() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.subscribe(json!("home"), true, false);
        bridge.subscribe(json!("board"), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);
        for _ in 0..3 {
            server.heard_until(|frame| frame["kind"] == "subscribe").await;
        }

        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": { "connected": { "key": seat()["session"], "session_id": "a-new-occupant" } },
            }),
        ).await;

        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 1, "one replacement is one seat read: {heard:?}");
        assert_eq!(reads_of(&heard, &json!("home")), 0, "and no home read: {heard:?}");
        assert_eq!(reads_of(&heard, &json!("board")), 0, "and no board read: {heard:?}");
    }

    /// **A burst of replacement frames for one swap is one read.**
    /// `connected` and `session_replaced` can land together for the same
    /// seat; while the first read is in flight the second joins it rather
    /// than buying a second whole encode.
    #[tokio::test]
    async fn a_replacement_burst_before_the_answer_is_one_read() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);
        server.heard_until(|frame| frame["kind"] == "subscribe").await;

        for name in ["connected", "session_replaced"] {
            sent(
                &bridge,
                json!({
                    "kind": "update",
                    "update": { name: { "key": seat()["session"], "session_id": "a-new-occupant" } },
                }),
            ).await;
        }

        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 1, "one swap is one seat read: {heard:?}");
    }

    /// **A held replay after the answer costs one extra read, and that is
    /// the chosen trade** (row ff93e126). A read holds every frame the seat
    /// emits while it runs and hands them over after its snapshot (`Reading`
    /// and `finish_read` in the transport); the join does not outlive the
    /// answer, because the shell cannot tell that replay from a genuine
    /// same-occupant seal - and joining a seal is the silent row-loss path.
    #[tokio::test]
    async fn a_held_replay_after_the_answer_asks_its_own_read() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        server.heard_until(|frame| frame["kind"] == "subscribe").await;
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);

        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 4,
                "update": {
                    "spawning": {
                        "key": seat()["session"],
                        "project_name": "proj",
                        "cwd": "/tmp",
                        "display_name": "proj",
                    },
                },
            }),
        )
        .await;
        let first = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&first, &seat()), 1, "spawning asks one read: {first:?}");

        // The pair's second frame arrives while the read runs (one swap, one
        // read so far), and its answer lands before the server's replay of it.
        let connected_frame = json!({
            "kind": "update",
            "seq": 5,
            "update": { "connected": { "key": seat()["session"], "session_id": "occ-1" } },
        });
        sent(&bridge, connected_frame.clone()).await;
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);

        sent(&bridge, connected_frame).await;
        let replay = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&replay, &seat()),
            1,
            "the replay after the answer asks its own read: {replay:?}",
        );
    }

    /// **A same-occupant seal after the answer asks again.** This is the
    /// round-3 Critical made a test: a heal or respawn that resumes the same
    /// id arrives `Spawning` then `Connected` under that id, and the
    /// `Connected` must not join the pre-seal read - the record would keep
    /// the run the seal ended and its stale count would drop new rows.
    #[tokio::test]
    async fn a_same_occupant_seal_after_the_answer_asks_again() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        server.heard_until(|frame| frame["kind"] == "subscribe").await;
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);

        let connected_frame = json!({
            "kind": "update",
            "seq": 4,
            "update": { "connected": { "key": seat()["session"], "session_id": "occ-1" } },
        });
        sent(&bridge, connected_frame.clone()).await;
        let first = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&first, &seat()), 1, "connected asks one read: {first:?}");
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);

        // The heal resumes the same id: this is a new run, not a replay.
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 5,
                "update": { "connected": { "key": seat()["session"], "session_id": "occ-1" } },
            }),
        )
        .await;
        let second = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&second, &seat()),
            1,
            "a same-occupant seal after the answer asks its own read: {second:?}",
        );
    }

    /// **A replacement after its read's answer asks again.** The join is for
    /// one occupant: a frame naming another occupant is a new replacement and
    /// gets its own whole read.
    #[tokio::test]
    async fn a_new_occupant_after_the_answer_asks_again() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        server.heard_until(|frame| frame["kind"] == "subscribe").await;
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);

        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 4,
                "update": { "connected": { "key": seat()["session"], "session_id": "occ-1" } },
            }),
        )
        .await;
        let first = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&first, &seat()), 1, "the first occupant asks: {first:?}");
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);

        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 5,
                "update": { "connected": { "key": seat()["session"], "session_id": "occ-2" } },
            }),
        )
        .await;
        let second = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&second, &seat()), 1, "a new occupant asks anew: {second:?}");
    }

    /// **A repaired stretch is folded into the copy.** The page folds the
    /// frames a range ask returns; without the same fold here, the catch-up
    /// a later park hands back would drop the repaired rows the page draws
    /// (rule 25).
    #[tokio::test]
    async fn a_repaired_stretch_is_folded_into_the_copy() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "turn_in_flight": false, "seq": 1 },
                "conversation": { "turns": [], "compaction_count": 0 },
                "state": { "queue": [] },
            })),
        )
        .await;
        event(&mut rx, is_inbound()).await;
        let _ = event(&mut rx, |event| matches!(event, ClientEvent::Framed { .. })).await;
        drain(&mut rx);

        sent(
            &bridge,
            json!({
                "kind": "seat_frames",
                "slot": seat()["session"],
                "epoch": null,
                "frames": [{
                    "seq": 5,
                    "update": {
                        "prompt_queued": {
                            "key": seat()["session"],
                            "uuid": "p1",
                            "text": "the repaired row",
                            "source": "you",
                        },
                    },
                }],
            }),
        )
        .await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));

        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(
            caught["data"]["state"]["queue"][0]["uuid"],
            json!("p1"),
            "the repaired row is in the copy the return hands back: {caught}",
        );
        assert_eq!(
            caught["data"]["header"]["seq"],
            json!(6),
            "and the repair's number is the fold's: {caught}",
        );
    }

    /// **A repair the copy already covers is not applied twice.** The page's
    /// #2564 rule mirrors here: a replayed repair must not double a row the
    /// copy already carries.
    #[tokio::test]
    async fn a_repaired_frame_the_copy_covers_is_not_applied_twice() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "seq": 1 },
                "conversation": { "turns": [], "compaction_count": 0 },
                "state": { "queue": [] },
            })),
        )
        .await;
        event(&mut rx, is_inbound()).await;
        let _ = event(&mut rx, |event| matches!(event, ClientEvent::Framed { .. })).await;
        drain(&mut rx);

        let repair = json!({
            "kind": "seat_frames",
            "slot": seat()["session"],
            "epoch": null,
            "frames": [{
                "seq": 1,
                "update": {
                    "chat_appended": {
                        "key": seat()["session"],
                        "msg": { "type": "user", "message": { "content": [] } },
                    },
                },
            }],
        });
        // The first delivery fills the gap; the second is a replay of the
        // same number and must be a no-op.
        sent(&bridge, repair.clone()).await;
        sent(&bridge, repair).await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));

        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        let turns = caught["data"]["conversation"]["turns"].as_array().expect("the turns");
        assert_eq!(turns.len(), 1, "the replayed repair opened a second turn: {caught}");
    }

    /// **A repaired failure does not clear a queue that moved on.** Without
    /// the covered-number guard, a replayed `connection_failed` empties rows
    /// queued after it - a silent loss on a repair.
    #[tokio::test]
    async fn a_repaired_failure_does_not_clear_a_newer_queue() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "seq": 1 },
                "conversation": { "turns": [], "compaction_count": 0 },
                "state": { "queue": [] },
            })),
        )
        .await;
        event(&mut rx, is_inbound()).await;
        let _ = event(&mut rx, |event| matches!(event, ClientEvent::Framed { .. })).await;
        drain(&mut rx);

        let live = |seq: u64, update: Value| json!({ "kind": "update", "seq": seq, "span": 1, "update": update });
        sent(
            &bridge,
            live(
                1,
                json!({ "prompt_queued": {
                    "key": seat()["session"], "uuid": "p1", "text": "one", "source": "you",
                }}),
            ),
        )
        .await;
        sent(&bridge, live(2, json!({ "connection_failed": { "key": seat()["session"] } }))).await;
        sent(
            &bridge,
            live(
                3,
                json!({ "prompt_queued": {
                    "key": seat()["session"], "uuid": "p2", "text": "two", "source": "you",
                }}),
            ),
        )
        .await;
        drain(&mut rx);

        // The page asks for its gap: the answer replays the failure at 2.
        sent(
            &bridge,
            json!({
                "kind": "seat_frames",
                "slot": seat()["session"],
                "epoch": null,
                "frames": [{
                    "seq": 2,
                    "update": { "connection_failed": { "key": seat()["session"] } },
                }],
            }),
        )
        .await;
        drain(&mut rx);
        park(&bridge);
        bridge.heartbeat(Some(true));

        let ClientEvent::Inbound(caught) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(
            caught["data"]["state"]["queue"][0]["uuid"],
            json!("p2"),
            "the replayed failure cleared a queue that moved on: {caught}",
        );
        assert_eq!(
            caught["data"]["header"]["seq"],
            json!(4),
            "and the covered replay did not move the count: {caught}",
        );
    }

    /// **A `seat_frames` repair folds with the live stream's rules.** A
    /// numbered connected seal in the repair bumps the seat's run (so an
    /// in-flight shell read answers stale and the folded record is kept), and
    /// a REPLACES frame in the repair asks its replacement read just as a
    /// live one does.
    #[tokio::test]
    async fn a_repaired_seal_bumps_the_run_and_asks_its_replacement_read() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        drain(&mut rx);
        let _ = heard_quiet(&mut server).await;
        let key = records::subject_key(&seat());

        // A live numbered seal asks the replacement read for its occupant.
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 2,
                "span": 1,
                "update": { "session_replaced": { "key": slot(), "session_id": "occ" } },
            }),
        )
        .await;
        let replacement_ask = wait_for_ask(&bridge, &key).await;
        let _ = heard_quiet(&mut server).await;
        assert_eq!(bridge.lock().runs.get(&key).copied().unwrap_or(0), 1);

        // A repair carrying a numbered connected seal bumps the run again.
        sent(
            &bridge,
            json!({
                "kind": "seat_frames",
                "slot": slot(),
                "epoch": null,
                "frames": [{
                    "seq": 3,
                    "update": { "connected": { "key": slot(), "session_id": "occ" } },
                }],
            }),
        )
        .await;
        assert_eq!(
            bridge.lock().runs.get(&key).copied().unwrap_or(0),
            2,
            "the repaired numbered seal bumped the run",
        );
        // The in-flight replacement read's answer is now stale by the run.
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 2 },
                "conversation": { "turns": ["stale"] },
            })),
        )
        .await;
        let ClientEvent::Inbound(stale) = event(&mut rx, is_inbound_kind("snapshot")).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(stale["ask"], json!(replacement_ask));
        assert_eq!(stale["provenance"]["kind"], json!("replacement"));
        assert_eq!(
            stale["provenance"]["fresh"],
            json!(false),
            "the run mismatch marked the answer stale: {stale}",
        );
        let record = bridge.lock().records.read(&key).expect("held").expect("record").clone();
        assert_eq!(
            record["header"]["seq"],
            json!(1),
            "the folded record kept its own count: {record}",
        );
        assert_eq!(
            record["conversation"]["turns"],
            json!([]),
            "the folded record kept its own frames: {record}",
        );
    }

    /// **A repaired REPLACES frame asks its replacement read.** The repair
    /// fold runs the same `acted` call the live update arm does, so a
    /// `connected` frame delivered through `seat_frames` fetches the occupant
    /// it named.
    #[tokio::test]
    async fn a_repaired_replaces_frame_asks_its_replacement_read() {
        let (bridge, _rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(
            &bridge,
            snapshot(json!({
                "header": { "session_id": "occ", "seq": 1 },
                "conversation": { "turns": [] },
            })),
        )
        .await;
        let _ = heard_quiet(&mut server).await;
        let key = records::subject_key(&seat());
        sent(
            &bridge,
            json!({
                "kind": "seat_frames",
                "slot": slot(),
                "epoch": null,
                "frames": [{
                    "seq": 2,
                    "update": { "connected": { "key": slot(), "session_id": "occ-2" } },
                }],
            }),
        )
        .await;
        let heard = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&heard, &seat()),
            1,
            "the repaired REPLACES asks its replacement read: {heard:?}",
        );
        let ask = wait_for_ask(&bridge, &key).await;
        let state = bridge.lock();
        assert!(
            matches!(
                state.asks.get(&ask).map(|wire| &wire.origin),
                Some(AskOrigin::Replacement { occupant }) if occupant.as_deref() == Some("occ-2")
            ),
            "the repaired seal asked for its occupant",
        );
        assert_eq!(
            state.runs.get(&key).copied().unwrap_or(0),
            1,
            "the numbered seal bumped the run",
        );
    }

    /// **A seal behind a review answer is owed one replacement read.**
    ///
    /// The server runs a review read off its loop and holds every frame the
    /// seat emits while it runs, handing them over after the snapshot
    /// (`Reading` and `finish_read` in the transport). The snapshot was
    /// encoded before the seal, so the seal announces an occupant that record
    /// predates - and the read that follows is the replacement's, not a
    /// duplicate of the review answer. It keeps the review declaration the
    /// page holds, because the review page's base must be the new occupant's.
    #[tokio::test]
    async fn a_seal_behind_a_review_answer_asks_one_replacement_read() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, true);
        server.heard_until(|frame| frame["kind"] == "subscribe").await;
        drain(&mut rx);

        // The review read's answer lands, and the seal the transport held
        // behind it follows.
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        let _ = event(&mut rx, |event| matches!(event, ClientEvent::Framed { .. })).await;
        drain(&mut rx);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "seq": 4,
                "update": {
                    "session_replaced": {
                        "key": seat()["session"],
                        "session_id": "a-new-occupant",
                    },
                },
            }),
        )
        .await;

        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &seat()), 1, "the seal is one read: {heard:?}");
        let read = heard
            .iter()
            .rev()
            .find(|frame| frame["kind"] == "subscribe" && frame["what"] == seat())
            .cloned()
            .expect("the replacement read went out");
        assert_eq!(
            read["review"],
            json!(true),
            "and it keeps the review declaration the page holds: {heard:?}",
        );
    }

    /// **A socket retry re-asks every held subject, and the beats after it
    /// read nothing.** The retry is the one whole read rule 32 allows there;
    /// the beat that follows it must not buy another. (A page re-attach is a
    /// different event: `Bridge::connect` spends the readers the replaced
    /// page left and the page's mounts are the reads, pinned by
    /// `a_page_reattach_reads_each_subject_once`.)
    #[tokio::test]
    async fn a_socket_retry_reasks_held_subjects_once() {
        let (bridge, _rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("home"), true, false);
        bridge.subscribe(json!("board"), true, false);
        for _ in 0..2 {
            server.heard_until(|frame| frame["kind"] == "subscribe").await;
        }

        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;

        server.kill.send(()).expect("the stub drops its connections");
        // The retry's handshake and re-subscribes run on the socket's own
        // task, so the first frame is awaited rather than raced by a quiet
        // window.
        let mut opens = vec![server.heard_until(|frame| frame["kind"] == "subscribe").await];
        opens.extend(heard_quiet(&mut server).await);
        assert_eq!(reads_of(&opens, &json!("home")), 1, "the retry re-asks home: {opens:?}");
        assert_eq!(reads_of(&opens, &json!("board")), 1, "and the board: {opens:?}");

        for _ in 0..3 {
            bridge.heartbeat(Some(true));
            let next = heard_quiet(&mut server).await;
            assert!(next.is_empty(), "a beat after the retry read again: {next:?}");
        }
    }

    /// **A hide too short for the return probe is still a wake.** Under
    /// `RETURN_HIDE_MS` the page sends no probe, and nothing asks for the
    /// seat the hide cost; the beats that follow stay fresh, so no spell
    /// answers it either. The frames the hide parked go back on the first
    /// visible beat, and the shown seat is caught up for the chat frames the
    /// park drops - the record is the only thing that rebuilds those.
    #[tokio::test]
    async fn a_wake_from_a_short_hide_takes_the_ring_and_catches_the_seat_up() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);

        // The page goes hidden for a moment: its beat says so, and two frames
        // land - one the ring holds, one only the record rebuilds.
        bridge.heartbeat(Some(false));
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": { "releasing": { "key": seat()["session"] } },
            }),
        )
        .await;
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": {
                    "chat_appended": {
                        "msg": { "type": "user", "message": { "content": [] } },
                        "key": seat()["session"],
                    },
                },
            }),
        )
        .await;
        assert_eq!(bridge.lock().suppressed, 2, "both frames were counted");
        drain(&mut rx);

        // The wake: a visible beat, well inside the spell window, so no
        // record hand-off from the spell path either.
        bridge.heartbeat(Some(true));
        let ClientEvent::Inbound(first) = event(&mut rx, is_inbound()).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(
            first["update"]["releasing"]["key"],
            seat()["session"],
            "the ring goes back on the wake"
        );
        assert_eq!(
            replayed(&mut rx),
            vec![seat()],
            "and the seat is caught up, because the chat frame the park dropped has no other carrier"
        );
    }

    /// **A wake that counted nothing buys nothing.** A hide with no frames
    /// lost nothing the record carries, so the first fresh visible beat asks
    /// for no record: the wake's cost is bounded by what actually landed.
    #[tokio::test]
    async fn a_wake_with_nothing_counted_hands_nothing_back() {
        let (bridge, mut rx) = bridge();
        let server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);

        bridge.heartbeat(Some(false));
        bridge.heartbeat(Some(true));
        assert_eq!(bridge.lock().suppressed, 0, "nothing landed in the hide");
        assert!(replayed(&mut rx).is_empty(), "a quiet wake hands nothing back");
    }

    /// **A reconnect while the page is hidden does not make it fresh.** A
    /// socket opening stamps the pulse (its re-subscribe answers should not
    /// be held for nothing), and the page's own visibility is what keeps a
    /// hidden page parked through it - the re-subscribe answers are held and
    /// flushed on the return, not emitted into a page that draws none.
    ///
    /// **No beat after the return reads anything.** The reopen re-subscribed
    /// every held subject itself, and the home and the board are current from
    /// the frames this half forwards (rule 32).
    #[tokio::test]
    async fn a_reconnect_while_hidden_stays_parked() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        bridge.subscribe(json!("home"), true, false);
        bridge.subscribe(json!("board"), true, false);
        bridge.showing(Some(slot()));
        sent(&bridge, snapshot(json!({ "conversation": { "turns": [] } }))).await;
        event(&mut rx, is_inbound()).await;
        drain(&mut rx);
        for _ in 0..3 {
            server.heard_until(|frame| frame["kind"] == "subscribe").await;
        }

        // A spell while the page still draws reads nothing.
        park(&bridge);
        bridge.heartbeat(Some(true));
        let _ = heard_quiet(&mut server).await;

        // The page says it is hidden, and the socket reconnects (which stamps
        // the pulse), and a frame lands behind both. The status move's own
        // connection notice is not the frame this test is about.
        bridge.heartbeat(Some(false));
        let id = bridge.lock().socket_id;
        bridge.socket_event(id, SocketEvent::Status(Status::Open));
        drain(&mut rx);
        sent(
            &bridge,
            json!({
                "kind": "update",
                "update": { "service_status": { "severity": "warning", "message": "a line" } },
            }),
        )
        .await;
        assert!(rx.try_recv().is_err(), "a hidden page is not handed a frame live");

        // The wake flushes the ring, and no beat after it reads anything: the
        // reopen's re-subscribes already asked.
        for _ in 0..2 {
            bridge.heartbeat(Some(true));
            let heard = heard_quiet(&mut server).await;
            for what in [json!("home"), json!("board"), seat()] {
                assert_eq!(reads_of(&heard, &what), 0, "a beat read {what}: {heard:?}");
            }
        }

        let ClientEvent::Inbound(first) = event(&mut rx, is_inbound()).await else {
            unreachable!("filtered to inbound");
        };
        assert_eq!(
            first["update"]["service_status"]["message"],
            json!("a line"),
            "the parked frame goes back on the return"
        );
    }

    /// **A page that re-attaches reads each subject once, not twice.**
    ///
    /// The laptop's return on 2026-12-06 11:07 attached once at 11:07:27 and
    /// the server sent the whole board twice 0.057 s apart (317,330 then
    /// 317,505 B) and the whole home twice 0.058 s apart, against that one
    /// attach - the RECONNECT class of 26a35f8e. Two whole-read asks went out
    /// for one subject on one attach: [`Bridge::connect`] re-subscribed every
    /// watched subject it still held once per page reader, and the page that
    /// asked for the socket had just booted, so its own mounts subscribed the
    /// same subjects again - the server answers every subscribe with a whole
    /// encode. **The stamps are what tells the two apart**: each ask names the
    /// page instance its `client_connect` answered with, `Bridge::connect`
    /// spends the readers of every instance it replaced, and the mounts the
    /// new page makes are then the attach's one whole read per subject.
    #[tokio::test]
    async fn a_page_reattach_reads_each_subject_once() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("home"), true, false);
        bridge.subscribe(json!("board"), true, false);
        let first = heard_quiet(&mut server).await;
        let first_home = reads_of(&first, &json!("home"));
        let first_board = reads_of(&first, &json!("board"));
        assert_eq!(first_home, 1, "the first attach reads the home once: {first:?}");
        assert_eq!(first_board, 1, "and the board once: {first:?}");

        // The page re-attaches within seconds - a webview reload on a live
        // shell, which is the shape a laptop's return produces: a fresh
        // attach, the mounts the new page instance makes, and its returned
        // pulse. The pulse itself reads nothing (rule 32).
        let _ = bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(json!("home"), true, false);
        bridge.subscribe(json!("board"), true, false);
        park(&bridge);
        bridge.heartbeat(Some(true));
        bridge.probe();
        drain(&mut rx);

        let heard = heard_quiet(&mut server).await;
        let home = reads_of(&heard, &json!("home"));
        let board = reads_of(&heard, &json!("board"));
        assert_eq!(home, 1, "one attach, one whole home read: {heard:?}");
        assert_eq!(board, 1, "one attach, one whole board read: {heard:?}");
    }

    /// **A fresh socket attach asks each subject once, and the board once.**
    ///
    /// Row f6ec21b7's 2026-12-10 attaches put their first three subject
    /// answers in 0.434 s, 0.193 s and 0.713 s, first subject answer to
    /// third; the server's own `frame_write` records name each attach's
    /// three as three subjects' first answers: `dictate` (63 B every time),
    /// the `home` roster (36,501, 36,521 and 36,535 B) and the `board`
    /// (357,056, 359,115 and 358,393 B), each the size the record carries as
    /// handed to the writer. This models the page's burst on this half and
    /// pins what this half does with it: the shell's connect writes nothing,
    /// and every subject the page asks for - the board included - is asked
    /// once. The asks sit at different scopes: dictate at the connection's
    /// open, the home for the shell's life, the board on the session and
    /// board routes, and the seat on a page showing one. The shell half
    /// carried no duplicate; this pins it so a later change cannot add one.
    #[tokio::test]
    async fn a_fresh_attach_asks_each_subject_once_and_the_board_once() {
        let (bridge, mut rx) = bridge();
        let mut server = stub().await;
        bridge.connect(server.url.clone());
        connected(&bridge).await;
        // **Pinned to the connection this test opened.** A redial writes its
        // own re-asks for the string subjects into the same stub stream, which
        // would read as asks the shell made; the generation tells a replaced
        // connection apart from the defect under guard.
        let generation = bridge.lock().generation;
        // **The shell's connect path is silent on a fresh attach**: no
        // replaced page left a watch, so every ask below is this test's own,
        // standing in for the page's - its connection subscribes dictate as
        // it opens, and the pages mount the home, the board and the seat.
        // The 300 ms quiet window `heard_quiet` reads the stub's stream with
        // is what reads that silence; the connect enqueues only the watches
        // it holds, synchronously, and a fresh bridge holds none.
        assert!(heard_quiet(&mut server).await.is_empty(), "the connect wrote a frame of its own");
        assert_eq!(
            bridge.lock().generation,
            generation,
            "the connection was replaced before the burst",
        );

        // This test's burst, in the order the server's trace logged the
        // answers: the page connection's dictate subscribe first, then the
        // home, the board, and the seat a page showing one asks for. The
        // page's own order is a race - asks made before the dial answers go
        // out ahead of dictate - so the order pinned below is this test's
        // model, not the page's contract. The roles are the page's: the
        // `answering` flag declares a connection that can show and answer
        // the browser and terminal hand-offs a page would draw, and home
        // and the seat carry it while dictate and the board do not; `review`
        // is false throughout - this models the ordinary read, not the
        // review page's own.
        bridge.subscribe(json!("dictate"), false, false);
        bridge.subscribe(json!("home"), true, false);
        bridge.subscribe(json!("board"), false, false);
        bridge.subscribe(seat(), true, false);
        // **Collected to the last ask, not to a quiet gap.** The four asks
        // cross one FIFO channel, so hearing the seat's subscribe proves the
        // three before it are in the stub's log; a quiet window could
        // truncate the burst on a loaded machine.
        let mut heard = Vec::new();
        loop {
            let frame = server.next_heard().await;
            let last = frame["kind"] == json!("subscribe") && frame["what"] == seat();
            heard.push(frame);
            if last {
                break;
            }
        }
        let asked: Vec<Value> = heard
            .iter()
            .filter(|frame| frame["kind"] == json!("subscribe"))
            .map(|frame| frame["what"].clone())
            .collect();
        assert_eq!(
            asked,
            vec![json!("dictate"), json!("home"), json!("board"), seat()],
            "the fresh attach's asks, in order: {heard:?}",
        );
        for what in [json!("dictate"), json!("home"), json!("board"), seat()] {
            assert_eq!(reads_of(&heard, &what), 1, "the fresh attach's asks for {what}: {heard:?}");
        }

        // The test pushes one snapshot per answered subject, in the trace's
        // order; the page hears three subjects' first answers, the board
        // last and once. The seat's ask is pinned, not answered.
        for subject in [json!("dictate"), json!("home"), json!("board")] {
            let mut frame = json!({ "kind": "snapshot", "subject": subject });
            frame["data"] = json!({});
            server.say.send(frame).expect("the stub feeds");
        }
        let mut seen = Vec::new();
        while seen.len() < 3 {
            if let ClientEvent::Inbound(message) = event(&mut rx, is_inbound()).await {
                seen.push(message["subject"].clone());
            }
        }
        assert_eq!(
            seen,
            vec![json!("dictate"), json!("home"), json!("board")],
            "the three first answers are three subjects, not the board three times",
        );
        // **Nothing the bridge already emitted waits behind the three.** Its
        // forward is synchronous per frame, so a duplicate from that path is
        // queued here now; the Framed records behind the snapshots are
        // skipped.
        while let Ok(tagged) = rx.try_recv() {
            if let ClientEvent::Inbound(message) = tagged.event {
                panic!("an answer waited behind the three first answers: {message}");
            }
        }
        // **An answer still crossing the socket's own task** is not queued
        // yet: the next 200 ms must carry no inbound frame either. A
        // duplicate forwarded behind the burst is the class this pin exists
        // for, and a read that stopped at the three it just counted would
        // pass over it.
        match tokio::time::timeout(Duration::from_millis(200), async {
            loop {
                match rx.recv().await {
                    Some(Emitted { event: ClientEvent::Inbound(message), .. }) => {
                        return Some(message);
                    }
                    Some(_) => {}
                    None => return None,
                }
            }
        })
        .await
        {
            Err(_) => {}
            Ok(Some(message)) => {
                panic!("a fourth answer followed the three first answers: {message}")
            }
            Ok(None) => panic!("the bridge stopped feeding before the quiet window"),
        }
        // **An answer bought no ask, fenced by order rather than by time.**
        // The unsubscribe crosses the same FIFO the asks do, so when the stub
        // hears it, every frame this half wrote before it - an ask a snapshot
        // bought included - is already in the stub's log; a whole read a
        // replacement or a gap refresh sent behind the three cannot slip
        // past a loaded machine's quiet window.
        bridge.unsubscribe(&json!("dictate"));
        let mut tail = Vec::new();
        loop {
            let frame = server.next_heard().await;
            let marker = frame["kind"] == json!("unsubscribe");
            tail.push(frame);
            if marker {
                break;
            }
        }
        let after = heard_quiet(&mut server).await;
        // **A redial, not an ask, when these frames are another connection's.**
        // The generation is read before the fence's own assertions, so a
        // replaced connection fails by name rather than as the defect under
        // guard; the second read after them catches one replaced mid-fence.
        assert_eq!(
            bridge.lock().generation,
            generation,
            "the connection was replaced during the test",
        );
        assert!(
            tail.iter().all(|frame| frame["kind"] != json!("subscribe")),
            "an answer bought another ask: {tail:?}",
        );
        assert!(after.is_empty(), "an ask followed the marker: {after:?}");
        assert_eq!(
            bridge.lock().generation,
            generation,
            "the connection was replaced after the marker",
        );
    }

    /// **A seat is spent by a re-attach like every other watch.** The
    /// duplicate-read fix must not be keyed on string subjects: a seat watch
    /// the replaced page left is the same reader nobody gives back, and its
    /// record would be re-asked beside the new page's own mount. So the watch
    /// and its record go with the connect, and the new page's subscribe is
    /// the attach's one read.
    #[tokio::test]
    async fn a_page_reattach_spends_the_old_pages_seat_watch() {
        let (bridge, _rx) = bridge();
        let mut server = stub().await;
        let _first = bridge.connect(server.url.clone());
        connected(&bridge).await;
        bridge.subscribe(seat(), true, false);
        let heard = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&heard, &seat()),
            1,
            "precondition: the old page's seat read: {heard:?}"
        );
        let key = records::subject_key(&seat());
        assert!(bridge.lock().held.contains_key(&key), "precondition: the seat is held");
        // The record the old page folded, which the spend must take with the
        // watch: a stale copy could otherwise be handed to the new page as
        // its catch-up.
        let ask =
            oldest_ask(&bridge.lock().asks, &key).expect("the subscribe's ask is in the ledger");
        let mut reply = snapshot(json!({ "header": {} }));
        reply["ask"] = json!(ask);
        server.say.send(reply).expect("the stub feeds");
        for _ in 0..100 {
            if bridge.lock().records.read(&key).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(bridge.lock().records.read(&key).is_some(), "precondition: the record is held");

        let _second = bridge.connect(server.url.clone());
        connected(&bridge).await;
        assert!(
            !bridge.lock().held.contains_key(&key),
            "the replaced page's seat watch was not spent",
        );
        assert!(
            bridge.lock().records.read(&key).is_none(),
            "the replaced page's seat record survived the connect",
        );

        bridge.subscribe(seat(), true, false);
        let heard = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&heard, &seat()),
            1,
            "one re-attach, one seat read: the new page's own mount",
        );
    }

    /// **Only the live connection's id is accepted.** An ask stamped with a
    /// connection that a later `client_connect` replaced belongs to the page
    /// instance that is gone; counting it would raise a reader nobody gives
    /// back, and the subject would be re-asked for the connection's life.
    #[tokio::test]
    async fn only_the_live_connection_id_is_accepted() {
        let (bridge, _rx) = bridge();
        assert!(!bridge.accepts(0), "a bridge with no socket accepts no id");
        let server = stub().await;
        let first = bridge.connect(server.url.clone());
        connected(&bridge).await;
        assert!(bridge.accepts(first), "the live connection's asks are counted");
        let second = bridge.connect(server.url.clone());
        connected(&bridge).await;
        assert_ne!(first, second, "precondition: the connect replaced the socket");
        assert!(!bridge.accepts(first), "a replaced connection's ask is dropped");
        assert!(bridge.accepts(second), "and the live one's is counted");
    }

    /// **The gate and the mutation are one step, on every stamped door.** A
    /// check followed by a separate write is a window: a stale ask can pass
    /// the check, a `client_connect` can replace the socket and spend the
    /// watches, and the ask then lands on the new connection - a second whole
    /// read plus a reader the new page never gives back. So each door drops
    /// the stale ask under the same lock it would have applied it under, and
    /// an ask that names no live instance (`0`, a stale id) crosses no wire
    /// and moves no watch while a socket is live.
    #[tokio::test]
    async fn only_the_live_connections_ask_is_taken_at_the_door() {
        let mut server = stub().await;
        let (bridge, _rx) = bridge();
        let live = bridge.connect(server.url.clone());
        connected(&bridge).await;
        let stale = live.wrapping_add(999);

        // Dropped: a stale id and the placeholder zero, on all four doors.
        assert!(!bridge.subscribe_if(stale, json!("home"), true, false));
        assert!(!bridge.relist_if(0, json!("home"), true, false));
        assert!(!bridge.unsubscribe_if(stale, &json!("home")));
        assert!(!bridge.release_if(0, &json!("home")));
        assert!(bridge.lock().held.is_empty(), "a dropped ask touched the watches");
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &json!("home")), 0, "a dropped ask crossed the wire");

        // Taken: the live id's ask, on the same doors.
        assert!(bridge.subscribe_if(live, json!("home"), true, false));
        assert_eq!(bridge.lock().held.get("home").map(|watch| watch.readers), Some(1));
        assert!(bridge.relist_if(live, json!("home"), true, false));
        assert_eq!(
            bridge.lock().held.get("home").map(|watch| watch.readers),
            Some(1),
            "a relist adds no reader",
        );

        // **A held watch survives the stale doors untouched.** The stale
        // asks above ran against an empty map; these run against a live
        // watch and pin that a stale unsubscribe or release moves neither
        // the reader count, nor the record, nor the wire.
        assert!(bridge.subscribe_if(live, json!("home"), true, false));
        bridge.lock().records.snapshot(&json!("home"), json!({ "fleet": [] }));
        assert!(bridge.lock().records.read("home").is_some(), "precondition: a record is held");
        assert!(!bridge.unsubscribe_if(stale, &json!("home")));
        assert!(!bridge.release_if(stale, &json!("home")));
        assert_eq!(
            bridge.lock().held.get("home").map(|watch| watch.readers),
            Some(2),
            "a stale door moved the reader count",
        );
        assert!(bridge.lock().records.read("home").is_some(), "a stale release took the record");
        let heard = heard_quiet(&mut server).await;
        assert_eq!(
            reads_of(&heard, &json!("home")),
            3,
            "the two live subscribes and the relist's frame crossed, nothing stale: {heard:?}",
        );

        // **The declaration and refresh doors carry the stamp too.** A stale
        // instance crosses neither wire nor watch; a pre-dial ask (`None`)
        // is taken as stated and lands, and the live id's asks land.
        assert!(!bridge.declare_if(Some(stale), json!("home"), true));
        assert!(
            bridge.lock().held.get("home").is_some_and(|watch| !watch.review),
            "a stale declare flipped the declaration",
        );
        assert!(bridge.declare_if(Some(live), json!("home"), true));
        assert!(
            bridge.lock().held.get("home").is_some_and(|watch| watch.review),
            "the live declare did not land",
        );
        assert!(bridge.declare_if(Some(live), json!("home"), false));
        assert!(
            bridge.lock().held.get("home").is_some_and(|watch| !watch.review),
            "the live clear did not land",
        );
        assert!(
            bridge.declare_if(None, json!("home"), true),
            "a pre-dial declare is taken as stated",
        );
        assert!(
            bridge.lock().held.get("home").is_some_and(|watch| watch.review),
            "a pre-dial declare did not land",
        );
        assert_eq!(
            bridge.refresh_if(Some(stale), &json!("home"), None),
            RefreshOutcome::StaleInstance,
            "a stale instance's refresh is named stale",
        );
        let heard = heard_quiet(&mut server).await;
        assert!(heard.is_empty(), "a stale declare or refresh crossed the wire: {heard:?}");
        assert_eq!(
            bridge.refresh_if(Some(live), &json!("home"), None),
            RefreshOutcome::Sent,
            "the live instance's refresh is sent",
        );
        let heard = heard_quiet(&mut server).await;
        assert!(!heard.is_empty(), "the live refresh crossed nothing");
        assert_eq!(
            bridge.refresh_if(None, &json!("home"), None),
            RefreshOutcome::Sent,
            "a pre-dial refresh is taken",
        );
        let heard = heard_quiet(&mut server).await;
        assert!(!heard.is_empty(), "a pre-dial refresh crossed nothing: {heard:?}");

        // The live instance's calls do what the stale ones could not.
        assert!(bridge.unsubscribe_if(live, &json!("home")));
        assert_eq!(bridge.lock().held.get("home").map(|watch| watch.readers), Some(1));
        assert!(
            bridge.release_if(live, &json!("home")),
            "a release is always taken when its instance is live",
        );
        assert!(!bridge.lock().held.contains_key("home"), "the release kept the watch");
        assert!(bridge.lock().records.read("home").is_none(), "the release kept the record");
    }

    /// **The command door is where the page's instance reaches the gate.** A
    /// one-sided rename across the invoke boundary, a command missing from
    /// `generate_handler!`, or a revert to the ungated bridge call is silent
    /// in every other test: those drive the bridge directly. This sends the
    /// real invoke the page sends - through the webview's own message
    /// handler, over the registered command - with a live socket on the
    /// bridge: a stale instance leaves no watch, and the live one's ask is
    /// counted and crosses once.
    #[tokio::test]
    async fn the_command_door_carries_the_instance_into_the_gate() {
        use tauri::test::{MockRuntime, mock_builder, mock_context, noop_assets};

        let mut server = stub().await;
        let (bridge, _rx) = bridge();
        let live = bridge.connect(server.url.clone());
        connected(&bridge).await;
        let app = mock_builder()
            .manage(Arc::clone(&bridge))
            .invoke_handler(tauri::generate_handler![crate::commands::client_subscribe])
            .build(mock_context(noop_assets()))
            .expect("a mock app builds");
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
            .build()
            .expect("a mock window builds")
            .as_ref()
            .clone();

        let subscribe = |instance: u64| {
            let responder: Box<tauri::ipc::OwnedInvokeResponder<MockRuntime>> =
                Box::new(|_webview, _cmd, _response, _callback, _error| {});
            webview.clone().on_message(
                tauri::webview::InvokeRequest {
                    cmd: "client_subscribe".into(),
                    callback: tauri::ipc::CallbackFn(0),
                    error: tauri::ipc::CallbackFn(1),
                    url: "tauri://localhost".parse().expect("a local url"),
                    body: tauri::ipc::InvokeBody::Json(json!({
                        "what": "home",
                        "answering": true,
                        "review": false,
                        "instance": instance,
                    })),
                    headers: tauri::http::HeaderMap::default(),
                    invoke_key: tauri::test::INVOKE_KEY.to_string(),
                },
                responder,
            );
        };

        subscribe(0);
        assert!(bridge.lock().held.is_empty(), "a stale subscribe through the door added a watch");
        subscribe(live);
        assert_eq!(
            bridge.lock().held.get("home").map(|watch| watch.readers),
            Some(1),
            "the live instance's ask through the door was not counted",
        );
        let heard = heard_quiet(&mut server).await;
        assert_eq!(reads_of(&heard, &json!("home")), 1, "the live ask crossed once: {heard:?}");
    }

    /// **The refresh command answers the page with the outcome's bool**:
    /// true only when the ask went on the wire, false for a stale instance
    /// or an unkeyable subject.
    #[tokio::test]
    async fn the_client_refresh_command_answers_the_page_bool() {
        use tauri::test::{MockRuntime, mock_builder, mock_context, noop_assets};

        let server = stub().await;
        let (bridge, _rx) = bridge();
        let live = bridge.connect(server.url.clone());
        connected(&bridge).await;
        let app = mock_builder()
            .manage(Arc::clone(&bridge))
            .invoke_handler(tauri::generate_handler![crate::commands::client_refresh])
            .build(mock_context(noop_assets()))
            .expect("a mock app builds");
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
            .build()
            .expect("a mock window builds")
            .as_ref()
            .clone();

        let refresh = |what: Value, instance: u64| -> Value {
            let answered = Arc::new(Mutex::new(None));
            let captured = Arc::clone(&answered);
            let responder: Box<tauri::ipc::OwnedInvokeResponder<MockRuntime>> =
                Box::new(move |_webview, _cmd, response, _callback, _error| {
                    *captured.lock().unwrap_or_else(PoisonError::into_inner) = Some(response);
                });
            webview.clone().on_message(
                tauri::webview::InvokeRequest {
                    cmd: "client_refresh".into(),
                    callback: tauri::ipc::CallbackFn(0),
                    error: tauri::ipc::CallbackFn(1),
                    url: "tauri://localhost".parse().expect("a local url"),
                    body: tauri::ipc::InvokeBody::Json(json!({
                        "what": what,
                        "review": null,
                        "instance": instance,
                    })),
                    headers: tauri::http::HeaderMap::default(),
                    invoke_key: tauri::test::INVOKE_KEY.to_string(),
                },
                responder,
            );
            let response = answered.lock().unwrap_or_else(PoisonError::into_inner).take();
            match response {
                Some(tauri::ipc::InvokeResponse::Ok(tauri::ipc::InvokeResponseBody::Json(
                    payload,
                ))) => serde_json::from_str(&payload).expect("the command answered json"),
                other => panic!("expected a json answer, got {other:?}"),
            }
        };

        let _held = crate::log_capture::capture();
        assert_eq!(refresh(json!("home"), live), json!(true), "a sent refresh answers true");
        assert_eq!(
            refresh(json!("home"), live.wrapping_add(1)),
            json!(false),
            "a stale instance answers false",
        );
        assert_eq!(refresh(json!(""), live), json!(false), "an unkeyable subject answers false");
    }
}
