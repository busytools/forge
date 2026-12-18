//! The client's socket: the desktop's own connection to a running forge.
//!
//! **The connection lives in this process, not in the webview.** A parked
//! page - the display off, the screen locked, a window never shown - stops
//! consuming its WebSocket, and every ask it has not read dies with it (the
//! 2026-10-10 catch: 12 asks timed out at the 200s bound while both the
//! host and the drivers were healthy). So the socket moves here, where
//! nothing parks, and the webview becomes a reader of what this half holds.
//!
//! It is a port of the web client's `socket.ts` for the desktop, and the
//! semantics are the TS tests': a reconnect declares every held subject
//! again with the role flags it carried - **except a seat, which is the
//! page's own to re-open** and re-attaches on its next click - a refusal is
//! attributed to the ask its error names (the subscribe it refuses, or the
//! raw ask an undecodable frame carried), or, for a `client_message` error
//! that names none, to the oldest written subscribe still waiting, and a
//! drop fails whatever a command was holding. The web client at
//! forge.example.com has no Tauri process behind it and keeps `socket.ts`;
//! only the desktop selects this half.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use crate::records::subject_key;
use forge_primitives::SessionSlot;
use forge_primitives::wire::COMPRESSED_JSON_TAG;
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::{HeaderValue, Uri};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

/// The first reconnect wait; it doubles up to the ceiling and resets on an
/// open, exactly as `socket.ts`'s `retryDelay` does.
const RETRY_MS: u64 = 50;
const MAX_RETRY_MS: u64 = 2000;

/// How long the link may carry no bytes before this half asks it a question.
const LIVENESS_EVERY: Duration = Duration::from_secs(15);

/// How often bytes in flight are reported to the page.
///
/// **Under the page's five-second read bound** (`client/src/read-bound.ts`),
/// so a frame crossing stays visible to it while the bytes move; the beat's
/// fifteen seconds is far too coarse to tell a crossing from a dead link.
const PROGRESS_EVERY: Duration = Duration::from_secs(2);

/// How long a probe may go unanswered by a BYTE before the link is called
/// dead.
///
/// **A half-open socket gives no other evidence**: the peer's close never
/// arrives, writes buffer, and the status stays `open` for ever while the
/// page draws pre-drop records. Any inbound byte answers a probe, so this
/// only expires on a link that carries nothing in either direction - and
/// closing here runs the existing drop path, retry included.
///
/// **Bytes, not messages.** tungstenite hands a frame over only once it is
/// complete, and the server may spend its whole write bound (60 s,
/// `crates/forge-server/src/transport.rs`) on one; a message-level deadline
/// would call a live peer dead mid-frame, redial, and re-ask the same record -
/// a permanent reconnect loop on exactly the poor link this is for.
const LIVENESS_DEAD: Duration = Duration::from_secs(10);

/// The bound one dial is given. A peer that accepts TCP and never completes
/// the handshake would otherwise strand the retry loop on a dial that never
/// returns.
const DIAL_BOUND: Duration = Duration::from_secs(10);

/// The bound one write is given.
///
/// **The same bound the server keeps for its own writes**
/// (`WRITE_BOUND` in `crates/forge-server/src/transport.rs`): the server may
/// spend that long on a single frame, so this half must not call a peer dead
/// sooner. A write is awaited inside the one task that also reads frames,
/// runs the liveness beat and answers the page's dispatches, so a peer that
/// stops reading holds the whole link open with it - the page keeps painting
/// and every send says `sending`, with nothing to reconnect.
const WRITE_BOUND: Duration = Duration::from_secs(60);

/// The scheduling slack a caller's crossing wait carries over the write's own
/// bound.
///
/// **The write's failure must answer before the caller gives up**, or the
/// caller can refuse a frame that is still flushing and poison a write that
/// would have succeeded. One second is far more than a task turnaround.
const WRITE_SLACK: Duration = Duration::from_secs(1);

/// The protocol that added `ping` and `pong`.
///
/// **An older server answers a probe with `client_message`**, and this half
/// books a `client_message` refusal on the oldest subscribe still waiting - so
/// a probe sent to a skewed server would mark a healthy subject refused. The
/// greeting says which server this is, so a pre-liveness one is never asked.
const LIVENESS_PROTOCOL: u64 = 20;

/// The bound one reply-carrying dispatch is given. The socket is loopback and
/// its server answers in milliseconds; a reply that outlives this is the
/// version-skew case an `error` frame answers without a reply id, or a wedge -
/// and a caller parked on it would never return. **A despawn is exempt**: its
/// server path removes a worktree and reaps a branch first, which can run for
/// minutes (#1922, #1113), so no finite bound is honest.
const REPLY_BOUND: Duration = Duration::from_secs(10);

/// The bound an attach gets: the server starts a host and its driver before
/// it answers, which a cold machine measured at about 14 seconds, so this
/// sits above that rather than above a socket round trip.
const ATTACH_BOUND: Duration = Duration::from_secs(30);

/// The dispatch error a bound produces: the command went, and no reply came
/// before the bound. Shared so a caller can tell it from a connection that is
/// down, which is not the same problem.
pub(crate) const NO_REPLY: &str = "the server did not answer the command";

/// The refusal for a frame the writer could not put on the wire: the socket
/// was open, the write did not land, and the connection is leaving so the
/// frame cannot land later. Shared between the writer's callers and a
/// dispatch whose crossing outlived its bound.
const FRAME_DID_NOT_GO: &str = "the socket is open but the frame did not go";

/// The reason a poisoned link gives: the write failed and the connection is
/// leaving, which is not the same as a socket that was never open.
const GONE_CLOSING: &str = "the connection is closing: a write did not complete";

/// The largest frame this side will read. A seat's whole conversation
/// snapshot crosses as ONE frame and the window it carries is frame-capped
/// (4,000 + 1,000), not byte-capped - measured snapshots reach 146.9 MB, so
/// tungstenite's 16 MiB frame default refused a real seat ("Message too
/// long: 17214131 > 16777216") and the socket died on every reconnect. A
/// bound rather than none, ~1.8x the measured maximum; capping the window
/// itself is #1637's work, not this half's.
const MAX_FRAME_BYTES: usize = 256 << 20;

/// The URL this half dials, with the compression capability declared.
///
/// **A query on the address is the declaration.** An older server ignores a
/// parameter it does not read, so the frames it sends stay the text this
/// half has always parsed, and a client that says nothing keeps receiving
/// exactly what it knew.
fn declaring_compression(url: &str) -> String {
    match url.split_once('?') {
        Some((head, query)) if !query.is_empty() => format!("{head}?{query}&deflate=1"),
        Some((head, _)) => format!("{head}?deflate=1"),
        None => format!("{url}?deflate=1"),
    }
}

/// One compressed frame's JSON body, inflated in place in the read loop.
///
/// **Synchronous on purpose**: the loop is the order this connection has
/// always had, and a decompression spawned beside it would let the frames
/// after it overtake it.
///
/// **Bounded by the frame bound the socket documents.** `max_message_size`
/// bounds the COMPRESSED bytes, and a gzip body can inflate far past them -
/// so the decoder stops one byte past `limit` and a body that reaches it is
/// refused by name rather than grown without bound.
fn inflate(bytes: &[u8], limit: usize) -> Result<String, String> {
    use std::io::Read as _;
    let mut text = String::new();
    flate2::read::GzDecoder::new(bytes)
        .take(u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1))
        .read_to_string(&mut text)
        .map_err(|why| format!("a compressed frame did not inflate: {why}"))?;
    if text.len() > limit {
        return Err(format!(
            "a compressed frame inflated past the {limit} byte bound this socket documents"
        ));
    }
    Ok(text)
}

/// The TCP stream under the socket, counting every byte the peer sends.
///
/// **The counter sits under TLS and the WebSocket both**, so a handshake
/// record, a frame header and the middle of a 3.5 MB payload are all the same
/// evidence: bytes are arriving. That is what liveness needs, because
/// tungstenite hands a message over only once the whole frame has arrived.
struct Counting {
    inner: tokio::net::TcpStream,
    seen: Arc<AtomicU64>,
}

impl AsyncRead for Counting {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let poll = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &poll {
            let got = buf.filled().len().saturating_sub(before);
            if got > 0 {
                self.seen.fetch_add(got as u64, Ordering::Relaxed);
            }
        }
        poll
    }
}

impl AsyncWrite for Counting {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

/// The origin the shell's own dial names: the webview the page is served from.
///
/// **The page in a shell never dials itself**, so this half is the only place
/// the server can learn the client is a shell rather than a native harness -
/// and the attach record it writes is what points a slow or stalled connection
/// at the right client-side log. The split is Tauri's own: Windows and Android
/// serve the webview over `http://tauri.localhost`, every other platform over
/// the custom `tauri://localhost`, and the server's gate allows both.
fn shell_origin() -> &'static str {
    if cfg!(any(windows, target_os = "android")) {
        "http://tauri.localhost"
    } else {
        "tauri://localhost"
    }
}

/// Dial `url`, wrapping the transport in the byte counter before tungstenite
/// sees it.
///
/// **This half dials rather than asking tungstenite to**, because the counter
/// has to sit under the TLS layer: the public connect helpers own the stream,
/// and the one thing liveness needs is a stream of its own.
async fn dial(
    url: &str,
    config: WebSocketConfig,
    seen: Arc<AtomicU64>,
) -> Result<(WebSocketStream<MaybeTlsStream<Counting>>, Option<std::net::SocketAddr>), String> {
    let uri: Uri = url.parse().map_err(|why| format!("{url} is not an address: {why}"))?;
    let secure = uri.scheme_str() == Some("wss");
    let host = uri.host().ok_or_else(|| format!("{url} names no host"))?;
    // An IPv6 literal arrives bracketed, and `connect` wants it bare.
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let port = uri.port_u16().unwrap_or(if secure { 443 } else { 80 });
    let tcp = tokio::net::TcpStream::connect((host, port)).await.map_err(|why| why.to_string())?;
    // **The address the line names.** A drop that cannot say which server it
    // was dialling is unattributable from the shell's own log, which is what
    // the 2026-12-10 drops cost (row 16dc664b). **A log-only lookup never
    // fails a dial**: `getpeername` on an established socket cannot fail in
    // practice, and this cut adds no new dial failure path for a field.
    let peer = tcp.peer_addr().ok();
    // **Nagle is left as the OS sets it, as the replaced dial did**: it passed
    // `disable_nagle: false`, so nothing about this socket's latency may move
    // with the dial's rewrite.
    let stream = Counting { inner: tcp, seen };
    let mut request = url.into_client_request().map_err(|why| why.to_string())?;
    // The shell's own origin rides the handshake, so the server's attach
    // record can tell a shell from a native client.
    request.headers_mut().insert("Origin", HeaderValue::from_static(shell_origin()));
    let connector = secure.then(|| Connector::Rustls(Arc::new(tls_config())));
    let (ws, _) =
        tokio_tungstenite::client_async_tls_with_config(request, stream, Some(config), connector)
            .await
            .map_err(|why| why.to_string())?;
    Ok((ws, peer))
}

/// The trust a `wss` dial carries: the OS roots, as tungstenite's own
/// `rustls-tls-native-roots` connect path uses.
fn tls_config() -> rustls::ClientConfig {
    let rustls_native_certs::CertificateResult { certs, errors, .. } =
        rustls_native_certs::load_native_certs();
    if !errors.is_empty() {
        tauri_plugin_log::log::debug!("native root certificate load errors: {errors:?}");
    }
    let mut roots = rustls::RootCertStore::empty();
    let (added, ignored) = roots.add_parsable_certificates(certs);
    if added == 0 {
        tauri_plugin_log::log::debug!(
            "no native root certificate parsed, so a wss dial has nothing to trust (ignored {ignored})"
        );
    }
    rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth()
}

/// Where the connection is, as the page's status line reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Connecting,
    Open,
    Closed,
}

/// Who asked for a wire read, carried beside the ask id from the frame that
/// was written through the socket task to the bridge's ask ledger.
///
/// **The page's own reads and the shell's own reads are the same kind of
/// frame on the wire**, each with an ask id minted for it (at issue, or at
/// the write for a reconnect re-ask); the origin is what tells the bridge
/// how to stamp the answer and whether the page's ordering layers need the
/// ask reported. `Range` names a `seat_range` ask, which no snapshot answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AskOrigin {
    /// The page's own subscribe, relist or refresh.
    Page,
    /// The shell's read answering a REPLACES frame, for the occupant it
    /// named (`None` for a `spawning` frame that names none).
    Replacement { occupant: Option<String> },
    /// The shell's own over-bound catch-up read.
    CatchUp,
    /// A `seat_range` repair ask.
    Range,
}

/// One thing the socket has to say to its owner.
#[derive(Clone, Debug)]
pub enum SocketEvent {
    /// The connection opened, dropped, or was closed by our own hand.
    Status(Status),
    /// One subscribe or `seat_range` frame was written, carrying an ask id
    /// minted for it. The bridge tells the page's ordering layers about the
    /// page's own asks and range repairs, and records an ask it did not issue
    /// at this write (a reconnect re-ask, or a subscribe made with no socket).
    Ask { key: String, ask: u64, origin: AskOrigin },
    /// A server frame, verbatim: the greeting, snapshots, updates, pages,
    /// browser state and errors alike. The receiver reads `kind`. `bytes` is
    /// the JSON length this side walked - a compressed frame reports its
    /// inflated length, not the smaller bytes it crossed as - and `parse_ms`
    /// is the JSON parse alone; inflation is outside it, so #2513's metric
    /// stays the parse wherever the frame came from.
    Message { value: Value, bytes: usize, parse_ms: f64 },
    /// A subscribe frame finished its write, with how long it waited in this
    /// half (the queue plus the write) - the page's perf log times the switch
    /// to it (#2513).
    Written { key: String, declared: bool, waited_ms: f64 },
    /// A subscribe the core refused, attributed to the ask its error echoed,
    /// or to the oldest written ask still waiting when a `client_message`
    /// error carried none. `ask` is the id the refused ask was written with.
    Refused { key: String, why: String, ask: u64 },
    /// A frame that could not be read as JSON. Reading goes on: a frame we
    /// cannot parse is not a reason to lose the ones after it.
    Malformed(String),
    /// **The liveness beat saw the link carry bytes since its last look.**
    ///
    /// An idle desktop link is kept alive by the server's WebSocket control
    /// pings, which are bytes on the wire that tungstenite hands over as a
    /// control frame and this half drops. The page's silence line counts
    /// what *it* hears, and no application frame crosses while the link is
    /// idle - so without this the page would call a perfectly healthy link
    /// quiet. It says the shell's own loop is reporting, which is the fact
    /// that line is about.
    Alive,
    /// **Bytes are moving on the link, reported on a cadence of its own.**
    ///
    /// `Alive` is the liveness beat's word and arrives once per fifteen
    /// seconds; the page's read bound is five, so a frame still crossing
    /// would leave the page no evidence inside its window, and a read
    /// waiting behind that frame would be presumed lost. This is the same
    /// byte-counter evidence the beat uses, reported while it moves.
    /// Withheld while the page is parked, exactly as `Alive` is: a stamp
    /// delivered on wake would lie about when the bytes crossed.
    Progress,
}

#[cfg(test)]
impl SocketEvent {
    fn kind(&self) -> &'static str {
        match self {
            Self::Status(_) => "status",
            Self::Ask { .. } => "ask",
            Self::Message { .. } => "message",
            Self::Written { .. } => "written",
            Self::Refused { .. } => "refused",
            Self::Malformed(_) => "malformed",
            Self::Alive => "alive",
            Self::Progress => "progress",
        }
    }
}

/// One subscription this side believes the server holds, in first-asked
/// order, with the declaration it was asked with and **how many open ones it
/// stands for**. The server counts subscriptions, so the count is carried
/// too: a reconnect re-asks it once per open one, and a single unsubscribe
/// decrements rather than dropping the entry a second caller still needs.
struct Held {
    key: String,
    what: Value,
    answering: bool,
    /// Whether the read this subscription was last asked with is the review
    /// page's own. Kept on the record rather than on the ask, so a reconnect
    /// re-asks the same kind of read the page wanted - a review open that
    /// dropped must not come back as an ordinary record that labels its base
    /// unverified.
    review: bool,
    /// Who asked for the held read last. A reconnect re-asks it with the
    /// same origin, so the bridge's ledger stamps the answer the same way it
    /// would have stamped the answer the drop took.
    origin: AskOrigin,
    count: usize,
}

impl Held {
    fn subscribe_frame(&self, ask: u64) -> Message {
        Message::Text(
            json!({
                "kind": "subscribe",
                "what": self.what,
                "answering": self.answering,
                "review": self.review,
                "ask": ask,
            })
            .to_string()
            .into(),
        )
    }
}

/// The held list as one place: a fresh subject appends, a repeat raises its
/// flags in place and adds to its count, an unsubscribe takes one off. Both
/// the connected loop and the disconnected wait fold through here, so their
/// bookkeeping cannot drift.
fn hold(
    held: &mut Vec<Held>,
    what: Value,
    answering: bool,
    review: bool,
    origin: AskOrigin,
) -> Option<String> {
    let key = subject_key(&what);
    if key.is_empty() {
        return None;
    }
    match held.iter_mut().find(|h| h.key == key) {
        Some(h) => {
            h.answering |= answering;
            // **The last ask says what the held read is.** A page that lets
            // its review read go must be able to take the declaration back;
            // a role only rises, this one follows the page holding the seat.
            h.review = review;
            h.origin = origin;
            h.count += 1;
        }
        None => held.push(Held { key: key.clone(), what, answering, review, origin, count: 1 }),
    }
    Some(key)
}

/// Ask again for a subject the page already holds, adding no reader: the
/// flags rise in place, and a subject this connection has not held yet (a
/// fresh socket the page re-attaches on) starts at one - the one the page's
/// own store is, not a second reader.
fn relist(
    held: &mut Vec<Held>,
    what: Value,
    answering: bool,
    review: bool,
    origin: AskOrigin,
) -> Option<String> {
    let key = subject_key(&what);
    if key.is_empty() {
        return None;
    }
    match held.iter_mut().find(|h| h.key == key) {
        Some(h) => {
            h.answering |= answering;
            h.review = review;
            h.origin = origin;
        }
        None => held.push(Held { key: key.clone(), what, answering, review, origin, count: 1 }),
    }
    Some(key)
}

/// Change one held entry's declaration in place: no frame, no reader, and a
/// subject this connection does not hold has nothing to declare.
fn declare(held: &mut [Held], what: &Value, review: bool) {
    let key = subject_key(what);
    if let Some(entry) = held.iter_mut().find(|h| h.key == key) {
        entry.review = review;
    }
}

/// One subscription given back: the count comes off, and the entry goes only
/// with the last one. **An outstanding ask stays on the books**: the server
/// answers it by id (a released sentence, a refusal, or a snapshot that raced
/// the cancel), and that answer is what takes it off.
fn unhold(held: &mut Vec<Held>, what: &Value) {
    let key = subject_key(what);
    let gone = match held.iter_mut().find(|h| h.key == key) {
        Some(h) => {
            h.count = h.count.saturating_sub(1);
            h.count == 0
        }
        None => true,
    };
    if gone {
        held.retain(|h| h.key != key);
    }
}

enum Outbound {
    Subscribe {
        what: Value,
        answering: bool,
        review: bool,
        origin: AskOrigin,
        /// The ask id minted for this frame. A subscribe held while the link
        /// is down never goes with it: the reconnect re-ask mints its own.
        ask: u64,
        /// When the page's command reached this half: the write's own wait is
        /// measured from here, so a subscribe queued behind a frame the loop
        /// is parsing is on the record (#2513).
        queued: tokio::time::Instant,
    },
    Unsubscribe {
        what: Value,
    },
    /// The seat the page has on screen, `None` when it shows none. A state
    /// assertion, re-sent by the page on every reconnect.
    Showing {
        seat: Option<Value>,
    },
    /// **This connection holds an enrolment's sealed blob.** The core checks
    /// the device id and purpose against its store; an accepted claim is what
    /// makes a rotated refresh token reach this connection and no other.
    VaultEnrolmentClaim {
        enrolment: String,
        purpose: String,
    },
    /// Give a subject back entirely: every subscription this connection
    /// holds for it, from the wire's own count rather than the page's
    /// readers - a relist raises that count without raising them.
    Release {
        what: Value,
    },
    /// Ask again for a subject this half already holds, **without adding a
    /// reader**: the page's half of a resume, where the record and the page's
    /// store both survived the drop and only the server's subscription went
    /// with the socket.
    Relist {
        what: Value,
        answering: bool,
        review: bool,
        origin: AskOrigin,
        ask: u64,
    },
    /// The held declaration only: nothing is sent, no reader is counted. A
    /// page that lets its review read go says so here, so the next reconnect
    /// re-asks an ordinary record.
    Declare {
        what: Value,
        review: bool,
    },
    More {
        conversation: Value,
        before: Option<String>,
        turns: u64,
    },
    /// One stretch of a seat's own stream: the epoch the numbers belong to,
    /// and the range asked for. Answered by a `seat_frames` frame or an
    /// `error` naming `seat_range`, so this half forwards and forgets.
    SeatRange {
        slot: Value,
        epoch: Option<String>,
        from: u64,
        to: u64,
        ask: u64,
    },
    CommitDiff {
        session: Value,
        sha: String,
    },
    /// One file's whole content at a revision, for the review page's
    /// between-hunk expansion: the path, and the scope's revision - absent
    /// for the seat's branch tip. The answer arrives as a plain server
    /// frame, so this half forwards and forgets.
    FileContent {
        session: Value,
        path: String,
        sha: Option<String>,
    },
    /// One document read: the seat whose tree the path resolves against,
    /// the path, and whether the hand-off flagged it reviewable. The answer
    /// arrives as a plain server frame, so this half forwards and forgets.
    DocumentRead {
        session: Value,
        path: String,
        reviewable: bool,
    },
    Dispatch {
        command: Value,
        reply: Option<u64>,
        sent: oneshot::Sender<Result<(), String>>,
        /// Answered when this frame's own write begins.
        ///
        /// **The caller's bound is the write's, never the queue's.** A frame
        /// can wait behind a slow write; timing it from the post would let
        /// the caller give up on a frame whose write has not started, refuse
        /// a prompt that can still be written, and leave the page to retry
        /// what the peer may then receive twice. Signalling the dequeue is
        /// what lets a queued caller wait without a deadline it cannot meet.
        started: Option<oneshot::Sender<()>>,
        replied: Option<oneshot::Sender<Result<Value, String>>>,
    },
    /// A reply its caller has stopped waiting for: the entry goes, so a late
    /// answer is reported as unmatched rather than swallowed.
    ForgetReply {
        id: u64,
    },
    /// An attach whose answer has stopped being waited for.
    ForgetAttach {
        id: u64,
    },
    /// Attach this connection to a seat's browser tab as a viewer. The
    /// server's answer rides a reply: a raise it refused must fail the
    /// surface rather than leave it dark.
    BrowserView {
        seat: Value,
        tab: Option<u16>,
        reply: Option<u64>,
        answered: Option<oneshot::Sender<Result<Value, String>>>,
    },
    /// Open the page a parked hand-off named: the same attach, addressed by
    /// the page's CDP target rather than a tab number that survives a host
    /// replacement in name only.
    BrowserViewPage {
        seat: Value,
        target: String,
        reply: Option<u64>,
        answered: Option<oneshot::Sender<Result<Value, String>>>,
    },
    /// Stop viewing the attached tab: the takeover lowered.
    BrowserDetach,
    /// One input event from the controlling viewer.
    BrowserInput {
        seq: u64,
        event: forge_primitives::browser::BrowserInputEvent,
    },
    /// Take the controller role, or give it back.
    BrowserControl {
        take: bool,
    },
    /// Move through the page's history: the takeover bar's arrows.
    BrowserNav {
        back: bool,
    },
    /// A page's file chooser, answered with the person's files.
    BrowserFileAnswer {
        id: u64,
        files: Value,
    },
    /// The controller's surface changed size: device pixels and the ratio
    /// they draw at.
    BrowserResize {
        width: u32,
        height: u32,
        scale: f64,
    },
    /// Attach this connection to a seat's terminal as a viewer. The server's
    /// answer rides a reply: a raise it refused must fail the surface rather
    /// than leave it dark.
    TerminalView {
        seat: Value,
        id: Option<u16>,
        /// The grid the page will draw on, sent with the attach.
        cols: Option<u16>,
        rows: Option<u16>,
        reply: Option<u64>,
        answered: Option<oneshot::Sender<Result<Value, String>>>,
    },
    /// Stop viewing the attached terminal: the surface lowered.
    TerminalDetach,
    /// The attached surface changed size, in columns and rows.
    TerminalResize {
        seat: Value,
        id: u16,
        cols: u16,
        rows: u16,
    },
    /// Stop or resume the byte stream.
    TerminalPause {
        paused: bool,
    },
    /// Take the person's control of the attached terminal, or give it back.
    TerminalControl {
        seat: Value,
        id: u16,
        take: bool,
    },
    /// One client input frame: the terminal id and the keystrokes, already at
    /// the wire's shape (the kind tag is prepended here).
    TerminalInput {
        id: u16,
        bytes: Vec<u8>,
    },
    /// One of the strip's asks - the profile's tab list - as the wire's own
    /// object with `reply_to` added. The answer is the reply body.
    StripAsk {
        body: Value,
        reply: Option<u64>,
        replied: Option<oneshot::Sender<Result<Value, String>>>,
    },
    Binary(Vec<u8>),
    /// One binary frame whose caller waits for the write.
    ///
    /// **The share upload's flow control.** The queue is unbounded, so a
    /// driver that only posted frames would hold a whole share in memory on
    /// a phone; waiting on each write paces the upload to the link.
    ///
    /// **`started` is the writer saying it has begun this frame**, exactly as
    /// [`Outbound::Dispatch`]'s is: the caller's write bound runs from here,
    /// not from the post, so a frame that waited in a busy queue is not
    /// charged another frame's time.
    BinaryAck {
        bytes: Vec<u8>,
        sent: oneshot::Sender<Result<(), String>>,
        started: Option<oneshot::Sender<()>>,
    },
    /// Probe the link now, rather than waiting out the quiet: the page's
    /// half of a return from the background, where the socket may have died
    /// while the page slept. Queued with everything else, so it goes out in
    /// order and its deadline is stamped only once the write answers.
    Ping,
    Close,
}

/// The transport's handle: what the app half calls, and where its events land.
#[derive(Clone)]
pub struct Socket {
    tx: mpsc::UnboundedSender<Outbound>,
    next_reply: Arc<AtomicU64>,
    /// The next ask id this connection mints, monotonic: every subscribe and
    /// `seat_range` frame written carries a fresh id from here, shared with
    /// the connection task that writes the frames. The bridge hands in one
    /// counter for its whole life, so a replaced socket's ids never reuse a
    /// live connection's.
    next_ask: Arc<AtomicU64>,
    reply_bound: Duration,
    /// How long one write may take before the link is called dead. The
    /// shipping figure is [`WRITE_BOUND`]; tests inject a short one.
    write_bound: Duration,
    /// How much longer a caller waits than the write it is waiting on, so the
    /// writer's own failure always answers first.
    crossing_slack: Duration,
    /// Set by the first write that cannot land, and by a dispatch whose
    /// crossing outlives the write bound. The connection loop reads it
    /// before every frame and leaves: **a frame still buffered in the sink
    /// must die with the socket**, or a retry the page was told about could
    /// flush the original and deliver the prompt twice.
    poisoned: Arc<AtomicBool>,
}

/// One browser attach this connection has sent, waiting for its answer.
///
/// **The send is split from the wait so the bridge can enqueue the frame
/// under the guard that claims its attach generation**: the wire order of
/// attaches and lowers then follows their generation order, so the server's
/// viewer ends on the newest local intent and a superseded answer needs no
/// compensating detach.
pub(crate) struct PendingAttach {
    tx: mpsc::UnboundedSender<Outbound>,
    id: u64,
    answered: oneshot::Receiver<Result<Value, String>>,
}

impl PendingAttach {
    /// Wait for the server's verdict on this attach, bounded by
    /// [`ATTACH_BOUND`] and saying so by name when the socket drops.
    pub(crate) async fn wait(self) -> Result<Value, String> {
        match tokio::time::timeout(ATTACH_BOUND, self.answered).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("the socket dropped before answering the attach".to_owned()),
            Err(_) => {
                let _ = self.tx.send(Outbound::ForgetAttach { id: self.id });
                Err("the server did not answer the attach".to_owned())
            }
        }
    }
}

impl Socket {
    /// Dial `url` and keep the connection up for as long as this handle
    /// lives, with a private ask counter starting at one. Every relayed frame,
    /// each packet of the page's sound and each terminal chunk lands on the
    /// given sinks, drawn or dropped by the viewer.
    ///
    /// **A test constructor**: production opens sockets through
    /// [`Socket::open_with_ask_counter`], sharing the bridge's counter so a
    /// replaced connection's asks never restart at one and alias a live
    /// connection's ids.
    #[cfg(test)]
    pub fn open_with_frames(
        url: String,
        events: mpsc::UnboundedSender<SocketEvent>,
        frames: FrameSink,
        audio: AudioSink,
        terminal: TerminalSink,
    ) -> Self {
        Self::open_with_ask_counter(
            url,
            events,
            frames,
            audio,
            terminal,
            Arc::new(AtomicU64::new(1)),
        )
    }

    /// Dial with an ask counter shared across sockets: the bridge mints one
    /// for its whole life, so a new connection's asks continue upward rather
    /// than restarting at one and aliasing a replaced connection's ids.
    pub fn open_with_ask_counter(
        url: String,
        events: mpsc::UnboundedSender<SocketEvent>,
        frames: FrameSink,
        audio: AudioSink,
        terminal: TerminalSink,
        next_ask: Arc<AtomicU64>,
    ) -> Self {
        Self::open_with_bounds(
            url,
            events,
            frames,
            audio,
            terminal,
            REPLY_BOUND,
            WRITE_BOUND,
            WRITE_SLACK,
            next_ask,
        )
    }

    /// The same, with the reply bound stated: tests inject a short one rather
    /// than wait the shipping bound out.
    #[cfg(test)]
    fn open_with_reply_bound(
        url: String,
        events: mpsc::UnboundedSender<SocketEvent>,
        frames: FrameSink,
        audio: AudioSink,
        terminal: TerminalSink,
        reply_bound: Duration,
    ) -> Self {
        Self::open_with_bounds(
            url,
            events,
            frames,
            audio,
            terminal,
            reply_bound,
            WRITE_BOUND,
            WRITE_SLACK,
            Arc::new(AtomicU64::new(1)),
        )
    }

    /// Every bound stated, which is what a test needs: minutes-long bounds
    /// would park the suite behind a stalled peer.
    fn open_with_bounds(
        url: String,
        events: mpsc::UnboundedSender<SocketEvent>,
        frames: FrameSink,
        audio: AudioSink,
        terminal: TerminalSink,
        reply_bound: Duration,
        write_bound: Duration,
        crossing_slack: Duration,
        next_ask: Arc<AtomicU64>,
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let next_reply = Arc::new(AtomicU64::new(1));
        let poisoned = Arc::new(AtomicBool::new(false));
        let socket = Self {
            tx: tx.clone(),
            next_reply: Arc::clone(&next_reply),
            next_ask: Arc::clone(&next_ask),
            reply_bound,
            write_bound,
            crossing_slack,
            poisoned: Arc::clone(&poisoned),
        };
        tokio::spawn(run(
            url,
            events,
            rx,
            frames,
            audio,
            terminal,
            poisoned,
            write_bound,
            next_ask,
        ));
        socket
    }

    /// Watch a subject, declaring whether this client can answer its prompts.
    /// The flag only ever rises while the connection lives, and what is
    /// stated here is what a reconnect re-asks with.
    pub fn subscribe(&self, what: Value, answering: bool, review: bool) {
        let _ = self.subscribe_with_origin(what, answering, review, AskOrigin::Page);
    }

    /// Watch a subject for one of the shell's own reads: the wire frame is
    /// the same subscribe, and the origin rides the ask so the bridge stamps
    /// the answer by the read that asked for it. Answers the ask id minted
    /// for the frame, so the bridge can record the ask at issue.
    pub fn subscribe_with_origin(
        &self,
        what: Value,
        answering: bool,
        review: bool,
        origin: AskOrigin,
    ) -> u64 {
        let ask = self.next_ask.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(Outbound::Subscribe {
            what,
            answering,
            review,
            origin,
            ask,
            queued: tokio::time::Instant::now(),
        });
        ask
    }

    /// Give one subscription back.
    pub fn unsubscribe(&self, what: Value) {
        let _ = self.tx.send(Outbound::Unsubscribe { what });
    }

    /// Give a subject back entirely: its held entry, and every subscription
    /// this connection holds for it. **The count is the wire's**, which a
    /// relist can raise above the page's reader count.
    pub fn release(&self, what: Value) {
        let _ = self.tx.send(Outbound::Release { what });
    }

    /// Say which seat the page has on screen; `None` for none.
    pub fn showing(&self, seat: Option<Value>) {
        let _ = self.tx.send(Outbound::Showing { seat });
    }

    /// Claim this connection as one holding an enrolment, so a rotation
    /// reaches it and no other.
    pub fn claim_vault_enrolment(&self, enrolment: String, purpose: String) {
        let _ = self.tx.send(Outbound::VaultEnrolmentClaim { enrolment, purpose });
    }

    /// Probe the link now: the page's half of a return from the background,
    /// where the socket may have died while the page slept.
    pub fn ping(&self) {
        let _ = self.tx.send(Outbound::Ping);
    }

    /// Ask again for a subject this half already holds, without counting a
    /// reader - the page's own store and this half's record are still here,
    /// and only the wire's subscription died with the socket.
    pub fn relist(&self, what: Value, answering: bool, review: bool) -> u64 {
        let ask = self.next_ask.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(Outbound::Relist {
            what,
            answering,
            review,
            origin: AskOrigin::Page,
            ask,
        });
        ask
    }

    /// Change a held subscription's declaration **without asking for
    /// anything**: no frame, no boundary - only what a reconnect re-asks with.
    pub fn declare(&self, what: Value, review: bool) {
        let _ = self.tx.send(Outbound::Declare { what, review });
    }

    /// Ask for more turns of a conversation.
    pub fn more(&self, conversation: Value, before: Option<String>, turns: u64) {
        let _ = self.tx.send(Outbound::More { conversation, before, turns });
    }

    /// Ask a seat for the frames its stream emitted between two numbers.
    pub fn seat_range(&self, slot: Value, epoch: Option<String>, from: u64, to: u64) {
        let ask = self.next_ask.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(Outbound::SeatRange { slot, epoch, from, to, ask });
    }

    /// One commit's own diff, answered by a `commit_diff` frame.
    pub fn commit_diff(&self, session: Value, sha: String) {
        let _ = self.tx.send(Outbound::CommitDiff { session, sha });
    }

    /// One file's whole content at a revision, answered by a `file_content`
    /// frame: the path, and the scope's revision - absent for the seat's
    /// branch tip.
    pub fn file_content(&self, session: Value, path: String, sha: Option<String>) {
        let _ = self.tx.send(Outbound::FileContent { session, path, sha });
    }

    /// One document read: the seat whose tree the path resolves against,
    /// the path, and whether the hand-off flagged it reviewable. Answered
    /// by a `document_read` frame or an `error` naming it - the answer
    /// carries the seat back, so a page holding two seats routes each
    /// answer to its own viewer.
    pub fn read_document(&self, session: Value, path: String, reviewable: bool) {
        let _ = self.tx.send(Outbound::DocumentRead { session, path, reviewable });
    }

    /// Send one command. With `reply` the call awaits the core's reply
    /// (`reply_to` is minted here, so correlation needs no caller
    /// bookkeeping); without it the call answers once the frame is on the
    /// wire. Err means the command was not sent, or was sent with no answer
    /// inside the bound: a caller cannot tell the two apart, and a retry may
    /// run a command that already executed.
    pub async fn dispatch(&self, command: Value, reply: bool) -> Result<Option<Value>, String> {
        let (sent, sent_rx) = oneshot::channel();
        let (started, started_rx) = oneshot::channel();
        if reply {
            let id = self.next_reply.fetch_add(1, Ordering::Relaxed);
            let bound = reply_bound_for(&command, self.reply_bound);
            let (tx, rx) = oneshot::channel();
            self.tx
                .send(Outbound::Dispatch {
                    command,
                    reply: Some(id),
                    sent,
                    started: Some(started),
                    replied: Some(tx),
                })
                .map_err(|_| self.gone())?;
            // **A reply command's bound covers its whole crossing, the queue
            // wait included.** Only the no-reply dispatch waits for `started`
            // with no deadline and bounds its own write alone; a reply answer
            // begins with the same wait inside this timeout, so a reply bound
            // spent on the queue is still spent on the queue.
            let answer = async {
                started_rx.await.map_err(|_| self.gone())?;
                sent_rx.await.map_err(|_| self.gone())??;
                rx.await.map_err(|_| "the socket dropped before answering".to_owned())?
            };
            let Some(bound) = bound else { return answer.await.map(Some) };
            if let Ok(received) = tokio::time::timeout(bound, answer).await {
                return received.map(Some);
            }
            let _ = self.tx.send(Outbound::ForgetReply { id });
            return Err(NO_REPLY.to_owned());
        }
        // **The crossing is the write's own answer, timed from the write's
        // start.** A frame that waited in the queue is not late: the caller
        // first waits for the writer to dequeue it, without a deadline, and
        // only then gives its write the writer's own bound - so a caller
        // timeout means the write itself exceeded that bound and the writer
        // has already failed and poisoned the link. `did not go` is then
        // true, because the connection leaves instead of flushing the frame
        // later.
        self.tx
            .send(Outbound::Dispatch {
                command,
                reply: None,
                sent,
                started: Some(started),
                replied: None,
            })
            .map_err(|_| self.gone())?;
        if started_rx.await.is_err() {
            return Err(self.gone());
        }
        let crossing_bound = self.write_bound.saturating_add(self.crossing_slack);
        match tokio::time::timeout(crossing_bound, sent_rx).await {
            Ok(Ok(Ok(()))) => Ok(None),
            Ok(Ok(Err(why))) => Err(why),
            Ok(Err(_)) => Err(self.gone()),
            Err(_) => {
                // **The write itself ran out its bound.** The writer is
                // failing it in the same instant; poisoning here is what
                // guarantees the connection leaves, so the buffered frame
                // cannot land after the refusal and run the prompt twice.
                self.poisoned.store(true, Ordering::Relaxed);
                Err(FRAME_DID_NOT_GO.to_owned())
            }
        }
    }

    /// Why this link cannot carry a frame or an answer, in its own terms.
    ///
    /// **A poisoned link is not a closed socket.** The writer failed a write
    /// and the connection is leaving; telling the page "the socket is closed"
    /// names a state the page never saw and a cause it cannot act on.
    fn gone(&self) -> String {
        if self.poisoned.load(Ordering::Relaxed) {
            GONE_CLOSING.to_owned()
        } else {
            "the socket is closed".to_owned()
        }
    }

    /// One dictation frame: a take's audio, best-effort.
    pub fn send_binary(&self, bytes: Vec<u8>) {
        let _ = self.tx.send(Outbound::Binary(bytes));
    }

    /// One binary frame the caller waits for, for an upload that paces
    /// itself on the link rather than queueing a whole file.
    ///
    /// **The wait is bounded like every other crossing, and timed from the
    /// write.** The queue wait is unbounded: a chunk queued behind a slow
    /// frame is not late, and charging the wait to the write's bound would
    /// refuse a chunk still inside its own bound and poison the link. Once
    /// the writer begins the frame, a stall holds the upload at the byte it
    /// last reported - the page sits at 0% with no answer to act on - so a
    /// write that outlives the writer's own bound answers the refusal instead
    /// of hanging, and poisons the link the writer is already failing.
    pub async fn send_binary_ack(&self, bytes: Vec<u8>) -> Result<(), String> {
        let (sent, mut sent_rx) = oneshot::channel();
        let (started, started_rx) = oneshot::channel();
        self.tx
            .send(Outbound::BinaryAck { bytes, sent, started: Some(started) })
            .map_err(|_| "the socket is closed".to_owned())?;
        // **A frame the offline queue answers was never started**, and its
        // refusal is the cause worth keeping: the link is not open and may be
        // redialling, which is not the same as a connection that is closing.
        // Await the start and the answer together so that refusal is not
        // discarded in favour of the link's generic state.
        let start = tokio::select! {
            started = started_rx => started,
            result = &mut sent_rx => {
                return result.map_err(|_| self.gone())?;
            }
        };
        if start.is_err() {
            // The entry left the queue without the writer starting it. An
            // answer it carried is the cause; a queue that died without one
            // is a link that left.
            return match sent_rx.await {
                Ok(result) => result,
                Err(_) => Err(self.gone()),
            };
        }
        let bound = self.write_bound.saturating_add(self.crossing_slack);
        match tokio::time::timeout(bound, sent_rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("the socket dropped before writing".to_owned()),
            Err(_) => {
                // **The write itself ran out the writer's bound**, so the
                // writer is failing it in the same instant. Poisoning here is
                // what guarantees the connection leaves, so a chunk buffered
                // in the sink cannot land after the refusal.
                self.poisoned.store(true, Ordering::Relaxed);
                Err(FRAME_DID_NOT_GO.to_owned())
            }
        }
    }

    /// Attach this connection to a seat's browser tab as a viewer, and wait
    /// for the server's answer: the profile and tab it actually attached, or
    /// the sentence the surface draws. **A raise that named no tab was
    /// resolved to the asking seat's own current one**, and this is the pair
    /// its Done lowers.
    pub async fn browser_view(&self, seat: Value, tab: Option<u16>) -> Result<Value, String> {
        self.begin_browser_view(seat, tab)?.wait().await
    }

    /// Send one browser attach now and hand back its wait.
    ///
    /// **Split from [`Socket::browser_view`] so the bridge can enqueue the
    /// frame under the guard that claims its generation**, keeping the wire
    /// order of attaches and lowers equal to their generation order.
    pub(crate) fn begin_browser_view(
        &self,
        seat: Value,
        tab: Option<u16>,
    ) -> Result<PendingAttach, String> {
        let id = self.next_reply.fetch_add(1, Ordering::Relaxed);
        let (answered, answer) = oneshot::channel();
        self.tx
            .send(Outbound::BrowserView { seat, tab, reply: Some(id), answered: Some(answered) })
            .map_err(|_| "the socket is closed".to_owned())?;
        Ok(PendingAttach { tx: self.tx.clone(), id, answered: answer })
    }

    /// Open the page a parked hand-off named, and wait for the same answer
    /// `browser_view` gives.
    pub async fn browser_view_page(&self, seat: Value, target: String) -> Result<Value, String> {
        self.begin_browser_view_page(seat, target)?.wait().await
    }

    /// Send one hand-off page attach now and hand back its wait, as
    /// [`Socket::begin_browser_view`] does for a tab attach.
    pub(crate) fn begin_browser_view_page(
        &self,
        seat: Value,
        target: String,
    ) -> Result<PendingAttach, String> {
        let id = self.next_reply.fetch_add(1, Ordering::Relaxed);
        let (answered, answer) = oneshot::channel();
        self.tx
            .send(Outbound::BrowserViewPage {
                seat,
                target,
                reply: Some(id),
                answered: Some(answered),
            })
            .map_err(|_| "the socket is closed".to_owned())?;
        Ok(PendingAttach { tx: self.tx.clone(), id, answered: answer })
    }

    /// Stop viewing the attached profile: the takeover lowered.
    pub fn browser_detach(&self) {
        let _ = self.tx.send(Outbound::BrowserDetach);
    }

    /// One input event from the controlling viewer.
    pub fn browser_input(&self, seq: u64, event: forge_primitives::browser::BrowserInputEvent) {
        let _ = self.tx.send(Outbound::BrowserInput { seq, event });
    }

    /// Take the controller role, or give it back.
    pub fn browser_control(&self, take: bool) {
        let _ = self.tx.send(Outbound::BrowserControl { take });
    }

    /// Move through the page's history.
    pub fn browser_nav(&self, back: bool) {
        let _ = self.tx.send(Outbound::BrowserNav { back });
    }

    /// Answer a page's file chooser: the files the person picked, base64.
    pub fn browser_file_answer(&self, id: u64, files: Value) {
        let _ = self.tx.send(Outbound::BrowserFileAnswer { id, files });
    }

    /// The controller's surface changed size: device pixels and the ratio.
    pub fn browser_resize(&self, width: u32, height: u32, scale: f64) {
        let _ = self.tx.send(Outbound::BrowserResize { width, height, scale });
    }

    /// Attach this connection to a seat's terminal, as a viewer. `cols` and
    /// `rows` are the grid the page will draw on, so the repaint is laid out
    /// for it.
    pub async fn terminal_view(
        &self,
        seat: Value,
        id: Option<u16>,
        cols: Option<u16>,
        rows: Option<u16>,
    ) -> Result<Value, String> {
        let reply = self.next_reply.fetch_add(1, Ordering::Relaxed);
        let (answered, answer) = oneshot::channel();
        self.tx
            .send(Outbound::TerminalView {
                seat,
                id,
                cols,
                rows,
                reply: Some(reply),
                answered: Some(answered),
            })
            .map_err(|_| "the socket is closed".to_owned())?;
        match tokio::time::timeout(ATTACH_BOUND, answer).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("the socket dropped before answering the attach".to_owned()),
            Err(_) => {
                let _ = self.tx.send(Outbound::ForgetAttach { id: reply });
                Err("the server did not answer the attach".to_owned())
            }
        }
    }

    /// Stop viewing the attached terminal: the surface lowered.
    pub fn terminal_detach(&self) {
        let _ = self.tx.send(Outbound::TerminalDetach);
    }

    /// The attached surface changed size, in columns and rows.
    pub fn terminal_resize(&self, seat: Value, id: u16, cols: u16, rows: u16) {
        let _ = self.tx.send(Outbound::TerminalResize { seat, id, cols, rows });
    }

    /// Stop or resume the byte stream.
    pub fn terminal_pause(&self, paused: bool) {
        let _ = self.tx.send(Outbound::TerminalPause { paused });
    }

    /// Take the person's control of the attached terminal, or give it back.
    pub fn terminal_control(&self, seat: Value, id: u16, take: bool) {
        let _ = self.tx.send(Outbound::TerminalControl { seat, id, take });
    }

    /// One client input frame: the keystrokes, as bytes.
    pub fn terminal_input(&self, id: u16, bytes: Vec<u8>) {
        let _ = self.tx.send(Outbound::TerminalInput { id, bytes });
    }

    /// The tabs of this seat's profile, as the strip's rows: the reply body
    /// holds the [`forge_primitives::browser::BrowserTabList`] under `tabs`.
    pub async fn browser_tabs(&self, seat: Value) -> Result<Value, String> {
        self.ask(json!({ "kind": "browser_tabs", "seat": seat })).await
    }

    /// One strip ask, answered through its reply: `{ok: false, why}` is the
    /// server's refusal and comes back as `Err`.
    async fn ask(&self, body: Value) -> Result<Value, String> {
        let id = self.next_reply.fetch_add(1, Ordering::Relaxed);
        let (replied, answer) = oneshot::channel();
        self.tx
            .send(Outbound::StripAsk { body, reply: Some(id), replied: Some(replied) })
            .map_err(|_| "the socket is closed".to_owned())?;
        match tokio::time::timeout(REPLY_BOUND, answer).await {
            Ok(Ok(Ok(body))) if body.get("ok").and_then(Value::as_bool) == Some(true) => Ok(body),
            Ok(Ok(Ok(body))) => Err(body
                .get("why")
                .and_then(Value::as_str)
                .unwrap_or("the server refused the ask")
                .to_owned()),
            Ok(Ok(Err(why))) => Err(why),
            Ok(Err(_)) => Err("the socket dropped before answering the ask".to_owned()),
            Err(_) => {
                let _ = self.tx.send(Outbound::ForgetReply { id });
                Err("the server did not answer the ask".to_owned())
            }
        }
    }

    /// End the connection for good: no retry follows.
    pub fn close(&self) {
        let _ = self.tx.send(Outbound::Close);
    }
}

/// The command's variant name, as the wire tags it: the one key of the
/// command object, or the string a unit variant crosses as.
fn variant_of(command: &Value) -> Option<&str> {
    match command {
        Value::String(name) => Some(name.as_str()),
        Value::Object(map) if map.len() == 1 => map.keys().next().map(String::as_str),
        _ => None,
    }
}

/// The bound this dispatch gets: the shipping bound, except a despawn, whose
/// removal can outlast it, and an upload's end, which flushes and links
/// every file of a share before it answers - a 200 MB share on a phone's
/// storage is seconds, and a timeout there makes a retry start over and write
/// the files again.
fn reply_bound_for(command: &Value, bound: Duration) -> Option<Duration> {
    match variant_of(command) {
        Some("despawn_thread") => None,
        Some("file_upload_end") => Some(Duration::from_secs(120)),
        _ => Some(bound),
    }
}

/// Apply one outbound message taken while there is NO connection. Only the
/// local bookkeeping can move: a subscribe or unsubscribe updates the held
/// list (the reconnect re-asks it), a dispatch is refused, and everything
/// else has nowhere to go and is dropped - which is what `socket.ts`'s own
/// `isOpen()` guards do. Answers `true` when the task should end.
fn apply_offline(next: Outbound, held: &mut Vec<Held>) -> bool {
    match next {
        Outbound::Close => true,
        Outbound::Subscribe { what, answering, review, origin, .. } => {
            // The key is NOT queued here: nothing is outstanding until the
            // frame really goes, which is the reconnect's own re-ask. Queuing
            // it here as well would push it twice, and the extra entry would
            // let one refusal pop the key belonging to the next ask.
            hold(held, what, answering, review, origin);
            false
        }
        // The entry is already held; only its declaration rises, and no
        // reader is counted - the reconnect then asks exactly what was held.
        Outbound::Relist { what, answering, review, origin, .. } => {
            relist(held, what, answering, review, origin);
            false
        }
        Outbound::Declare { what, review } => {
            declare(held, &what, review);
            false
        }
        Outbound::Unsubscribe { what } => {
            unhold(held, &what);
            false
        }
        // **A release while down is a local drop**: the reconnect asks for
        // nothing the page has given back, and there is no wire to give it
        // to here. The outstanding key stays: the server answers in order,
        // and its refusal must land on the ask that earned it.
        Outbound::Release { what } => {
            let key = subject_key(&what);
            held.retain(|h| h.key != key);
            false
        }
        // An upload frame over a down socket fails by name rather than
        // waiting out a write that has nowhere to go.
        Outbound::Dispatch { sent, .. } | Outbound::BinaryAck { sent, .. } => {
            let _ = sent.send(Err("the socket is not open".to_owned()));
            false
        }
        // A raise over a down socket fails by name rather than waiting out
        // its bound: no answer is coming. So does a strip ask.
        Outbound::BrowserView { answered: Some(answered), .. }
        | Outbound::BrowserViewPage { answered: Some(answered), .. }
        | Outbound::TerminalView { answered: Some(answered), .. } => {
            let _ = answered.send(Err("the socket is not open".to_owned()));
            false
        }
        Outbound::StripAsk { replied: Some(replied), .. } => {
            let _ = replied.send(Err("the socket is not open".to_owned()));
            false
        }
        // The page re-sends its showing on the reconnect, so a frame taken
        // while down is dropped rather than queued; the rest below has
        // nowhere to go either.
        Outbound::Showing { .. }
        | Outbound::VaultEnrolmentClaim { .. }
        | Outbound::More { .. }
        | Outbound::CommitDiff { .. }
        | Outbound::FileContent { .. }
        | Outbound::SeatRange { .. }
        | Outbound::DocumentRead { .. }
        | Outbound::ForgetReply { .. }
        | Outbound::ForgetAttach { .. }
        | Outbound::BrowserView { .. }
        | Outbound::BrowserViewPage { .. }
        | Outbound::BrowserDetach
        | Outbound::BrowserInput { .. }
        | Outbound::BrowserControl { .. }
        | Outbound::BrowserNav { .. }
        | Outbound::BrowserFileAnswer { .. }
        | Outbound::BrowserResize { .. }
        | Outbound::TerminalView { .. }
        | Outbound::TerminalDetach
        | Outbound::TerminalResize { .. }
        | Outbound::TerminalPause { .. }
        | Outbound::TerminalControl { .. }
        | Outbound::TerminalInput { .. }
        | Outbound::StripAsk { replied: None, .. }
        // Nothing to probe while there is no connection: the redial's own
        // open is what the page is waiting for.
        | Outbound::Ping
        | Outbound::Binary(_) => false,
    }
}

/// The frame sink a connection hands every relayed browser frame to: the
/// bytes are the host's own frame wire, already header-stripped of the
/// socket's kind tag.
pub type FrameSink = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// The audio sink a connection hands every packet of the viewed page's sound
/// to: the profile, sequence, rate and channels, then interleaved samples.
pub type AudioSink = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// The terminal sink a connection hands every terminal output chunk to: the
/// terminal id, its sequence and the shell's bytes, already stripped of the
/// socket's kind tag.
pub type TerminalSink = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// The connection's write half, with every frame bounded.
///
/// **One write held open is the whole link, held with it.** Every write in
/// the run loop is awaited inside the same task that reads frames, runs the
/// liveness beat, and answers the page's dispatches - so a peer that stops
/// reading would leave the page painting a dead link, every send on
/// `sending`, and nothing reconnecting. A failure poisons the connection and
/// the loop leaves at its next frame, so the drop path redials; the bound is
/// the server's own `WRITE_BOUND` figure.
struct BoundedWriter<S> {
    sink: S,
    /// Shared with the connection loop and every handle: the first write
    /// that cannot land closes the link for good, instead of a poisoned
    /// socket answering "on its way" while nothing moves.
    poisoned: Arc<AtomicBool>,
    /// How long one frame may take before the link is called dead.
    bound: Duration,
}

/// Why a write did not land, in the words its callers report.
#[derive(Debug)]
enum WriteFailed {
    /// The socket itself refused the frame.
    Failed(tokio_tungstenite::tungstenite::Error),
    /// The peer stopped reading, so the frame never left this half.
    Stalled,
    /// An earlier write failed; the connection is on its way out.
    Closed,
}

impl std::fmt::Display for WriteFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(why) => write!(f, "{why}"),
            Self::Stalled => f.write_str("the write did not complete"),
            Self::Closed => f.write_str("the connection is closing"),
        }
    }
}

impl<S> BoundedWriter<S>
where
    S: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    fn new(sink: S, poisoned: Arc<AtomicBool>, bound: Duration) -> Self {
        Self { sink, poisoned, bound }
    }

    /// One frame, fed and flushed within the writer's bound.
    ///
    /// **A failure closes the link.** tokio-tungstenite buffers a frame in
    /// `start_send` before the flush can fail, so a socket told "did not go"
    /// that kept running could still flush it - a retry would then deliver
    /// the same prompt twice. Marking the connection poisoned is what makes
    /// the refusal true: the loop drops the rest of its outbound queue and
    /// the redial carries the retry.
    async fn send(&mut self, frame: Message) -> Result<(), WriteFailed> {
        if self.poisoned.load(Ordering::Relaxed) {
            return Err(WriteFailed::Closed);
        }
        match tokio::time::timeout(self.bound, self.sink.send(frame)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(why)) => {
                write_failed_line(&why.to_string());
                self.poisoned.store(true, Ordering::Relaxed);
                Err(WriteFailed::Failed(why))
            }
            Err(_) => {
                write_stalled_line(self.bound);
                self.poisoned.store(true, Ordering::Relaxed);
                Err(WriteFailed::Stalled)
            }
        }
    }
}

/// **Info, not debug**: this module is not one of the default directives'
/// named targets, so a debug line here never reaches `forge.log` - and a link
/// that stopped taking writes is the one fact the page cannot show. The
/// event-name form is the client log's own (see `mic`).
fn write_stalled_line(bound: Duration) {
    tauri_plugin_log::log::info!(
        "no socket write completed in {}ms (event_name client_socket_write_stalled)",
        bound.as_millis(),
    );
}

/// A write the socket itself refused, said where the shipping log keeps it.
fn write_failed_line(why: &str) {
    tauri_plugin_log::log::info!(
        "a socket write failed (event_name client_socket_write_failed, {why})"
    );
}

/// A probe no byte answered: the link this half is about to leave.
///
/// **Info, not debug**, for the same reason the write lines are: a link
/// called dead is forge's own problem, and the shipping filter keeps only
/// Info for this module - the line a reader needs to see a drop as it
/// happens rather than from the page's silence.
///
/// **The line names the server and the seat.** A drop that names neither can
/// only be reconstructed from archives, which is what the 2026-12-10 drops
/// cost (row 16dc664b).
fn liveness_dead_line(waited: Duration, peer: Option<std::net::SocketAddr>, seat: Option<&str>) {
    let peer = peer.map_or_else(|| "<none>".to_owned(), |addr| addr.to_string());
    let seat = seat.unwrap_or("<none>");
    tauri_plugin_log::log::info!(
        "no byte answered a probe in {}ms (event_name client_socket_liveness_dead, peer {peer}, \
         seat {seat})",
        waited.as_millis(),
    );
}

/// The seat a `showing` names, as the dead line reads it, through the same
/// formatter the server's `slot` field uses: `Org/project/label`, or none for
/// a page showing no seat or a value that is not a slot.
fn shown_seat(seat: Option<&Value>) -> Option<String> {
    let slot: SessionSlot = serde_json::from_value(seat?.clone()).ok()?;
    Some(slot.display())
}

/// Why one arm's frame never went: the writer's refusal, or the link leaving
/// after a write that failed.
fn frame_refusal(poisoned: &AtomicBool) -> String {
    if poisoned.load(Ordering::Relaxed) {
        GONE_CLOSING.to_owned()
    } else {
        FRAME_DID_NOT_GO.to_owned()
    }
}

/// A fire-and-forget frame the writer could not carry, named at info.
///
/// **The frame is named where it failed.** Nothing retries these - the page
/// waits out its own timer, or an older page never asks again - so the line
/// is the only thing that says which frame never reached the server. The
/// writer's own line is the other half: it names the cause, once.
fn frame_not_sent_line(what: &str) {
    tauri_plugin_log::log::info!(
        "a frame did not go (event_name client_socket_frame_not_sent, what {what})"
    );
}

/// One subscribe written and not yet answered: its key and the write
/// sequence that orders it among the connection's outstanding asks.
///
/// **Wire order, not ask-id order.** An ask queued during the dial window
/// carries an id minted before the reconnect's re-ask loop runs, so it can be
/// written after the re-ask with a smaller id; an ask-less `client_message`
/// refusal belongs to the frame written first.
struct Awaiting {
    key: String,
    seq: u64,
}

/// Put one written subscribe on the awaiting map under the next wire sequence
/// number.
fn note_written(awaiting: &mut HashMap<u64, Awaiting>, seq: &mut u64, ask: u64, key: String) {
    *seq = seq.saturating_add(1);
    awaiting.insert(ask, Awaiting { key, seq: *seq });
}

/// What a connection leaves behind when it ends: the subscribes it was
/// waiting on are nobody's answer, and a seat is the page's own to re-open
/// on its next click.
///
/// **A record subject stays**, the project's board included: it is an object
/// on the wire like a seat, and the reconnect's own re-ask is what restores
/// it (`socket.ts` keeps the same set).
fn dropped(held: &mut Vec<Held>, awaiting: &mut HashMap<u64, Awaiting>) {
    awaiting.clear();
    held.retain(|h| h.what.get("session").is_none());
}

/// The owning task: connect, read, retry - for the life of the handle.
async fn run(
    url: String,
    events: mpsc::UnboundedSender<SocketEvent>,
    mut outbound: mpsc::UnboundedReceiver<Outbound>,
    frames: FrameSink,
    audio: AudioSink,
    terminal: TerminalSink,
    poisoned: Arc<AtomicBool>,
    write_bound: Duration,
    next_ask: Arc<AtomicU64>,
) {
    // Declared once, on the address: every dial and every retry after it
    // carries the capability this half can read back.
    let url = declaring_compression(&url);
    let mut held: Vec<Held> = Vec::new();
    // The seat the page last said it was drawing and the address the link is
    // dialled to, both named by the liveness-dead line: without them a drop
    // cannot be tied to a seat or a server from the shell's own log (row
    // 16dc664b). **The seat is per connection**: it is cleared when the
    // connection ends, because a page that leaves a seat while the link is
    // down cannot say so. The page's own state is what outlives the link; its
    // reconnect `showing` restores this copy.
    let mut shown: Option<String> = None;
    // No initial value: a dial assigns it before the connected loop can read
    // it, and an initial `None` would be dead on every path (a death needs a
    // successful dial first).
    let mut peer: Option<std::net::SocketAddr>;
    // The subscribes sent over the wire and not yet answered, by ask id:
    // what a snapshot or a refusal is attributed to. The map's key is the
    // id the frame carried, which the server echoes; the oldest entry is the
    // one written first, by `write_seq` rather than by ask id.
    let mut awaiting: HashMap<u64, Awaiting> = HashMap::new();
    let mut write_seq: u64 = 0;
    // **The cadence is `socket.ts`'s exactly**: the first dial goes at once,
    // a retry waits the current delay and only then doubles, and an open
    // resets it (its `scheduleRetry` schedules at the delay and doubles
    // after).
    let mut wait = RETRY_MS;
    let mut first = true;
    say(&events, SocketEvent::Status(Status::Connecting));

    loop {
        // **The disconnected wait.** Outbound messages are still taken, so a
        // subscribe made while the socket is down is held locally and the
        // reconnect re-asks it; a close ends the task.
        if !first {
            let deadline = tokio::time::Instant::now() + Duration::from_millis(wait);
            let stopped = loop {
                tokio::select! {
                    () = tokio::time::sleep_until(deadline) => break false,
                    next = outbound.recv() => {
                        let Some(next) = next else { return };
                        if apply_offline(next, &mut held) {
                            break true;
                        }
                    }
                }
            };
            if stopped {
                say(&events, SocketEvent::Status(Status::Closed));
                return;
            }
            wait = wait.saturating_mul(2).min(MAX_RETRY_MS);
        }
        first = false;

        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_FRAME_BYTES))
            .max_frame_size(Some(MAX_FRAME_BYTES));
        // **A dial the peer accepts and never finishes is abandoned at the
        // bound**, exactly as a refused one is: the retry loop is the answer
        // to both, and no status change is owed because the door already
        // says "connecting".
        // The bytes this connection has heard, counted under the socket by
        // `Counting`: liveness reads this, never the message stream.
        let seen = Arc::new(AtomicU64::new(0));
        let dial = tokio::time::timeout(DIAL_BOUND, dial(&url, config, Arc::clone(&seen)));
        let ws = match dial.await {
            Ok(Ok((ws, addr))) => {
                peer = addr;
                ws
            }
            Ok(Err(why)) => {
                // A dial that did not land says so, at DEBUG: the shipping
                // client's filter is Info, so this is read under a raised
                // level - which is what an unreachable server deserves while
                // the door already says "connecting". The reason is here so
                // that a failure the door cannot name (a scheme this half
                // cannot speak, a TLS refusal) is at least in the log.
                tauri_plugin_log::log::debug!("socket_dial_failed: {why}");
                continue;
            }
            Err(why) => {
                tauri_plugin_log::log::debug!("socket_dial_timed_out: {why}");
                continue;
            }
        };
        say(&events, SocketEvent::Status(Status::Open));
        wait = RETRY_MS;
        let (writer, mut reader) = ws.split();
        // A fresh link is not the one the last failure was about.
        poisoned.store(false, Ordering::Relaxed);
        // Every frame this connection sends is bounded; see `BoundedWriter`.
        let mut writer = BoundedWriter::new(writer, Arc::clone(&poisoned), write_bound);
        // **How many subscriptions the server holds for each subject on this
        // connection**, so an unsubscribe for a subject the new socket never
        // heard of is not sent and one the server holds twice is given back
        // twice. A set under-counts the second case: an escalated seat (the
        // review page first, then its session page) is two server
        // subscriptions, and a session end sends two unsubscribes.
        let mut live: HashMap<String, usize> = HashMap::new();
        // **The declaration is re-asked, once per OPEN subscription** - the
        // server counts, so a subject two callers hold is asked for twice -
        // with the flags it carried: this is how the role survives a drop.
        //
        // **A seat here was opened while the socket was DOWN.** The drop took
        // the seats the old connection carried out of this list, so a visited
        // seat is never re-asked by a resume; what is left is a seat the page
        // opened during the drop, whose first answer is still owed.
        'reask: for h in &held {
            for _ in 0..h.count {
                *live.entry(h.key.clone()).or_default() += 1;
                // Each frame's own wait, so the first one's send is not
                // reported again as every later frame's (#2513).
                let queued = tokio::time::Instant::now();
                let ask = next_ask.fetch_add(1, Ordering::Relaxed);
                if writer.send(h.subscribe_frame(ask)).await.is_err() {
                    // **A re-ask that cannot be written leaves the link.**
                    // The writer has poisoned it; the rest of the list is
                    // the next dial's to ask, not this dead socket's.
                    break 'reask;
                }
                // **One outstanding entry per frame sent, by its own ask id.**
                // The server answers per subscription, and one removal per
                // answer is what keeps this map the same size as the wire's.
                note_written(&mut awaiting, &mut write_seq, ask, h.key.clone());
                say(
                    &events,
                    SocketEvent::Ask { key: h.key.clone(), ask, origin: h.origin.clone() },
                );
                say(
                    &events,
                    SocketEvent::Written {
                        key: h.key.clone(),
                        declared: false,
                        waited_ms: queued.elapsed().as_secs_f64() * 1000.0,
                    },
                );
            }
        }
        if poisoned.load(Ordering::Relaxed) {
            dropped(&mut held, &mut awaiting);
            say(&events, SocketEvent::Status(Status::Connecting));
            continue;
        }
        let mut pending: HashMap<u64, oneshot::Sender<Result<Value, String>>> = HashMap::new();
        // Attaches waiting on their answer, kept apart from a dispatch's:
        // their reply body is a verdict on the attach, not a command's value.
        // The kind travels with the sender, because the two attach families
        // answer in different shapes.
        let mut attaches: HashMap<u64, AttachWaiter> = HashMap::new();
        let mut closing = false;
        // **The link's own clock, counted in bytes.** `bytes_at` is the
        // counter's reading at the last beat that saw progress, `heard_at`
        // when that was, and `probe` the deadline of the question that is
        // out. A slow frame keeps advancing the counter, so a live peer
        // mid-frame is never called dead.
        let mut bytes_at = seen.load(Ordering::Relaxed);
        let mut heard_at = tokio::time::Instant::now();
        let mut probe: Option<tokio::time::Instant> = None;
        // **In-flight bytes, reported on their own cadence.** The beat's
        // `bytes_at` is the liveness accounting; this pair is the page's
        // evidence, kept apart so neither bookkeeping disturbs the other.
        let mut progress_seen = seen.load(Ordering::Relaxed);
        let mut progress_at = tokio::time::Instant::now();
        // Until a greeting says otherwise, the server is assumed to speak the
        // probe (the greeting is the first frame, long before the first beat).
        let mut speaks_liveness = true;
        // **The page's ask is stricter**: it can land before the greeting is
        // read, so it waits for one.
        let mut greeted = false;
        loop {
            // **A write that could not land ends the connection.** Checked
            // before the select, because a busy outbound queue wins every
            // race below it: without this, a dictation take keeps feeding
            // frames, the beat never gets a turn, and a dead link draws on.
            if poisoned.load(Ordering::Relaxed) {
                break;
            }
            // The next moment the link owes something: the probe's deadline
            // when one is out, else the quiet that earns a probe.
            let due = probe.map_or(heard_at + LIVENESS_EVERY, |sent| sent + LIVENESS_DEAD);
            let progress_due = progress_at + PROGRESS_EVERY;
            tokio::select! {
                // **Reads first, always.** A pong can sit unread while this
                // half writes, and at the deadline the beat must not win that
                // race and reap a peer that already answered.
                biased;
                frame = reader.next() => match frame {
                    Some(Ok(Message::Text(text))) => {
                        let at = tokio::time::Instant::now();
                        let parsed = serde_json::from_str::<Value>(&text);
                        let parse_ms = at.elapsed().as_secs_f64() * 1000.0;
                        match parsed {
                            Ok(value) => {
                                // **Which server this is, before the first
                                // beat.** A pre-liveness server cannot answer
                                // a probe, and its refusal would land on a
                                // subscribe; the greeting is the answer.
                                if value.get("kind").and_then(Value::as_str) == Some("greeting") {
                                    greeted = true;
                                    if let Some(version) =
                                        value.get("version").and_then(Value::as_u64)
                                    {
                                        speaks_liveness = version >= LIVENESS_PROTOCOL;
                                    }
                                }
                                receive(
                                    &value,
                                    text.len(),
                                    parse_ms,
                                    &mut pending,
                                    &mut attaches,
                                    &mut awaiting,
                                    &events,
                                );
                            }
                            Err(why) => say(&events, SocketEvent::Malformed(why.to_string())),
                        }
                    }
                    // **A binary frame is the browser's or the microphone's,
                    // by its kind tag.** Kind 1 is one relayed browser frame:
                    // the sink draws it, and anything else on this stream is
                    // not this half's to read.
                    Some(Ok(Message::Binary(bytes))) => {
                        match bytes.first() {
                            Some(&COMPRESSED_JSON_TAG) => {
                                // **A frame over the server's threshold, for a
                                // client that declared it can inflate one.**
                                // Inflated here, in the read loop, so the
                                // frames after it are delivered after it.
                                match inflate(&bytes[1..], MAX_FRAME_BYTES) {
                                    Ok(text) => {
                                        // **The parse's own clock starts after
                                        // the inflate** (#2513): `parse_ms` is
                                        // the cost of the JSON walk, and the
                                        // big frames it exists to measure are
                                        // exactly the ones inflated here.
                                        let at = tokio::time::Instant::now();
                                        match serde_json::from_str::<Value>(&text) {
                                            Ok(value) => receive(
                                                &value,
                                                text.len(),
                                                at.elapsed().as_secs_f64() * 1000.0,
                                                &mut pending,
                                                &mut attaches,
                                                &mut awaiting,
                                                &events,
                                            ),
                                            Err(why) => say(
                                                &events,
                                                SocketEvent::Malformed(why.to_string()),
                                            ),
                                        }
                                    }
                                    Err(why) => say(&events, SocketEvent::Malformed(why)),
                                }
                            }
                            Some(&1) => frames(&bytes[1..]),
                            Some(&2) => audio(&bytes[1..]),
                            // **The terminal's own kind has its own sink.**
                            // Handing it to the browser sink made a terminal
                            // chunk a malformed browser frame, and the
                            // browser's header could adopt a bogus profile
                            // and tab from its bytes.
                            Some(&4) => terminal(&bytes[1..]),
                            // **A binary frame of another kind is said**, not
                            // dropped in silence: a short one has no kind at
                            // all, and both leave a reader guessing what went
                            // missing.
                            other => unreadable_binary(other.copied(), bytes.len()),
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(why)) => {
                        say(&events, SocketEvent::Malformed(why.to_string()));
                        break;
                    }
                    None => break,
                },
                next = outbound.recv() => {
                    let Some(next) = next else { return };
                    match next {
                        Outbound::Close => {
                            closing = true;
                            // A clean close, as the webview's own `ws.close()`
                            // sends: without the frame the peer reads the drop
                            // as a protocol error.
                            let _ = writer.send(Message::Close(None)).await;
                            break;
                        }
                        Outbound::Subscribe { what, answering, review, origin, ask, queued } => {
                            if let Some(key) = hold(&mut held, what, answering, review, origin)
                                && let Some(h) = held.iter().find(|h| h.key == key)
                                && writer.send(h.subscribe_frame(ask)).await.is_ok()
                            {
                                *live.entry(key.clone()).or_default() += 1;
                                note_written(&mut awaiting, &mut write_seq, ask, key.clone());
                                say(
                                    &events,
                                    SocketEvent::Ask {
                                        key: key.clone(),
                                        ask,
                                        origin: h.origin.clone(),
                                    },
                                );
                                say(
                                    &events,
                                    SocketEvent::Written {
                                        key: key.clone(),
                                        declared: false,
                                        waited_ms: queued.elapsed().as_secs_f64() * 1000.0,
                                    },
                                );
                            }
                        }
                        Outbound::Declare { what, review } => {
                            // Only the held record moves: nothing is asked
                            // for, and the reconnect's own re-ask carries it.
                            declare(&mut held, &what, review);
                        }
                        Outbound::Relist { what, answering, review, origin, ask } => {
                            // **One frame, and no reader added**: the entry is
                            // held from the visit that opened it, or starts at
                            // one on a fresh connection, and counting again
                            // would leave an unsubscribe one short.
                            let key = relist(&mut held, what, answering, review, origin);
                            if let Some(key) = key
                                && let Some(h) = held.iter().find(|h| h.key == key)
                            {
                                let queued = tokio::time::Instant::now();
                                if writer.send(h.subscribe_frame(ask)).await.is_ok() {
                                    *live.entry(key.clone()).or_default() += 1;
                                    note_written(&mut awaiting, &mut write_seq, ask, key.clone());
                                    say(
                                        &events,
                                        SocketEvent::Ask {
                                            key: key.clone(),
                                            ask,
                                            origin: h.origin.clone(),
                                        },
                                    );
                                    say(
                                        &events,
                                        SocketEvent::Written {
                                            key: key.clone(),
                                            declared: false,
                                            waited_ms: queued.elapsed().as_secs_f64() * 1000.0,
                                        },
                                    );
                                }
                            }
                        }
                        Outbound::Showing { seat } => {
                            shown = shown_seat(seat.as_ref());
                            if writer
                                .send(Message::Text(
                                    json!({ "kind": "showing", "seat": seat }).to_string().into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("showing");
                            }
                        }
                        Outbound::VaultEnrolmentClaim { enrolment, purpose } => {
                            if writer
                                .send(Message::Text(
                                    json!({
                                        "kind": "vault_enrolment_claim",
                                        "enrolment": enrolment,
                                        "purpose": purpose,
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("vault_enrolment_claim");
                            }
                        }
                        Outbound::Unsubscribe { what } => {
                            let key = subject_key(&what);
                            // **Only what this connection is holding is
                            // given back, one entry per call**: a drop took
                            // the server's entries with it, so a seat
                            // released after a resume - before its click
                            // re-attached it - has nothing to stop, and a
                            // seat the server holds twice needs both.
                            //
                            // **The wire goes before the books.** A send
                            // that fails leaves this connection, so a
                            // count given back locally for a frame that
                            // never went would be this half lying about a
                            // subscription the server still holds.
                            let sent = live.get(&key).copied().unwrap_or(0) == 0
                                || writer
                                    .send(Message::Text(
                                        json!({ "kind": "unsubscribe", "what": &what })
                                            .to_string()
                                            .into(),
                                    ))
                                    .await
                                    .is_ok();
                            // **The books follow the page either way.** A
                            // failed send means the link is leaving, and the
                            // next dial must not re-ask a subject this page
                            // gave back: `dropped()` keeps the string
                            // subjects for a resume, so an un-removed entry
                            // here is a subscription the person cancelled.
                            unhold(&mut held, &what);
                            if !sent {
                                continue;
                            }
                            match live.get_mut(&key) {
                                Some(count) if *count > 1 => *count -= 1,
                                Some(_) => {
                                    live.remove(&key);
                                }
                                None => {}
                            }
                        }
                        Outbound::Release { what } => {
                            // **Every entry this connection holds, from the
                            // wire's count**: a relist raises it above the
                            // page's readers, and looping those would leave a
                            // subscription and its work-watch hold standing.
                            // The awaiting key stays: the server answers in
                            // order, so its refusal is this ask's, not the
                            // next store's. **The wire goes first** (see
                            // Unsubscribe).
                            let key = subject_key(&what);
                            let on_wire = live.get(&key).copied().unwrap_or(0);
                            let mut sent = 0;
                            for _ in 0..on_wire {
                                if writer
                                    .send(Message::Text(
                                        json!({ "kind": "unsubscribe", "what": &what })
                                            .to_string()
                                            .into(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                                sent += 1;
                            }
                            if sent < on_wire {
                                // The link is leaving with the frames it
                                // could not write; the books go with it.
                                continue;
                            }
                            live.remove(&key);
                            held.retain(|h| h.key != key);
                        }
                        Outbound::More { conversation, before, turns } => {
                            if writer
                                .send(Message::Text(
                                    json!({ "kind": "more", "conversation": conversation, "before": before, "turns": turns })
                                        .to_string()
                                        .into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("more");
                            }
                        }
                        Outbound::SeatRange { slot, epoch, from, to, ask } => {
                            let key = subject_key(&json!({ "session": &slot }));
                            if writer
                                .send(Message::Text(
                                    json!({
                                        "kind": "seat_range",
                                        "slot": slot,
                                        "epoch": epoch,
                                        "from": from,
                                        "to": to,
                                        "ask": ask,
                                    })
                                        .to_string()
                                        .into(),
                                ))
                                .await
                                .is_ok()
                            {
                                say(
                                    &events,
                                    SocketEvent::Ask { key, ask, origin: AskOrigin::Range },
                                );
                            } else {
                                frame_not_sent_line("seat_range");
                            }
                        }
                        Outbound::CommitDiff { session, sha } => {
                            if writer
                                .send(Message::Text(
                                    json!({ "kind": "commit_diff", "session": session, "sha": sha })
                                        .to_string()
                                        .into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("commit_diff");
                            }
                        }
                        Outbound::FileContent { session, path, sha } => {
                            if writer
                                .send(Message::Text(
                                    json!({ "kind": "file_content", "session": session, "path": path, "sha": sha })
                                        .to_string()
                                        .into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("file_content");
                            }
                        }
                        Outbound::DocumentRead { session, path, reviewable } => {
                            if writer
                                .send(Message::Text(
                                    json!({ "kind": "document_read", "session": session, "path": path, "reviewable": reviewable })
                                        .to_string()
                                        .into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("document_read");
                            }
                        }
                        Outbound::Dispatch { command, reply, sent, started, replied } => {
                            // **The caller's clock starts here, not at the
                            // post**: this frame's bound is its write's, and
                            // a frame that waited in the queue owes nothing
                            // for the wait.
                            if let Some(started) = started {
                                let _ = started.send(());
                            }
                            let ok = writer
                                .send(Message::Text(
                                    json!({ "kind": "command", "command": command, "reply_to": reply })
                                        .to_string()
                                        .into(),
                                ))
                                .await
                                .is_ok();
                            let _ = sent.send(if ok {
                                Ok(())
                            } else {
                                Err(FRAME_DID_NOT_GO.to_owned())
                            });
                            if ok
                                && let (Some(id), Some(tx)) = (reply, replied)
                            {
                                pending.insert(id, tx);
                            }
                        }
                        Outbound::ForgetReply { id } => {
                            pending.remove(&id);
                        }
                        Outbound::ForgetAttach { id } => {
                            attaches.remove(&id);
                        }
                        Outbound::BrowserView { seat, tab, reply, answered } => {
                            let ok = writer
                                .send(Message::Text(
                                    json!({
                                        "kind": "browser_view",
                                        "seat": seat,
                                        "tab": tab,
                                        "reply_to": reply,
                                    })
                                        .to_string()
                                        .into(),
                                ))
                                .await
                                .is_ok();
                            match (ok, reply, answered) {
                                (true, Some(id), Some(tx)) => {
                                    attaches.insert(id, (AttachKind::Browser, tx));
                                }
                                (_, _, Some(tx)) => {
                                    let _ = tx.send(Err(frame_refusal(&poisoned)));
                                }
                                (_, _, None) => {}
                            }
                        }
                        Outbound::BrowserViewPage { seat, target, reply, answered } => {
                            let ok = writer
                                .send(Message::Text(
                                    json!({
                                        "kind": "browser_view_page",
                                        "seat": seat,
                                        "target": target,
                                        "reply_to": reply,
                                    })
                                        .to_string()
                                        .into(),
                                ))
                                .await
                                .is_ok();
                            match (ok, reply, answered) {
                                (true, Some(id), Some(tx)) => {
                                    attaches.insert(id, (AttachKind::Browser, tx));
                                }
                                (_, _, Some(tx)) => {
                                    let _ = tx.send(Err(frame_refusal(&poisoned)));
                                }
                                (_, _, None) => {}
                            }
                        }
                        Outbound::BrowserDetach => {
                            if writer
                                .send(Message::Text(
                                    json!({ "kind": "browser_detach" }).to_string().into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("browser_detach");
                            }
                        }
                        Outbound::BrowserInput { seq, event } => {
                            if writer
                                .send(Message::Text(
                                    json!({ "kind": "browser_input", "seq": seq, "event": event })
                                        .to_string()
                                        .into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("browser_input");
                            }
                        }
                        Outbound::BrowserControl { take } => {
                            if writer
                                .send(Message::Text(
                                    json!({ "kind": "browser_control", "take": take })
                                        .to_string()
                                        .into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("browser_control");
                            }
                        }
                        Outbound::BrowserNav { back } => {
                            if writer
                                .send(Message::Text(
                                    json!({ "kind": "browser_nav", "back": back })
                                        .to_string()
                                        .into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("browser_nav");
                            }
                        }
                        Outbound::BrowserFileAnswer { id, files } => {
                            if writer
                                .send(Message::Text(
                                    json!({ "kind": "browser_file_answer", "id": id, "files": files })
                                        .to_string()
                                        .into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("browser_file_answer");
                            }
                        }
                        Outbound::BrowserResize { width, height, scale } => {
                            if writer
                                .send(Message::Text(
                                    json!({
                                        "kind": "browser_resize",
                                        "width": width,
                                        "height": height,
                                        "scale": scale,
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("browser_resize");
                            }
                        }
                        Outbound::TerminalView { seat, id, cols, rows, reply, answered } => {
                            let ok = writer
                                .send(Message::Text(
                                    json!({
                                        "kind": "terminal_view",
                                        "seat": seat,
                                        "id": id,
                                        "cols": cols,
                                        "rows": rows,
                                        "reply_to": reply,
                                    })
                                        .to_string()
                                        .into(),
                                ))
                                .await
                                .is_ok();
                            match (ok, reply, answered) {
                                (true, Some(id), Some(tx)) => {
                                    attaches.insert(id, (AttachKind::Terminal, tx));
                                }
                                (_, _, Some(tx)) => {
                                    let _ = tx.send(Err(frame_refusal(&poisoned)));
                                }
                                (_, _, None) => {}
                            }
                        }
                        Outbound::TerminalDetach => {
                            if writer
                                .send(Message::Text(
                                    json!({ "kind": "terminal_detach" }).to_string().into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("terminal_detach");
                            }
                        }
                        Outbound::TerminalResize { seat, id, cols, rows } => {
                            if writer
                                .send(Message::Text(
                                    json!({
                                        "kind": "terminal_resize",
                                        "seat": seat,
                                        "id": id,
                                        "cols": cols,
                                        "rows": rows,
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("terminal_resize");
                            }
                        }
                        Outbound::TerminalPause { paused } => {
                            if writer
                                .send(Message::Text(
                                    json!({ "kind": "terminal_pause", "paused": paused })
                                        .to_string()
                                        .into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("terminal_pause");
                            }
                        }
                        Outbound::TerminalControl { seat, id, take } => {
                            if writer
                                .send(Message::Text(
                                    json!({
                                        "kind": "terminal_control",
                                        "seat": seat,
                                        "id": id,
                                        "take": take,
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await
                                .is_err()
                            {
                                frame_not_sent_line("terminal_control");
                            }
                        }
                        Outbound::TerminalInput { id, bytes } => {
                            // **The keystrokes cross as their own binary kind**:
                            // the tag, the terminal id, then the bytes.
                            let mut frame =
                                Vec::with_capacity(3 + bytes.len());
                            frame.push(forge_primitives::terminal::TERMINAL_INPUT_TAG);
                            frame.extend_from_slice(&id.to_le_bytes());
                            frame.extend_from_slice(&bytes);
                            if writer.send(Message::Binary(frame.into())).await.is_err() {
                                frame_not_sent_line("terminal_input");
                            }
                        }
                        Outbound::StripAsk { mut body, reply, replied } => {
                            if let Some(map) = body.as_object_mut() {
                                map.insert("reply_to".to_owned(), json!(reply));
                            }
                            let ok =
                                writer.send(Message::Text(body.to_string().into())).await.is_ok();
                            match (ok, reply, replied) {
                                (true, Some(id), Some(tx)) => {
                                    pending.insert(id, tx);
                                }
                                (_, _, Some(tx)) => {
                                    // The strip is waiting on an answer this
                                    // frame will never earn: the real reason
                                    // is the write's, not a dropped socket's.
                                    let _ = tx.send(Err(frame_refusal(&poisoned)));
                                }
                                (_, _, None) => {}
                            }
                        }
                        Outbound::Binary(bytes) => {
                            // Best-effort by contract - the take's own ring
                            // holds what did not go - but named, because a
                            // take the link could not carry is the kind of
                            // silence the page otherwise draws as its own.
                            if writer.send(Message::Binary(bytes.into())).await.is_err() {
                                frame_not_sent_line("dictate_frame");
                            }
                        }
                        Outbound::BinaryAck { bytes, sent, started } => {
                            // **The caller's clock starts here, not at the
                            // post**, for the same reason a dispatch's does:
                            // this frame's bound is its write's, and a frame
                            // that waited in the queue owes nothing for the
                            // wait.
                            if let Some(started) = started {
                                let _ = started.send(());
                            }
                            let ok = writer.send(Message::Binary(bytes.into())).await.is_ok();
                            let _ = sent.send(if ok {
                                Ok(())
                            } else {
                                Err(frame_refusal(&poisoned))
                            });
                        }
                        // **A probe the page asked for**, on a return from
                        // the background: the socket may have died while the
                        // page slept and its own timer with it.
                        Outbound::Ping => {
                            // **The page's ask needs a greeting that says the
                            // server speaks it.** The timed beat is safe
                            // without one - it is 15 s out - but a return can
                            // land before the greeting is read, and a
                            // pre-liveness server's answer would be booked on
                            // a subscribe.
                            if !greeted || !speaks_liveness {
                                continue;
                            }
                            // **A probe already out stands, exactly as the
                            // page's own deadline does.** A second ask must
                            // neither push the deadline out nor re-snapshot
                            // the counter: bytes that answer the first probe
                            // would stop counting as progress, and the beat
                            // would reap a live link at the first deadline.
                            if probe.is_some() {
                                continue;
                            }
                            if writer.send(ping_frame()).await.is_err() {
                                break;
                            }
                            probe = Some(tokio::time::Instant::now());
                            // **Bytes already here are not the answer.** The
                            // counter's reading is snapshotted with the ask,
                            // so only progress AFTER it can clear the probe;
                            // otherwise traffic that predates the question
                            // would satisfy it at the next beat.
                            bytes_at = seen.load(Ordering::Relaxed);
                        }
                    }
                }
                // **The liveness beat, judged in bytes.** A frame still
                // arriving advances the counter; that is progress, not
                // silence, whatever tungstenite has handed over yet.
                () = tokio::time::sleep_until(due) => {
                    let now_seen = seen.load(Ordering::Relaxed);
                    if now_seen != bytes_at {
                        bytes_at = now_seen;
                        heard_at = tokio::time::Instant::now();
                        probe = None;
                        // **Progress is the answer, and the page hears it
                        // too.** An idle link's only bytes are the server's
                        // control pings, which the page never sees; this is
                        // what keeps its silence line from calling a healthy
                        // link quiet.
                        say(&events, SocketEvent::Alive);
                        // The next moment owed is the quiet's, not this
                        // deadline's.
                        continue;
                    }
                    if let Some(sent) = probe {
                        liveness_dead_line(sent.elapsed(), peer, shown.as_deref());
                        break;
                    }
                    // **A pre-liveness server is not asked.** Its refusal
                    // would be booked on a subscribe; the quiet re-arms from
                    // now so the beat cannot spin.
                    if !speaks_liveness {
                        heard_at = tokio::time::Instant::now();
                        continue;
                    }
                    // **The deadline is stamped only once the send has
                    // answered**: a probe queued behind a busy write owes
                    // nothing until it reaches the peer.
                    //
                    // **The send is bounded like every write on this half**
                    // (`BoundedWriter`, the server's `WRITE_BOUND` figure): a
                    // peer that stopped reading fails the write rather than
                    // holding the beat open with it.
                    if writer.send(ping_frame()).await.is_err() {
                        break;
                    }
                    probe = Some(tokio::time::Instant::now());
                }
                // **In-flight bytes, reported while they move.** A frame
                // still arriving stamps nothing the page can see until the
                // whole message lands, so a read bound would call a crossing
                // link quiet; this is the counter's evidence, at a cadence
                // inside that bound. Nothing is sent while the link is still.
                () = tokio::time::sleep_until(progress_due) => {
                    let now_seen = seen.load(Ordering::Relaxed);
                    if now_seen != progress_seen {
                        progress_seen = now_seen;
                        say(&events, SocketEvent::Progress);
                    }
                    progress_at = tokio::time::Instant::now();
                }
            }
        }
        // **The seat goes with the connection it described.** A
        // `showing(null)` issued while the link was down is dropped by
        // `apply_offline`, so a seat cached across the drop would name the
        // page's old seat at the next death. The page re-states a non-null
        // seat on open (its own re-send), so clearing here loses nothing.
        shown = None;
        // **The connection left: whatever it was holding answers now**, the
        // role goes back, and the asks a drop killed are forgotten so a later
        // refusal finds its own. A close this side asked for says so, the way
        // `socket.ts` tells its own close from a drop.
        // **A poisoned link is neither closed nor a plain drop.** A write
        // failed and the connection is leaving; every reply command still in
        // flight answers with that cause, not with a state the page never
        // saw.
        let why = if closing {
            "the connection was closed".to_owned()
        } else if poisoned.load(Ordering::Relaxed) {
            GONE_CLOSING.to_owned()
        } else {
            "the socket dropped before answering".to_owned()
        };
        for (_, tx) in pending.drain() {
            let _ = tx.send(Err(why.clone()));
        }
        for (_, (_, tx)) in attaches.drain() {
            let _ = tx.send(Err(why.clone()));
        }
        // **A seat is the page's own to re-open.** The seats this connection
        // carried leave the list with it, exactly as `socket.ts` clears them
        // on close: a visited seat is not re-asked by a resume, and only the
        // shown one re-attaches (the page's `relist`). What a subscribe or
        // relist ADDS while the socket is down stays, because its first ask
        // never went.
        if closing {
            awaiting.clear();
            say(&events, SocketEvent::Status(Status::Closed));
            return;
        }
        dropped(&mut held, &mut awaiting);
        say(&events, SocketEvent::Status(Status::Connecting));
    }
}

/// The wire's liveness probe, built in one place because two paths send it.
fn ping_frame() -> Message {
    Message::Text(json!({ "kind": "ping" }).to_string().into())
}

/// Say a binary frame this half cannot read.
///
/// **Info, not debug**: this module is not one of the default directives'
/// named targets, so a debug line here would never reach `forge.log` - the
/// refusal would be silent in the one place a reader looks.
fn unreadable_binary(kind: Option<u8>, bytes: usize) {
    tauri_plugin_log::log::info!(
        "a binary frame carried an unknown kind (event_name client_socket_binary_unknown, \
         kind {kind:?}, {bytes} bytes)"
    );
}

fn say(events: &mpsc::UnboundedSender<SocketEvent>, event: SocketEvent) {
    let _ = events.send(event);
}

/// Which attach an answer belongs to.
///
/// **A browser attach and a terminal attach share one reply space** - the shell
/// mints ids from one counter - but their answers have different shapes: the
/// browser names the profile and tab it landed on, the terminal names the
/// terminal id. Parsing one as the other is how a desktop terminal attach came
/// back as "the server attached without naming the profile and tab".
#[derive(Clone, Copy)]
enum AttachKind {
    Browser,
    Terminal,
}

/// One waiting attach: the kind that decides how its answer is read, and the
/// channel the verdict goes back on.
type AttachWaiter = (AttachKind, oneshot::Sender<Result<Value, String>>);

/// One server frame: replies are correlated here, a snapshot or refusal is
/// matched to the ask its id names, the role frame becomes an event, and
/// everything else crosses verbatim.
fn receive(
    value: &Value,
    bytes: usize,
    parse_ms: f64,
    pending: &mut HashMap<u64, oneshot::Sender<Result<Value, String>>>,
    attaches: &mut HashMap<u64, AttachWaiter>,
    awaiting: &mut HashMap<u64, Awaiting>,
    events: &mpsc::UnboundedSender<SocketEvent>,
) {
    match value.get("kind").and_then(Value::as_str) {
        Some("reply") => {
            let id = value.get("reply_to").and_then(Value::as_u64);
            let body = value.get("body").cloned().unwrap_or(Value::Null);
            // **An attach's answer first**: its body is a verdict, and a
            // refusal is the surface's own sentence.
            if let Some((kind, tx)) = id.and_then(|id| attaches.remove(&id)) {
                let verdict = match kind {
                    AttachKind::Browser => {
                        if body.get("ok").and_then(Value::as_bool) == Some(true) {
                            match (
                                body.get("profile").and_then(Value::as_str),
                                body.get("tab").and_then(Value::as_u64),
                            ) {
                                (Some(profile), Some(tab)) => {
                                    Ok(json!({ "profile": profile, "tab": tab }))
                                }
                                _ => Err("the server attached without naming the profile and tab"
                                    .to_owned()),
                            }
                        } else {
                            Err(body
                                .get("why")
                                .and_then(Value::as_str)
                                .unwrap_or("the browser could not be attached")
                                .to_owned())
                        }
                    }
                    AttachKind::Terminal => {
                        if body.get("ok").and_then(Value::as_bool) == Some(true) {
                            Ok(body)
                        } else {
                            Err(body
                                .get("why")
                                .and_then(Value::as_str)
                                .unwrap_or("the terminal could not be attached")
                                .to_owned())
                        }
                    }
                };
                let _ = tx.send(verdict);
                return;
            }
            match id.and_then(|id| pending.remove(&id)) {
                Some(tx) => {
                    let _ = tx.send(Ok(body));
                }
                // A reply nothing is waiting on is a fact about the two
                // sides' reply spaces, and a silent drop is a command whose
                // failure nobody can read (`socket.ts` reports the same).
                // WARN: a dispatch that gave up on its bound leaves its late
                // reply to land here, and the Info filter would swallow a
                // debug line in the shipping client.
                None => tauri_plugin_log::log::warn!(
                    "socket_reply_unmatched: id {id:?} has nothing waiting on it"
                ),
            }
        }
        Some("snapshot") => {
            // **A snapshot answers ONE subscription, named by its ask id.**
            // The server echoes the id the subscribe was written with, so the
            // answer removes exactly its own ask - a cancelled ask's snapshot
            // that raced the cancel included - and never another store's.
            if let Some(ask) = value.get("ask").and_then(Value::as_u64) {
                awaiting.remove(&ask);
            }
            say(events, SocketEvent::Message { value: value.clone(), bytes, parse_ms });
        }
        Some("error") => {
            // **An unknown subject comes back as `client_message`**, because
            // the server could not read the frame that named it - a v8 server
            // and a `board` subscribe, above all. A subscribe refusal echoes
            // the ask it refuses, and a current server also echoes the raw
            // frame's ask on an undecodable non-command frame. A
            // `client_message` error that names no ask (an older server, or a
            // frame that carried none) falls back to the oldest ask still
            // waiting by WRITE order - the frame written earliest, not the
            // smallest id, since mint order can invert wire order across a
            // dial. Left as a plain frame the page would wait on an answer
            // that is never coming (#2517).
            let what = value.get("what").and_then(Value::as_str);
            if matches!(what, Some("subscribe" | "client_message")) {
                let asked = value.get("ask").and_then(Value::as_u64);
                let found = match asked {
                    Some(ask) => awaiting.remove(&ask).map(|entry| (entry.key, ask)),
                    None if what == Some("client_message") => {
                        let oldest =
                            awaiting.iter().min_by_key(|(_, entry)| entry.seq).map(|(ask, _)| *ask);
                        oldest.and_then(|ask| awaiting.remove(&ask).map(|entry| (entry.key, ask)))
                    }
                    None => None,
                };
                if let Some((key, ask)) = found {
                    let why =
                        value.get("why").and_then(Value::as_str).unwrap_or_default().to_owned();
                    say(events, SocketEvent::Refused { key, why, ask });
                    return;
                }
            }
            say(events, SocketEvent::Message { value: value.clone(), bytes, parse_ms });
        }
        _ => say(events, SocketEvent::Message { value: value.clone(), bytes, parse_ms }),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt as _;
    use tokio::net::TcpListener;

    /// How long a paused-clock test waits on real I/O before naming the
    /// property that did not happen.
    ///
    /// **The clock is virtual but the socket is not.** A loaded gate was
    /// measured holding the watcher family for 7-8 s, so this sits well
    /// above that rather than near the value a quiet machine gives.
    const PAUSED_WAIT: Duration = Duration::from_secs(15);

    /// A margin over the buffers a client and a peer that reads nothing can
    /// stand between them, so a write of this size stays open long enough
    /// for the peer to reset it (#2907).
    ///
    /// Measured capacity to a non-reading peer is about 320-800 KB on macOS
    /// and about 4 MiB on Linux; with both buffers at their 8 MiB
    /// `kern.ipc.maxsockbuf` cap this host reaches 8.25 MiB. 16 MiB clears
    /// every default socket-buffer ceiling and that measured pair. It is a
    /// margin, not a bound.
    const UNWRITABLE_FRAME_BYTES: usize = 16 << 20;

    /// How long a stalled peer waits for the client's first bytes before
    /// answering that the write never began.
    ///
    /// The peer's clock starts at the handshake, so this also covers the
    /// client serializing the frame: measured 349 ms idle and 1.25 s at
    /// load 66. A test's own wait covers this one plus slack, because the
    /// peer's deadline starts later.
    const FRAME_STARTED_WAIT: Duration = Duration::from_secs(5);

    /// The write bound a test injects: short enough to wait out, long enough
    /// that a frame on this machine finishes inside it.
    const TEST_WRITE_BOUND: Duration = Duration::from_millis(200);

    /// The scheduling slack a test injects, in the same proportion a real one
    /// would not fit: what the test measures is where the clock STARTS.
    const TEST_SLACK: Duration = Duration::from_millis(50);

    /// **An unknown binary frame is said at a level the client keeps.** This
    /// module is not a target the default directives name, so the line at
    /// `debug` never reached `forge.log`; the level is the mutation this test
    /// reds.
    #[test]
    fn an_unknown_binary_frame_is_said_at_info() {
        let _held = crate::log_capture::capture();
        unreadable_binary(Some(7), 12);
        let lines = crate::log_capture::lines();
        assert!(
            lines.iter().any(|line| {
                line.contains("client_socket_binary_unknown")
                    && line.contains("Some(7)")
                    && line.contains("12 bytes")
            }),
            "the refusal names the kind and the size: {lines:?}",
        );
    }

    /// **The desktop's only subscribe mark is this event (#2513).** A
    /// subscribe crosses as a command; the frame's own write is what says it
    /// left, and the page's perf log reads that as the subscribe mark.
    #[tokio::test]
    async fn a_subscribe_write_is_reported_to_the_page() {
        let stub = stub().await;
        let (socket, mut rx) = connected(&stub).await;
        socket.subscribe(json!("home"), true, false);
        let SocketEvent::Written { key, declared, waited_ms } = event_of(&mut rx, "written").await
        else {
            unreachable!("filtered to written");
        };
        assert_eq!(key, "home", "the mark names the subject the frame asked for");
        assert!(!declared, "a held subscription is not the role's declare");
        assert!(waited_ms.is_finite(), "the wait is measured, not a placeholder");
    }

    /// **The desktop declares compression on the address it dials** (#2560):
    /// the declaration is what makes the server compress at all, so a dial
    /// that lost it would silently keep every frame as text.
    #[tokio::test]
    async fn the_dial_declares_compression() {
        let stub = stub().await;
        let (_socket, _rx) = connected(&stub).await;
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let held = stub.uris.lock().expect("the uri log").clone();
            if !held.is_empty() {
                assert!(
                    held[0].contains("deflate=1"),
                    "the dial did not declare compression: {held:?}",
                );
                break;
            }
            assert!(std::time::Instant::now() < deadline, "no dial was recorded");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// **The literal is the one the server allows**, not one this half and
    /// its own assertion agree on: a wrong value would stay green here while
    /// the server's gate refuses every shell handshake.
    #[test]
    fn the_webview_origin_is_the_one_the_server_allows() {
        #[cfg(any(windows, target_os = "android"))]
        assert_eq!(shell_origin(), "http://tauri.localhost");
        #[cfg(not(any(windows, target_os = "android")))]
        assert_eq!(shell_origin(), "tauri://localhost");
    }

    /// **The shell's dial names the webview's origin.** The page in a shell
    /// never dials itself, so this half is the only place the server learns
    /// the client is a shell; without the header every shell attaches as a
    /// native client and a stalled connection names no client-side log.
    #[tokio::test]
    async fn the_dial_names_the_webview_origin() {
        let stub = stub().await;
        let (_socket, _rx) = connected(&stub).await;
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let held = stub.heads.lock().expect("the head log").clone();
            if !held.is_empty() {
                // A whole header line, not a substring: a renamed header that
                // merely contains the origin is one the server never reads.
                let named = held[0].lines().any(|line| {
                    line.trim().eq_ignore_ascii_case(&format!("Origin: {}", shell_origin()))
                });
                assert!(named, "the dial did not name its origin: {held:?}");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "no dial was recorded");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// **The inflate is bounded by the frame bound the socket documents**
    /// (#2560): a gzip body can inflate past its compressed size, so an
    /// unbounded read is how a documented frame bound stops bounding.
    #[test]
    fn a_compressed_body_past_the_bound_is_refused() {
        let body = gzipped(b"0123456789");
        assert_eq!(inflate(&body, 10).expect("ten bytes fit a ten byte bound"), "0123456789");
        let refused = inflate(&body, 9).expect_err("an eleventh byte is past the bound");
        assert!(
            refused.contains("past the 9 byte bound"),
            "the refusal names the bound: {refused}",
        );
    }

    /// **The read loop's own bound is the socket's documented 256 MiB**, which
    /// the page's inflate matches; a silent change is a frame the other half
    /// refuses.
    #[test]
    fn the_frame_bound_is_the_documented_256_mib() {
        assert_eq!(MAX_FRAME_BYTES, 256 << 20);
    }

    /// **A compressed frame is decoded by this half, in the socket's order**
    /// (#2560). A text frame, a gzip body behind the compressed kind, then
    /// another text frame: the page's events carry all three in the order
    /// the server wrote them, the middle one decoded as the message it
    /// stands for.
    #[tokio::test]
    async fn a_compressed_frame_is_inflated_in_the_read_order() {
        let mut stub = stub().await;
        let (socket, mut rx) = connected(&stub).await;
        socket.subscribe(json!("home"), true, false);
        // The subscribe reaching the stub is the barrier: the frames below
        // are written to a connection already open, not raced against it.
        stub.heard_until(|value| value["kind"] == "subscribe").await;

        let _ = stub.say.send(json!({ "kind": "update", "update": "one" }));
        let middle = json!({ "kind": "update", "update": "two" });
        let mut frame = vec![3_u8];
        frame.extend_from_slice(&gzipped(middle.to_string().as_bytes()));
        stub.send_binary(&frame);
        let _ = stub.say.send(json!({ "kind": "update", "update": "three" }));

        let mut seen = Vec::new();
        while seen.len() < 3 {
            if let SocketEvent::Message { value, .. } = next_event(&mut rx).await
                && let Some(update) = value.get("update").and_then(Value::as_str)
            {
                seen.push(update.to_owned());
            }
        }
        assert_eq!(
            seen,
            ["one", "two", "three"],
            "the compressed frame was delivered out of the socket's order",
        );
    }

    /// The bytes a stub's marked binary push stands for.
    fn binary_body(value: &Value) -> Vec<u8> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .map(|byte| u8::try_from(byte).unwrap_or(0))
            .collect()
    }

    /// One gzip body, as the server writes a compressed frame's tail.
    fn gzipped(text: &[u8]) -> Vec<u8> {
        use std::io::Write as _;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(text).expect("write");
        encoder.finish().expect("finish")
    }

    /// A stream that records the HTTP request head as the handshake reads it.
    ///
    /// **The stub reads the URI a dial carried from the bytes, not from a
    /// callback**: tungstenite's header callback returns the library's large
    /// `ErrorResponse`, which this crate's lints refuse, and the request line
    /// is the first thing the peer sends anyway.
    struct Tee {
        inner: tokio::net::TcpStream,
        head: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    }

    impl AsyncRead for Tee {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let before = buf.filled().len();
            let poll = Pin::new(&mut self.inner).poll_read(cx, buf);
            if let Poll::Ready(Ok(())) = &poll
                && let Ok(mut head) = self.head.lock()
            {
                // Past the head's terminator the bytes are frames, not the
                // request, and the log does not grow with them.
                if !head.windows(4).any(|window| window == b"\r\n\r\n") {
                    head.extend_from_slice(&buf.filled()[before..]);
                }
            }
            poll
        }
    }

    impl AsyncWrite for Tee {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Pin::new(&mut self.inner).poll_write(cx, buf)
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.inner).poll_flush(cx)
        }

        fn poll_shutdown(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.inner).poll_shutdown(cx)
        }
    }

    /// A stub forge: accepts connections, forwards every text frame it hears,
    /// and broadcasts whatever the test pushes. `kill` drops the live
    /// connections while the listener lives on, which is what a reconnect
    /// lands on.
    pub(crate) struct Stub {
        pub(crate) url: String,
        pub(crate) heard: mpsc::UnboundedReceiver<Value>,
        /// Every binary frame a connection sent, in order: the share
        /// upload's chunks are binary, and a stub that dropped them could not
        /// tell a driver that sent none from one that sent the wrong bytes.
        #[expect(
            dead_code,
            reason = "the shell's share upload driver moved to the page; the stub still \
                      records binary frames until the shell transport is deleted"
        )]
        pub(crate) binary: mpsc::UnboundedReceiver<Vec<u8>>,
        pub(crate) say: tokio::sync::broadcast::Sender<Value>,
        pub(crate) kill: tokio::sync::broadcast::Sender<()>,
        /// Every text frame a connection sent, broadcast so a helper can
        /// answer the client's probes while the test keeps its own `heard`
        /// stream for what it is asserting.
        pub(crate) spoken: tokio::sync::broadcast::Sender<Value>,
        /// Kept so the broadcast always has a receiver: `send` refuses when
        /// nobody is subscribed, and a test may push before the socket's own
        /// per-connection task has joined.
        _keep: tokio::sync::broadcast::Receiver<Value>,
        /// The same, for the kill channel: a broadcast with no receiver
        /// refuses to send.
        _kill_keep: tokio::sync::broadcast::Receiver<()>,
        /// And for the spoken channel, for the same reason.
        _spoken_keep: tokio::sync::broadcast::Receiver<Value>,
        /// Every dial's request URI, in arrival order: what the client
        /// declared on the address it asked for.
        pub(crate) uris: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        /// Every dial's whole handshake head, in the same order: what the
        /// client declared as headers as well as on the address.
        pub(crate) heads: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        /// A stalled peer's answer to "did the client's write begin": one
        /// per connection, sent once it has seen the frame's first bytes or
        /// given up waiting for them.
        pub(crate) primed: mpsc::UnboundedReceiver<WriteBegan>,
    }

    pub(crate) async fn stub() -> Stub {
        stub_mode(false, None).await
    }

    /// A stub that reads nothing and resets on kill.
    ///
    /// A write of more than every buffer between the two ends cannot finish
    /// against it, so the reset lands while that write is still open - the
    /// state a client's write fails on, rather than the race a peer that
    /// keeps reading leaves (#2907). `primed` says what it saw of the
    /// frame's first bytes, which is what tells the test the write is in
    /// flight.
    pub(crate) async fn stalled_stub() -> Stub {
        stub_mode(true, None).await
    }

    /// A stub that reads, but only after `pace` between messages.
    ///
    /// **A write against it is slow but succeeds**: a frame larger than the
    /// buffers in between waits for the peer's next read, so a test can give
    /// a write a duration without ever failing it - which is what tells a
    /// bound measured from the write apart from one measured from the queue.
    pub(crate) async fn paced_stub(pace: Duration) -> Stub {
        stub_mode(false, Some(pace)).await
    }

    async fn stub_mode(stalled: bool, pace: Option<Duration>) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let addr = listener.local_addr().expect("the bound address");
        let (heard_tx, heard) = mpsc::unbounded_channel();
        let (binary_tx, binary) = mpsc::unbounded_channel();
        let (say, keep) = tokio::sync::broadcast::channel::<Value>(64);
        let (kill, kill_keep) = tokio::sync::broadcast::channel(8);
        let (spoken, spoken_keep) = tokio::sync::broadcast::channel::<Value>(64);
        let (primed, primed_rx) = mpsc::unbounded_channel();
        let say_for_task = say.clone();
        let kill_for_task = kill.clone();
        let spoken_for_task = spoken.clone();
        let uris = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let uris_for_task = std::sync::Arc::clone(&uris);
        let heads = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let heads_for_task = std::sync::Arc::clone(&heads);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { return };
                if stalled {
                    // A zero linger turns the drop into a reset, which is the
                    // state a client's write fails on.
                    let held = socket2::SockRef::from(&stream);
                    let _ = held.set_linger(Some(Duration::ZERO));
                }
                let heard_tx = heard_tx.clone();
                let binary_tx = binary_tx.clone();
                let spoken = spoken_for_task.clone();
                let uris = std::sync::Arc::clone(&uris_for_task);
                let heads = std::sync::Arc::clone(&heads_for_task);
                let primed = primed.clone();
                let mut said = say_for_task.subscribe();
                let mut killed = kill_for_task.subscribe();
                tokio::spawn(async move {
                    // **The dial's request line is the handshake's first
                    // bytes**, and what a client declared lives on it; a test
                    // that does not read it cannot see the declaration.
                    let request_bytes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
                    // **A stalled peer keeps its own handle on the socket**:
                    // peeking is how it tells the client's frame has begun
                    // without consuming a byte of it.
                    let watch = stalled.then(|| {
                        socket2::SockRef::from(&stream)
                            .try_clone()
                            .expect("a handle to peek the peer's socket with")
                    });
                    let tee = Tee { inner: stream, head: std::sync::Arc::clone(&request_bytes) };
                    // **The stub takes the frames the client takes.** A
                    // default-config peer refuses anything over 16 MiB, so a
                    // test frame sized past the client's buffer ceiling read
                    // as "message too long" and reset the connection instead
                    // of exercising the write.
                    let config = WebSocketConfig::default()
                        .max_message_size(Some(MAX_FRAME_BYTES))
                        .max_frame_size(Some(MAX_FRAME_BYTES));
                    let Ok(ws) =
                        tokio_tungstenite::accept_async_with_config(tee, Some(config)).await
                    else {
                        return;
                    };
                    let request =
                        String::from_utf8_lossy(&request_bytes.lock().expect("the head log"))
                            .to_string();
                    if let Ok(mut held) = heads.lock() {
                        held.push(request.clone());
                    }
                    if let Some(target) =
                        request.lines().next().and_then(|line| line.split_whitespace().nth(1))
                        && let Ok(mut held) = uris.lock()
                    {
                        held.push(target.to_owned());
                    }
                    let (mut writer, mut reader) = ws.split();
                    if let Some(watch) = watch {
                        let _ = primed.send(await_first_bytes(&watch).await);
                        let _ = killed.recv().await;
                        // Dropping the handle with the halves resets the
                        // connection under a write that is still open.
                        return;
                    }
                    loop {
                        // **The pace is a read delay, so a write against
                        // this peer waits for it**: the frame's duration is
                        // the peer's, not the client's.
                        if let Some(pace) = pace {
                            tokio::time::sleep(pace).await;
                        }
                        tokio::select! {
                            _ = killed.recv() => break,
                            frame = reader.next() => match frame {
                                Some(Ok(Message::Text(text))) => {
                                    if let Ok(value) = serde_json::from_str::<Value>(&text) {
                                        let _ = spoken.send(value.clone());
                                        let _ = heard_tx.send(value);
                                    }
                                }
                                // A binary frame is kept as its bytes: the
                                // share upload's chunks are the only ones a
                                // test drives, and they are read by offset.
                                Some(Ok(Message::Binary(bytes))) => {
                                    let _ = binary_tx.send(bytes.to_vec());
                                }
                                Some(Ok(_)) => {}
                                _ => break,
                            },
                            pushed = said.recv() => match pushed {
                                Ok(value) => {
                                    let reply = match value.get("__binary") {
                                        Some(bytes) => {
                                            Message::Binary(binary_body(bytes).into())
                                        }
                                        None => Message::Text(value.to_string().into()),
                                    };
                                    let _ = writer.send(reply).await;
                                }
                                Err(_) => break,
                            },
                        }
                    }
                });
            }
        });
        Stub {
            url: format!("ws://{addr}/socket"),
            heard,
            binary,
            say,
            kill,
            spoken,
            _keep: keep,
            _kill_keep: kill_keep,
            _spoken_keep: spoken_keep,
            uris,
            heads,
            primed: primed_rx,
        }
    }

    /// What a stalled peer learned about the client's write.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum WriteBegan {
        /// The frame's first bytes are queued on the peer's socket.
        Yes,
        /// The bound expired with no bytes seen.
        NoBytes,
    }

    /// Wait, bounded, until the peer's socket holds the first bytes of the
    /// client's write - without taking them.
    ///
    /// A stalled peer reads nothing, so a frame larger than the buffers
    /// cannot complete: from the first queued byte the client's write is
    /// open, and a reset now lands inside it (#2907).
    ///
    /// A peek error reads as [`WriteBegan::NoBytes`], not as a state of its
    /// own: an empty socket and one that cannot be peeked both leave the
    /// reset landing on a write that never began, which is the one thing
    /// the caller needs to know.
    async fn await_first_bytes(watch: &socket2::Socket) -> WriteBegan {
        let deadline = tokio::time::Instant::now() + FRAME_STARTED_WAIT;
        loop {
            let mut first = [std::mem::MaybeUninit::<u8>::uninit(); 1];
            if watch.peek(&mut first).is_ok_and(|queued| queued > 0) {
                return WriteBegan::Yes;
            }
            if tokio::time::Instant::now() >= deadline {
                return WriteBegan::NoBytes;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    impl Stub {
        /// Push one binary frame, in the same order the text pushes take:
        /// both kinds ride one channel, so a compressed frame cannot overtake
        /// the text frame written before it.
        pub(crate) fn send_binary(&self, frame: &[u8]) {
            let _ = self.say.send(json!({ "__binary": frame }));
        }

        pub(crate) async fn next_heard(&mut self) -> Value {
            tokio::time::timeout(Duration::from_secs(2), self.heard.recv())
                .await
                .expect("a frame within the bound")
                .expect("the stub still feeding")
        }

        /// Frames until the predicate is satisfied, so a test reads the one
        /// it cares about rather than the one that happened to arrive.
        pub(crate) async fn heard_until(&mut self, mut ok: impl FnMut(&Value) -> bool) -> Value {
            loop {
                let value = self.next_heard().await;
                if ok(&value) {
                    return value;
                }
            }
        }

        /// [`Stub::heard_until`] for a paused clock.
        ///
        /// **A virtual timeout expires before real I/O gets a turn** when the
        /// runtime has nothing else to run, so a paused test waits on a
        /// real-time guard and lets the clock creep a millisecond per poll.
        pub(crate) async fn heard_until_paused(
            &mut self,
            mut ok: impl FnMut(&Value) -> bool,
        ) -> Value {
            let real = std::time::Instant::now() + PAUSED_WAIT;
            loop {
                while let Ok(value) = self.heard.try_recv() {
                    if ok(&value) {
                        return value;
                    }
                }
                assert!(std::time::Instant::now() < real, "a frame arrived");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    }

    /// Open a socket against a fresh stub, with its event stream.
    fn opened(stub: &Stub) -> (Socket, mpsc::UnboundedReceiver<SocketEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Socket::open_with_frames(
                stub.url.clone(),
                tx,
                Arc::new(|_| {}),
                Arc::new(|_| {}),
                Arc::new(|_| {}),
            ),
            rx,
        )
    }

    /// Open a socket and wait until the connection is really up, so a test's
    /// first send is not folded into the disconnected wait.
    pub(crate) async fn connected(stub: &Stub) -> (Socket, mpsc::UnboundedReceiver<SocketEvent>) {
        let (socket, mut rx) = opened(stub);
        loop {
            if let SocketEvent::Status(Status::Open) = next_event(&mut rx).await {
                break;
            }
        }
        (socket, rx)
    }

    async fn next_event(rx: &mut mpsc::UnboundedReceiver<SocketEvent>) -> SocketEvent {
        tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("an event within the bound")
            .expect("the socket still feeding")
    }

    /// [`next_event`] for a paused clock, for the reason
    /// [`Stub::heard_until_paused`] states: a virtual timeout would expire
    /// before the real socket had a turn.
    ///
    /// `what` is the property the wait is for, so a wait that never ends
    /// names what did not happen rather than reporting a bare timeout.
    async fn next_event_paused(
        rx: &mut mpsc::UnboundedReceiver<SocketEvent>,
        what: &str,
    ) -> SocketEvent {
        let real = std::time::Instant::now() + PAUSED_WAIT;
        loop {
            if let Ok(event) = rx.try_recv() {
                return event;
            }
            assert!(std::time::Instant::now() < real, "{what}");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Let the runtime run real I/O for a moment under a paused clock.
    ///
    /// **A virtual `advance` wakes a task; it does not promise the task has
    /// run before the call returns.** An assertion that must not outrun the
    /// task waits on real time here, which the blocking pool spends while the
    /// runtime keeps polling the task the advance woke.
    async fn settle(millis: u64) {
        tokio::task::spawn_blocking(move || std::thread::sleep(Duration::from_millis(millis)))
            .await
            .expect("the wait runs");
    }

    /// [`connected`] with short bounds injected, for the tests that wait a
    /// write out.
    async fn connected_with_bound(
        stub: &Stub,
        write_bound: Duration,
        crossing_slack: Duration,
    ) -> (Socket, mpsc::UnboundedReceiver<SocketEvent>) {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let socket = Socket::open_with_bounds(
            stub.url.clone(),
            tx,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
            Arc::new(|_| {}),
            REPLY_BOUND,
            write_bound,
            crossing_slack,
            Arc::new(AtomicU64::new(1)),
        );
        loop {
            if let SocketEvent::Status(Status::Open) = next_event(&mut rx).await {
                break;
            }
        }
        (socket, rx)
    }

    /// [`connected`] for a paused clock: see [`next_event_paused`].
    async fn connected_paused(stub: &Stub) -> (Socket, mpsc::UnboundedReceiver<SocketEvent>) {
        let (socket, mut rx) = opened(stub);
        loop {
            if let SocketEvent::Status(Status::Open) =
                next_event_paused(&mut rx, "the socket opened").await
            {
                break;
            }
        }
        (socket, rx)
    }

    /// The next event of one kind, skipping the others (statuses interleave
    /// freely with messages).
    async fn event_of(rx: &mut mpsc::UnboundedReceiver<SocketEvent>, kind: &str) -> SocketEvent {
        loop {
            let event = next_event(rx).await;
            if event.kind() == kind {
                return event;
            }
        }
    }

    /// The socket opens, says where it is, and carries a server frame through.
    #[tokio::test]
    async fn opens_reports_status_and_carries_frames() {
        let stub = stub().await;
        let (socket, mut rx) = opened(&stub);
        assert_eq!(next_event(&mut rx).await.kind(), "status");
        loop {
            if let SocketEvent::Status(Status::Open) = next_event(&mut rx).await {
                break;
            }
        }
        let greeting = json!({ "kind": "greeting", "version": 8, "settings": {} });
        stub.say.send(greeting.clone()).expect("the stub broadcasts");
        match event_of(&mut rx, "message").await {
            SocketEvent::Message { value, bytes, .. } => {
                assert_eq!(value, greeting);
                assert!(bytes > 0, "a message carries its raw frame's length (#2513)");
            }
            other => panic!("a message expected, got {other:?}"),
        }
        let _ = socket;
    }

    /// **A kind-4 frame is the terminal's, and only its outer tag decides.**
    /// The shell hands the tag-stripped header to the terminal sink; a
    /// browser frame whose own payload begins with 4 stays the browser's.
    #[tokio::test]
    async fn a_terminal_frame_reaches_the_terminal_sink() {
        let stub = stub().await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let terminal_bytes = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
        let browser_bytes = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
        let terminal_into = std::sync::Arc::clone(&terminal_bytes);
        let browser_into = std::sync::Arc::clone(&browser_bytes);
        let _socket = Socket::open_with_frames(
            stub.url.clone(),
            tx,
            std::sync::Arc::new(move |bytes: &[u8]| {
                browser_into.lock().expect("the browser sink").push(bytes.to_vec());
            }),
            std::sync::Arc::new(|_: &[u8]| {}),
            std::sync::Arc::new(move |bytes: &[u8]| {
                terminal_into.lock().expect("the terminal sink").push(bytes.to_vec());
            }),
        );
        loop {
            if let SocketEvent::Status(Status::Open) = next_event(&mut rx).await {
                break;
            }
        }
        // Kind 4: id 7, seq 3, then the shell's bytes.
        let mut frame = vec![4u8];
        frame.extend_from_slice(&7u16.to_le_bytes());
        frame.extend_from_slice(&3u32.to_le_bytes());
        frame.extend_from_slice(b"hi");
        stub.say.send(json!({ "__binary": frame })).expect("the stub broadcasts");
        // Kind 1 whose payload's first byte is 4: the browser's own tab id.
        stub.say.send(json!({ "__binary": [1u8, 4, 0, 0, 0, 0] })).expect("the stub broadcasts");
        let deadline = std::time::Instant::now() + PAUSED_WAIT;
        while std::time::Instant::now() < deadline
            && (terminal_bytes.lock().expect("the terminal sink").is_empty()
                || browser_bytes.lock().expect("the browser sink").is_empty())
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            terminal_bytes.lock().expect("the terminal sink").as_slice(),
            [vec![7, 0, 3, 0, 0, 0, b'h', b'i']],
            "the terminal sink got the header with its kind stripped",
        );
        assert_eq!(
            browser_bytes.lock().expect("the browser sink").as_slice(),
            [vec![4, 0, 0, 0, 0]],
            "the browser sink got its own frame, untouched by the terminal's kind",
        );
    }

    /// The pessimistic rate a debug build's frame crosses at on a loaded
    /// machine: a 70 MiB frame measured ~19 s at load 41-64, which is about
    /// 3.7 MiB/s, so 3 MiB/s is the floor a bound is derived from (#2273).
    const CROSS_MIB_PER_SEC: u64 = 3;

    /// How long a frame of `bytes` may take to cross, derived from its own
    /// weight rather than a number chosen for a quiet machine.
    fn cross_bound(bytes: usize) -> Duration {
        let mib = u64::try_from(bytes / (1024 * 1024)).unwrap_or(u64::MAX);
        Duration::from_secs(2) + Duration::from_secs(mib.div_ceil(CROSS_MIB_PER_SEC))
    }

    /// **A frame past both of tungstenite's defaults is delivered, not
    /// refused.** A seat's whole conversation snapshot crosses as ONE frame,
    /// and the kdp-test seat's is 16.4 MiB - past the 16 MiB frame default,
    /// which killed the socket on every reconnect (the app's "Reading the
    /// conversation..." / "Reconnecting" loop). Sized past the 64 MiB message
    /// default too, so both caps the connect sets are load-bearing here.
    #[tokio::test]
    async fn carries_a_frame_past_the_old_default_caps() {
        let stub = stub().await;
        let (socket, mut rx) = connected(&stub).await;
        let blob = "x".repeat(70 * 1024 * 1024);
        let bytes = blob.len();
        let snapshot = json!({ "kind": "snapshot", "subject": "home", "data": { "blob": blob } });
        stub.say.send(snapshot.clone()).expect("the stub broadcasts");
        // A frame this size takes seconds to serialize, cross and parse, so it
        // gets its own bound, derived from its size - the shared two seconds
        // fit the small ones.
        let deadline = tokio::time::Instant::now() + cross_bound(bytes);
        let event = loop {
            let event = tokio::time::timeout_at(deadline, rx.recv())
                .await
                .expect("the oversized frame within the bound")
                .expect("the socket still feeding");
            // **The link's own reports are not this frame.** Progress is
            // the same counter the liveness beat reads, and on a loaded
            // runner the frame crosses longer than the beat, so an `Alive`
            // can interleave too; the frame is what this test waits for.
            if matches!(event, SocketEvent::Progress | SocketEvent::Alive) {
                continue;
            }
            break event;
        };
        match event {
            SocketEvent::Message { value, .. } => {
                assert_eq!(value, snapshot, "the whole frame arrives intact");
            }
            // The production failure, named: the read that refuses the
            // frame is what killed the socket.
            SocketEvent::Malformed(why) => panic!("the frame was refused: {why}"),
            other => panic!("a message expected, got {other:?}"),
        }
        let _ = socket;
    }

    /// A subject subscribed BEFORE the socket opened is held locally and
    /// asked once the connection lands - `socket.ts`'s own case.
    #[tokio::test]
    async fn holds_a_subscribe_made_before_the_socket_opened() {
        let mut stub = stub().await;
        let (socket, _rx) = opened(&stub);
        socket.subscribe(json!("home"), true, false);
        let first = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(first["what"], json!("home"));
    }

    /// A document read crosses as its own frame, with the seat, the path
    /// and the reviewable flag the page asked with - the answer arrives as
    /// a plain server frame, so this half forwards and forgets.
    #[tokio::test]
    async fn forwards_a_document_read_with_its_seat_and_flags() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        let seat = json!({ "org": "Busytools", "project": "forge", "label": "orchestrator" });

        socket.read_document(seat.clone(), "docs/readme.md".to_owned(), true);

        let heard = stub.heard_until(|v| v["kind"] == "document_read").await;
        assert_eq!(heard["session"], seat, "the seat whose tree the path resolves against");
        assert_eq!(heard["path"], "docs/readme.md");
        assert_eq!(heard["reviewable"], true);
    }

    /// **The declaration rides every subscribe, and a refusal is attributed
    /// to the ask its error echoes.** The refusal names the ask the request
    /// carried, not one chosen by position.
    #[tokio::test]
    async fn declares_the_flags_it_was_given_and_attributes_a_refusal_to_the_echoed_ask() {
        let mut stub = stub().await;
        let (socket, mut rx) = connected(&stub).await;
        socket.subscribe(json!("home"), true, false);
        socket.subscribe(json!("usage"), true, false);
        let first = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(first["what"], json!("home"));
        assert_eq!(first["answering"], true);
        let second = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(second["what"], json!("usage"));
        stub.say
            .send(json!({
                "kind": "error",
                "what": "subscribe",
                "why": "no",
                "ask": first["ask"],
            }))
            .expect("broadcast");
        match event_of(&mut rx, "refused").await {
            SocketEvent::Refused { key, why, ask } => {
                assert_eq!(key, "home");
                assert_eq!(why, "no");
                assert_eq!(ask, first["ask"].as_u64().expect("the echoed ask"));
            }
            other => panic!("a refusal expected, got {other:?}"),
        }
    }

    /// **Every subscribe frame carries a minted ask id and every answer is
    /// matched by it.** The server echoes the id, so a snapshot or a refusal
    /// lands on the ask it names rather than on whichever key happens to be
    /// oldest; an error the server could not attach an id to (a
    /// `client_message` decode failure) falls back to the oldest written ask
    /// still waiting.
    #[tokio::test]
    async fn a_subscribe_frame_carries_a_minted_ask_and_answers_match_by_it() {
        let mut stub = stub().await;
        let (socket, mut rx) = connected(&stub).await;
        socket.subscribe(json!("home"), true, false);
        socket.subscribe(json!("usage"), true, false);
        let first = stub.heard_until(|v| v["kind"] == "subscribe").await;
        let second = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(first["ask"], json!(1), "the first written ask is 1");
        assert_eq!(second["ask"], json!(2), "and the next is 2");

        // A snapshot echoing ask 1 is delivered with its ask kept.
        stub.say
            .send(json!({ "kind": "snapshot", "subject": "home", "data": {}, "ask": 1 }))
            .expect("the stub answers");
        let SocketEvent::Message { value, .. } = event_of(&mut rx, "message").await else {
            unreachable!("filtered");
        };
        assert_eq!(value["ask"], json!(1), "the answer keeps its ask");

        // An error echoing ask 2 is attributed to the second subscribe's key.
        stub.say
            .send(json!({ "kind": "error", "what": "subscribe", "why": "no", "ask": 2 }))
            .expect("the stub refuses");
        match event_of(&mut rx, "refused").await {
            SocketEvent::Refused { key, why, ask } => {
                assert_eq!(key, "usage");
                assert_eq!(why, "no");
                assert_eq!(ask, 2, "the refusal carries the ask it echoes");
            }
            other => panic!("a refusal expected, got {other:?}"),
        }

        // An error without an ask falls back to the oldest written ask still waiting.
        socket.subscribe(json!("home"), true, false);
        let third = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(third["ask"], json!(3), "the next ask after a refusal is 3");
        stub.say
            .send(json!({ "kind": "error", "what": "client_message", "why": "unknown" }))
            .expect("the stub refuses");
        match event_of(&mut rx, "refused").await {
            SocketEvent::Refused { key, why, ask } => {
                assert_eq!(key, "home");
                assert_eq!(why, "unknown");
                assert_eq!(ask, 3, "the fallback names the oldest waiting ask");
            }
            other => panic!("a refusal expected, got {other:?}"),
        }
    }

    /// **A `seat_range` frame carries its own ask** from the same counter,
    /// and reports the ask as a range origin so the page's ordering layers
    /// key their range-ask entry by it.
    #[tokio::test]
    async fn a_seat_range_frame_carries_its_ask() {
        let mut stub = stub().await;
        let (socket, mut rx) = connected(&stub).await;
        let slot = json!({ "org": "Busytools", "project": "forge", "label": "orchestrator" });
        socket.seat_range(slot.clone(), Some("occ".to_owned()), 3, 9);
        let frame = stub.heard_until(|v| v["kind"] == "seat_range").await;
        assert_eq!(frame["ask"], json!(1), "the range frame carries a minted ask");
        assert_eq!(frame["slot"], slot);
        assert_eq!(frame["epoch"], json!("occ"));
        assert_eq!(frame["from"], json!(3));
        assert_eq!(frame["to"], json!(9));
        match event_of(&mut rx, "ask").await {
            SocketEvent::Ask { key, ask, origin } => {
                assert_eq!(key, "session:Busytools\u{0}forge\u{0}orchestrator");
                assert_eq!(ask, 1);
                assert_eq!(origin, AskOrigin::Range);
            }
            other => panic!("an ask expected, got {other:?}"),
        }
        // One counter for both ask families.
        socket.subscribe(json!("home"), true, false);
        let subscribe = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(subscribe["ask"], json!(2), "the next subscribe mints 2");
    }

    /// A seat subject keys as the TS side keys it, so held-dedup and
    /// refusals line up across the two implementations.
    #[test]
    fn a_seat_keys_by_its_slot() {
        let seat = json!({ "session": { "org": "Busytools", "project": "forge", "label": "orchestrator" } });
        assert_eq!(subject_key(&seat), "session:Busytools\u{0}forge\u{0}orchestrator");
        assert_eq!(subject_key(&json!("home")), "home");
    }

    /// **A project's board keys by its project** (#3384): the shell's held
    /// list and `records.rs` agree, so the board subscribe is written rather
    /// than dropped as a subject the key cannot name.
    #[test]
    fn a_board_keys_by_its_project() {
        let board = json!({ "board": { "org": "Busytools", "name": "forge" } });
        assert_eq!(subject_key(&board), "board:Busytools\u{0}forge");
        assert_eq!(
            hold(&mut Vec::new(), board, false, false, AskOrigin::Page).as_deref(),
            Some("board:Busytools\u{0}forge"),
        );
    }

    /// **A drop keeps every record subject**, a project's board included:
    /// only a seat is the page's own to re-open on its next click.
    #[test]
    fn a_drop_keeps_record_subjects_and_lets_seats_go() {
        let seat = json!({ "session": { "org": "Busytools", "project": "forge", "label": "orchestrator" } });
        let board = json!({ "board": { "org": "Busytools", "name": "forge" } });
        let mut held = vec![
            Held {
                key: subject_key(&seat),
                what: seat,
                answering: false,
                review: false,
                origin: AskOrigin::Page,
                count: 1,
            },
            Held {
                key: subject_key(&board),
                what: board,
                answering: false,
                review: false,
                origin: AskOrigin::Page,
                count: 1,
            },
            Held {
                key: "home".to_owned(),
                what: json!("home"),
                answering: false,
                review: false,
                origin: AskOrigin::Page,
                count: 1,
            },
        ];
        let mut awaiting = HashMap::from([(1_u64, Awaiting { key: "home".to_owned(), seq: 1 })]);
        dropped(&mut held, &mut awaiting);
        assert!(awaiting.is_empty(), "a drop leaves no ask outstanding");
        let keys: Vec<&str> = held.iter().map(|entry| entry.key.as_str()).collect();
        assert_eq!(keys, ["board:Busytools\u{0}forge", "home"], "the board must be re-asked");
    }

    /// **An attach's refusal comes back as its own sentence**, so the surface
    /// can fail on it rather than going live over nothing.
    #[tokio::test]
    async fn an_attach_answers_its_refusal_by_name() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        let waiting = tokio::spawn({
            let socket = socket.clone();
            async move {
                socket
                    .browser_view(
                        json!({ "org": "a", "project": "b", "label": "orchestrator" }),
                        None,
                    )
                    .await
            }
        });
        let sent = stub.heard_until(|v| v["kind"] == "browser_view").await;
        assert_eq!(sent["tab"], Value::Null, "no tab is the seat's current one");
        let id = sent["reply_to"].as_u64().expect("the asker minted a reply id");
        stub.say
            .send(json!({
                "kind": "reply",
                "reply_to": id,
                "body": { "ok": false, "why": "the profile 'held' belongs to another seat" },
            }))
            .expect("broadcast");
        let why = waiting.await.expect("the task joins").expect_err("the attach was refused");
        assert!(why.contains("belongs to another seat"), "{why}");
    }

    /// **A lowered takeover gives its viewer up on the wire.** Both shells
    /// send this - the phone's picture is a canvas in its page, but it
    /// attaches as a viewer like the desktop's overlay, and a lower that
    /// said nothing kept its profile warm.
    #[tokio::test]
    async fn lowering_sends_the_detach() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        socket.browser_detach();
        let sent = stub.heard_until(|v| v["kind"] == "browser_detach").await;
        assert_eq!(sent["kind"], "browser_detach", "the lowered viewer says so");
    }

    /// **An attach's answer names the profile and tab it landed on**, so the
    /// page can filter frames by both rather than by a guess.
    #[tokio::test]
    async fn an_attach_answers_the_tab_it_landed_on() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        let waiting = tokio::spawn({
            let socket = socket.clone();
            async move {
                socket
                    .browser_view(
                        json!({ "org": "a", "project": "b", "label": "orchestrator" }),
                        Some(2),
                    )
                    .await
            }
        });
        let sent = stub.heard_until(|v| v["kind"] == "browser_view").await;
        assert_eq!(sent["tab"], json!(2), "the chosen tab crosses with the ask");
        let id = sent["reply_to"].as_u64().expect("the asker minted a reply id");
        stub.say
            .send(json!({
                "kind": "reply",
                "reply_to": id,
                "body": { "ok": true, "profile": "Busytools/work", "tab": 2 },
            }))
            .expect("broadcast");
        let landed = waiting.await.expect("the task joins").expect("the attach landed");
        assert_eq!(landed["profile"], json!("Busytools/work"));
        assert_eq!(landed["tab"], json!(2));
    }

    /// **A terminal attach's answer is its terminal, not a browser verdict.**
    /// The two attach families share one reply space, and parsing a terminal's
    /// `{ok:true,id}` as a browser attach is what refused every desktop
    /// terminal with "the server attached without naming the profile and tab".
    #[tokio::test]
    async fn a_terminal_attach_answers_its_terminal() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        let waiting = tokio::spawn({
            let socket = socket.clone();
            async move {
                socket
                    .terminal_view(
                        json!({ "session": { "org": "a", "project": "b", "label": "orchestrator" } }),
                        None,
                        Some(80),
                        Some(24),
                    )
                    .await
            }
        });
        let sent = stub.heard_until(|v| v["kind"] == "terminal_view").await;
        assert_eq!(sent["cols"], json!(80), "the grid crosses with the ask");
        let id = sent["reply_to"].as_u64().expect("the asker minted a reply id");
        stub.say
            .send(json!({
                "kind": "reply",
                "reply_to": id,
                "body": { "ok": true, "id": 7 },
            }))
            .expect("broadcast");
        let landed = waiting.await.expect("the task joins").expect("the terminal attached");
        assert_eq!(
            landed["ok"],
            json!(true),
            "the shell's reader checks ok before it reads the id"
        );
        assert_eq!(landed["id"], json!(7), "the answer is the terminal it attached");
    }

    /// **A terminal refusal comes back as an error carrying the server's
    /// sentence**, rather than as a success the page would draw as an attach.
    /// The server always sends a `why`, so the terminal default is not
    /// reachable from a reply and is not what this pins.
    #[tokio::test]
    async fn a_terminal_attach_answers_its_refusal_by_name() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        let waiting = tokio::spawn({
            let socket = socket.clone();
            async move {
                socket
                    .terminal_view(
                        json!({ "session": { "org": "a", "project": "b", "label": "orchestrator" } }),
                        Some(3),
                        None,
                        None,
                    )
                    .await
            }
        });
        let sent = stub.heard_until(|v| v["kind"] == "terminal_view").await;
        let id = sent["reply_to"].as_u64().expect("the asker minted a reply id");
        stub.say
            .send(json!({
                "kind": "reply",
                "reply_to": id,
                "body": { "ok": false, "why": "the terminal 3 is not this seat's" },
            }))
            .expect("broadcast");
        let why = waiting.await.expect("the task joins").expect_err("the attach was refused");
        assert!(why.contains("not this seat's"), "{why}");
    }

    /// **A strip ask carries its fields and answers through its own reply**:
    /// the tabs on success, the server's sentence on a refusal.
    #[tokio::test]
    async fn a_tab_list_answers_through_its_reply() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        let asking = tokio::spawn({
            let socket = socket.clone();
            async move {
                socket
                    .browser_tabs(json!({ "org": "a", "project": "b", "label": "orchestrator" }))
                    .await
            }
        });
        let sent = stub.heard_until(|v| v["kind"] == "browser_tabs").await;
        assert_eq!(sent["seat"]["label"], "orchestrator", "the seat crosses with the ask");
        let id = sent["reply_to"].as_u64().expect("the asker minted a reply id");
        stub.say
            .send(json!({
                "kind": "reply",
                "reply_to": id,
                "body": { "ok": true, "tabs": { "profile": "Busytools/work", "rows": [] } },
            }))
            .expect("broadcast");
        let body = asking.await.expect("the task joins").expect("the tabs");
        assert_eq!(body["tabs"]["profile"], json!("Busytools/work"));

        let refused = tokio::spawn({
            let socket = socket.clone();
            async move {
                socket
                    .browser_tabs(json!({ "org": "a", "project": "b", "label": "orchestrator" }))
                    .await
            }
        });
        let sent = stub.heard_until(|v| v["kind"] == "browser_tabs").await;
        let id = sent["reply_to"].as_u64().expect("a reply id");
        stub.say
            .send(json!({
                "kind": "reply",
                "reply_to": id,
                "body": { "ok": false, "why": "that seat has no browser profile" },
            }))
            .expect("broadcast");
        let why = refused.await.expect("the task joins").expect_err("the read was refused");
        assert!(why.contains("no browser profile"), "{why}");
    }

    /// A reply is handed to the caller that asked, by its own id.
    #[tokio::test]
    async fn hands_a_reply_to_the_caller_that_asked_by_its_own_id() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        let calling = tokio::spawn({
            let socket = socket.clone();
            async move { socket.dispatch(json!({ "prompt": {} }), true).await }
        });
        let sent = stub.heard_until(|v| v["kind"] == "command").await;
        let id = sent["reply_to"].as_u64().expect("a minted reply id");
        assert_eq!(id, 1, "the first reply id is 1, as socket.ts mints it");
        stub.say
            .send(json!({ "kind": "reply", "reply_to": id, "body": { "ok": true } }))
            .expect("broadcast");
        let body =
            calling.await.expect("the call task").expect("the call resolves").expect("a body");
        assert_eq!(body, json!({ "ok": true }));
    }

    /// A command sent over a closed connection is refused, not swallowed.
    #[tokio::test]
    async fn refuses_a_command_over_a_closed_connection() {
        let stub = stub().await;
        let (socket, mut rx) = opened(&stub);
        socket.close();
        loop {
            if let SocketEvent::Status(Status::Closed) = next_event(&mut rx).await {
                break;
            }
        }
        tokio::time::timeout(Duration::from_secs(2), socket.dispatch(json!({}), false))
            .await
            .expect("the refusal lands fast")
            .expect_err("a closed connection refuses");
    }

    /// What a command was holding is failed when the socket drops.
    #[tokio::test]
    async fn fails_what_a_command_was_holding_when_the_socket_drops() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        let calling = tokio::spawn({
            let socket = socket.clone();
            async move { socket.dispatch(json!({}), true).await }
        });
        let _ = stub.heard_until(|v| v["kind"] == "command").await;
        stub.kill.send(()).expect("the stub drops its connections");
        let why = tokio::time::timeout(Duration::from_secs(2), calling)
            .await
            .expect("the failure lands fast")
            .expect("the call task")
            .expect_err("the drop fails the call");
        assert!(why.contains("dropped"), "{why}");
    }

    /// **A dispatch taken while the socket is away is refused, not held.**
    /// The reconnect re-asks what was subscribed; a command is not something
    /// to replay, so the page is told it did not go (#2688).
    #[tokio::test]
    async fn refuses_a_dispatch_taken_while_the_socket_is_away() {
        let (sent, sent_rx) = oneshot::channel();
        let mut held = Vec::new();
        assert!(
            !apply_offline(
                Outbound::Dispatch {
                    command: json!({}),
                    reply: None,
                    sent,
                    started: None,
                    replied: None,
                },
                &mut held,
            ),
            "an offline dispatch does not end the task",
        );
        let why = sent_rx.await.expect("the page's channel is answered").expect_err("refused");
        assert_eq!(why, "the socket is not open", "the page is told why nothing went");
    }

    /// **An upload frame taken while the socket is away keeps the link's own
    /// refusal** (#3221 review): the offline queue answers `sent` without ever
    /// starting a write, and that answer is the cause - a link that is not
    /// open and may be redialling, not a connection that is closing. This
    /// goes through the production shape: `send_binary_ack` on one side, the
    /// queue's own `apply_offline` on the other.
    #[tokio::test]
    async fn an_upload_frame_taken_while_the_socket_is_away_names_the_link() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let poisoned = Arc::new(AtomicBool::new(false));
        let socket = Socket {
            tx,
            next_reply: Arc::new(AtomicU64::new(1)),
            next_ask: Arc::new(AtomicU64::new(1)),
            reply_bound: TEST_WRITE_BOUND,
            write_bound: TEST_WRITE_BOUND,
            crossing_slack: TEST_SLACK,
            poisoned: Arc::clone(&poisoned),
        };
        let draining = tokio::spawn(async move {
            let mut held = Vec::new();
            let next = rx.recv().await.expect("the frame is posted");
            assert!(!apply_offline(next, &mut held), "an offline frame ends nothing");
        });

        let why = socket
            .send_binary_ack(vec![0; 16])
            .await
            .expect_err("a frame over a down socket is refused");
        assert_eq!(
            why, "the socket is not open",
            "the link's own state is the cause, not a closing connection",
        );
        assert!(!poisoned.load(Ordering::Relaxed), "an offline refusal is not a stalled write");
        draining.await.expect("the offline task");
    }

    /// **A frame the writer could not put on the wire is not a success.**
    ///
    /// This is the shell's half of #2688: the page's no-reply dispatch
    /// answers `Ok` only after the writer has the frame, so a write that
    /// fails must answer `Err` rather than let a caller clear state for a
    /// command nobody received.
    ///
    /// **The peer stalls rather than merely vanishing (#2907).** A peer
    /// killed a moment ago is a race: the write can still land in the
    /// kernel buffer before the reset is read, and by the evidence this
    /// half has, that write succeeded. So the peer here reads nothing and
    /// the command is a margin larger than the buffers between the two
    /// ends: the test waits until the frame's first bytes are queued on the
    /// peer (the write is now open), resets it there, and the writer's own
    /// failure is the answer. Nothing else is written on this connection in
    /// that window - the client sends no greeting and its liveness probe is
    /// 15 s out - so the first queued bytes are this frame's.
    ///
    /// **Waiting for the close first was measured and does not fit.** Once
    /// the socket has observed the reset its run loop has left the
    /// connection, so a dispatch goes through `apply_offline` and answers
    /// "the socket is not open", which is never the `did not go` this test
    /// asserts. The stall is the only shape that reaches the writer's own
    /// failure.
    #[tokio::test]
    async fn refuses_a_frame_the_writer_could_not_put_on_the_wire() {
        let mut stub = stalled_stub().await;
        let (socket, _rx) = connected(&stub).await;

        let calling = tokio::spawn({
            let socket = socket.clone();
            async move {
                socket
                    .dispatch(
                        json!({ "cancel": { "blob": "x".repeat(UNWRITABLE_FRAME_BYTES) } }),
                        false,
                    )
                    .await
            }
        });
        // The peer's own deadline starts after the handshake, so this one
        // carries slack: otherwise it expires first and the specific
        // never-primed panic below is unreachable.
        let began =
            tokio::time::timeout(FRAME_STARTED_WAIT + Duration::from_secs(1), stub.primed.recv())
                .await
                .expect("the peer answers within its own bound plus slack")
                .expect("the stub still feeding");
        assert_eq!(
            began,
            WriteBegan::Yes,
            "the peer's socket never queued the frame's first bytes"
        );
        // **The write must still be open at the reset.** A frame the
        // buffers could absorb would finish here, and the failure below
        // would then name the writer for what is really a size regression.
        settle(100).await;
        assert!(!calling.is_finished(), "the frame fit the buffers: raise UNWRITABLE_FRAME_BYTES");
        stub.kill.send(()).expect("the peer resets");

        let why = tokio::time::timeout(Duration::from_secs(2), calling)
            .await
            .expect("the refusal lands fast")
            .expect("the call task")
            .expect_err("a command the writer could not send is refused");
        assert!(why.contains("did not go"), "the write's own failure is the answer: {why}");
    }

    /// **A peer that stops reading cannot hold a write, the link, or the
    /// next take's frames for ever.** The stalled stub reads nothing and
    /// never resets, so the write stays open: unbounded, this dispatch waited
    /// indefinitely, and with it every read, probe and dispatch answer of the
    /// connection. The bound answers the caller with the refusal a failed
    /// write gives, **and the poisoned writer leaves the connection**, so the
    /// retry redials instead of a dead link drawing on behind a busy outbound
    /// queue (Ved's live report, 2026-12-02).
    #[tokio::test]
    async fn a_write_the_peer_never_reads_leaves_the_link_at_the_bound() {
        let mut stub = stalled_stub().await;
        let (socket, mut rx) = connected_with_bound(&stub, TEST_WRITE_BOUND, TEST_SLACK).await;

        let calling = tokio::spawn({
            let socket = socket.clone();
            async move {
                socket
                    .dispatch(
                        json!({ "cancel": { "blob": "x".repeat(UNWRITABLE_FRAME_BYTES) } }),
                        false,
                    )
                    .await
            }
        });
        // The write is open at the peer before the bound can land, so the
        // refusal below is the BOUND's and not a frame the buffers swallowed.
        let began =
            tokio::time::timeout(FRAME_STARTED_WAIT + Duration::from_secs(1), stub.primed.recv())
                .await
                .expect("the peer answers within its own bound plus slack")
                .expect("the stub still feeding");
        assert_eq!(
            began,
            WriteBegan::Yes,
            "the peer's socket never queued the frame's first bytes"
        );

        let why = tokio::time::timeout(Duration::from_secs(5), calling)
            .await
            .expect("the refusal lands at the bound")
            .expect("the call task")
            .expect_err("a write the peer never read is refused");
        assert!(why.contains("did not go"), "the write's own failure is the answer: {why}");

        // **And the link leaves.** The writer poisoned the connection, so the
        // loop breaks before its next frame and the retry redials; a page's
        // send behind this one is refused by name rather than queued for
        // ever.
        loop {
            match next_event(&mut rx).await {
                SocketEvent::Status(Status::Connecting) => break,
                SocketEvent::Status(Status::Open) => panic!("the poisoned link stayed open"),
                _ => {}
            }
        }
        loop {
            if let SocketEvent::Status(Status::Open) = next_event(&mut rx).await {
                break;
            }
        }
    }

    /// **An uploaded chunk the peer never reads is refused at the bound, not
    /// held.** A share upload paces itself on this answer, so a write with no
    /// caller bound left the bar at 0% with nothing to retry (#3193). The
    /// poisoned writer is what keeps the chunk from landing after the refusal.
    #[tokio::test]
    async fn an_upload_chunk_the_peer_never_reads_is_refused_at_the_bound() {
        let mut stub = stalled_stub().await;
        let (socket, _rx) = connected_with_bound(&stub, TEST_WRITE_BOUND, TEST_SLACK).await;

        let calling = tokio::spawn({
            let socket = socket.clone();
            async move { socket.send_binary_ack(vec![0; UNWRITABLE_FRAME_BYTES]).await }
        });
        // The write is open at the peer before the bound can land, so the
        // refusal below is the BOUND's and not a frame the buffers swallowed.
        let began =
            tokio::time::timeout(FRAME_STARTED_WAIT + Duration::from_secs(1), stub.primed.recv())
                .await
                .expect("the peer answers within its own bound plus slack")
                .expect("the stub still feeding");
        assert_eq!(
            began,
            WriteBegan::Yes,
            "the peer's socket never queued the chunk's first bytes"
        );

        let why = tokio::time::timeout(Duration::from_secs(5), calling)
            .await
            .expect("the refusal lands at the bound")
            .expect("the call task")
            .expect_err("a chunk the peer never read is refused");
        // The writer's own failure and the caller's bound answer the same
        // instant, and either name is the link's: what the page must not get
        // is a wait with no answer.
        assert!(
            why.contains("did not go") || why.contains("closing"),
            "the stall is answered, not held: {why}",
        );
    }

    /// **Both link-failure lines are said at a level the client keeps.**
    ///
    /// The shipped filter keeps Info for this module, so a record the capture
    /// drops is a record `forge.log` never holds - which is how the 2026-12-02
    /// stall went unseen. A drop to debug reds this test.
    #[test]
    fn a_dead_link_and_a_stalled_write_are_said_at_info() {
        let _held = crate::log_capture::capture();
        let peer: std::net::SocketAddr = "127.0.0.1:8790".parse().expect("an address");
        let slot = json!({ "org": "Busytools", "project": "forge", "label": "orchestrator" });
        let seat = shown_seat(Some(&slot));
        liveness_dead_line(Duration::from_millis(10_000), Some(peer), seat.as_deref());
        write_stalled_line(Duration::from_millis(10));
        write_failed_line("the connection was reset");
        let lines = crate::log_capture::lines();
        for expected in [
            "client_socket_liveness_dead",
            "client_socket_write_stalled",
            "client_socket_write_failed",
        ] {
            assert!(
                lines.iter().any(|line| line.contains(expected)),
                "the {expected} line is not kept by the shipping filter: {lines:?}",
            );
        }
        // **The dead line names the server and the seat.** A drop that names
        // neither cannot be tied to a connection or a seat from the shell's
        // own log, which is what the 2026-12-10 drops cost (row 16dc664b).
        let dead = lines
            .iter()
            .find(|line| line.contains("client_socket_liveness_dead"))
            .expect("the liveness line is kept");
        assert!(
            dead.contains(&peer.to_string()),
            "the dead line names the server it was dialling: {dead}",
        );
        assert!(
            dead.contains("Busytools/forge/orchestrator"),
            "the dead line names the seat the page was drawing: {dead}",
        );
    }

    /// **The seat the line prints is parsed from the page's own payload.**
    /// The page sends the bare `SessionSlot` (`org`/`project`/`label`) and
    /// clears it with null; the dead line formats through the same
    /// `SessionSlot::display` the server's `slot` field uses, so both sides
    /// name a seat identically and a payload the shell cannot read says none
    /// rather than a half-seat.
    #[test]
    fn the_shown_seat_parses_the_pages_slot() {
        let slot = json!({ "org": "Busytools", "project": "forge", "label": "orchestrator" });
        assert_eq!(
            shown_seat(Some(&slot)).as_deref(),
            Some("Busytools/forge/orchestrator"),
            "the page's slot reads as the server would print it",
        );
        assert_eq!(shown_seat(Some(&Value::Null)), None, "a cleared page shows no seat");
        assert_eq!(
            shown_seat(Some(&json!({ "org": "Busytools" }))),
            None,
            "a value that is not a slot names no seat rather than half of one",
        );
        assert_eq!(shown_seat(None), None, "no showing has been said");
    }

    /// **A slow write that finishes inside its bound is a success.** The
    /// bound is about the write, so a peer that reads late is slow, not dead.
    #[tokio::test]
    async fn a_slow_but_succeeding_write_is_not_refused() {
        let mut stub = paced_stub(Duration::from_millis(300)).await;
        // The bound is generous on purpose: a 16 MB frame's serialisation is
        // the measured 1.25 s at load, so what the test pins is that a write
        // the peer reads late still SUCCEEDS, not a tight deadline.
        let (socket, _rx) = connected_with_bound(&stub, Duration::from_secs(20), TEST_SLACK).await;

        let outcome = tokio::time::timeout(Duration::from_secs(30), async {
            socket
                .dispatch(
                    json!({ "cancel": { "blob": "x".repeat(UNWRITABLE_FRAME_BYTES) } }),
                    false,
                )
                .await
        })
        .await
        .expect("the write finishes inside its bound");
        assert!(outcome.is_ok(), "a slow write inside its bound succeeds: {outcome:?}");

        // And the frame reached the peer as the command it was.
        let heard = stub.heard_until(|v| v["kind"] == "command").await;
        assert_eq!(heard["kind"], "command");
    }

    /// **A frame still queued is not late.** Slow writes in front of it take
    /// longer than its own write bound; timed from the post, the caller would
    /// be refused as `did not go` before its write began, and the page's
    /// retry could then deliver the prompt twice once the queue drained.
    /// Timed from its own write, it waits and goes.
    #[tokio::test]
    async fn a_dispatch_queued_behind_slow_writes_is_not_refused_for_the_wait() {
        let stub = paced_stub(Duration::from_millis(400)).await;
        let (socket, _rx) = connected_with_bound(&stub, Duration::from_secs(1), TEST_SLACK).await;

        // Slow writes queued ahead of the caller, and together longer than
        // the caller's whole from-post bound: six paced 400 ms writes are
        // 2.4 s against the pre-fix `write_bound + 1 s`, so a from-post clock
        // would refuse this dispatch before its own write began.
        for _ in 0..6 {
            let _ = socket.tx.send(Outbound::Binary(vec![0; UNWRITABLE_FRAME_BYTES]));
        }
        let outcome = tokio::time::timeout(Duration::from_secs(20), async {
            socket.dispatch(json!({ "cancel": {} }), false).await
        })
        .await
        .expect("the queued dispatch answers");
        assert!(outcome.is_ok(), "a frame queued is not a frame late: {outcome:?}");
    }

    /// **An upload chunk queued behind slow writes is not late either.** The
    /// frames ahead of it outlast its own write bound; timed from the post,
    /// the caller would refuse it as `did not go` and poison the link while
    /// it was still inside its own bound. Timed from its own write, it waits
    /// and goes (#3193 review).
    #[tokio::test]
    async fn an_upload_chunk_queued_behind_slow_writes_is_not_refused_for_the_wait() {
        let stub = paced_stub(Duration::from_millis(400)).await;
        let (socket, _rx) = connected_with_bound(&stub, Duration::from_secs(1), TEST_SLACK).await;

        for _ in 0..6 {
            let _ = socket.tx.send(Outbound::Binary(vec![0; UNWRITABLE_FRAME_BYTES]));
        }
        let outcome = tokio::time::timeout(Duration::from_secs(20), async {
            socket.send_binary_ack(vec![0; UNWRITABLE_FRAME_BYTES]).await
        })
        .await
        .expect("the queued chunk answers");
        assert!(outcome.is_ok(), "a chunk queued is not a chunk late: {outcome:?}");
    }

    /// **The caller's own clock is the last answer for a begun chunk.** The
    /// writer starting the frame and then never answering it is the wedge
    /// nothing else can surface: the caller's bound answers `did not go` and
    /// poisons the link, rather than holding the upload for ever. Removing
    /// the caller's timeout hangs this test.
    #[tokio::test]
    async fn a_chunk_the_writer_starts_and_never_answers_is_refused_at_its_bound() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let poisoned = Arc::new(AtomicBool::new(false));
        let socket = Socket {
            tx,
            next_reply: Arc::new(AtomicU64::new(1)),
            next_ask: Arc::new(AtomicU64::new(1)),
            reply_bound: TEST_WRITE_BOUND,
            write_bound: TEST_WRITE_BOUND,
            crossing_slack: TEST_SLACK,
            poisoned: Arc::clone(&poisoned),
        };

        let calling = tokio::spawn({
            let socket = socket.clone();
            async move { socket.send_binary_ack(vec![0; 16]).await }
        });
        let queued = rx.recv().await.expect("the chunk was posted");
        let Outbound::BinaryAck { started, .. } = queued else {
            panic!("a chunk was posted as itself");
        };
        started
            .expect("the caller waits for the write's start")
            .send(())
            .expect("the caller is listening");

        let why = tokio::time::timeout(Duration::from_secs(5), calling)
            .await
            .expect("the caller's bound is the only answer")
            .expect("the call task")
            .expect_err("a chunk the writer never answers is refused");
        assert!(why.contains("did not go"), "the caller's refusal is the answer: {why}");
        assert!(poisoned.load(Ordering::Relaxed), "the caller poisons the link it gave up on");
    }

    /// A sink that takes anything and forgets it, for the writer's own rules.
    struct Discard;

    impl futures_util::Sink<Message> for Discard {
        type Error = tokio_tungstenite::tungstenite::Error;

        fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn start_send(self: Pin<&mut Self>, _: Message) -> Result<(), Self::Error> {
            Ok(())
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
    }

    /// **An already-poisoned writer writes nothing.** The guard is what keeps
    /// a failing link from answering "on its way" while the loop is leaving.
    #[tokio::test]
    async fn a_poisoned_writer_refuses_without_touching_the_sink() {
        let poisoned = Arc::new(AtomicBool::new(true));
        let mut writer = BoundedWriter::new(Discard, Arc::clone(&poisoned), Duration::from_secs(1));
        assert!(matches!(
            writer.send(Message::Text("a frame".to_owned().into())).await,
            Err(WriteFailed::Closed),
        ));
    }

    /// **The client's write bound is the server's own figure.** A shorter one
    /// would call a server mid-frame dead; a longer one would wait on a link
    /// the server has already abandoned.
    #[test]
    fn the_write_bound_is_the_servers() {
        assert_eq!(WRITE_BOUND, Duration::from_secs(60));
    }

    /// **The arm helpers name what failed, at a level the client keeps.**
    #[test]
    fn an_arm_failure_is_named_at_info() {
        let _held = crate::log_capture::capture();
        frame_not_sent_line("more");
        let lines = crate::log_capture::lines();
        assert!(
            lines
                .iter()
                .any(|line| line.contains("client_socket_frame_not_sent") && line.contains("more")),
            "the frame is not named by the shipping filter: {lines:?}",
        );
        assert_eq!(frame_refusal(&AtomicBool::new(false)), FRAME_DID_NOT_GO);
        assert_eq!(frame_refusal(&AtomicBool::new(true)), GONE_CLOSING);
    }

    /// **An arm whose write fails says which frame it was.** The dictation
    /// frame stands for the family: the writer's line names the cause, and
    /// this one names the frame that never went.
    ///
    /// A multi-thread runtime on purpose: the capture's gate is held for the
    /// whole test (it serialises captures), so this thread waits with a
    /// blocking sleep while the connection's own task runs on another.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_frame_an_arm_cannot_send_is_named_in_the_log() {
        let stub = stalled_stub().await;
        let (socket, _rx) = connected_with_bound(&stub, TEST_WRITE_BOUND, TEST_SLACK).await;

        let _held = crate::log_capture::capture();
        let _ = socket.tx.send(Outbound::Binary(vec![0; UNWRITABLE_FRAME_BYTES]));
        let real = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let lines = crate::log_capture::lines();
            if lines.iter().any(|line| {
                line.contains("client_socket_frame_not_sent") && line.contains("dictate_frame")
            }) {
                break;
            }
            assert!(std::time::Instant::now() < real, "the arm's line never came: {lines:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A reconnect re-asks every held subscription once, with the flags it
    /// declared - the role's whole survival depends on this.
    #[tokio::test]
    async fn re_asks_every_held_subscription_after_a_drop() {
        let mut stub = stub().await;
        let (socket, mut rx) = connected(&stub).await;
        socket.subscribe(json!("home"), true, false);
        let first = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(first["what"], json!("home"));
        // Drop the connection under the socket; the listener lives on, so the
        // reconnect lands and its re-ask is what this reads.
        stub.kill.send(()).expect("the stub drops its connections");
        loop {
            if let SocketEvent::Status(Status::Connecting) = next_event(&mut rx).await {
                break;
            }
        }
        let again = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(again["what"], json!("home"));
        assert_eq!(again["answering"], true, "the declaration is carried, not defaulted");
    }

    /// **A seat's own asks carry the review scope.** A seat is never re-asked
    /// by a resume (the page re-attaches it, so the flag would mean nothing
    /// there), which leaves the two frames a page really sends for a seat: its
    /// open and a relist. A frame that dropped the scope would turn a review
    /// page's read into an ordinary record.
    #[tokio::test]
    async fn a_seat_frame_carries_the_review_scope() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        let seat =
            json!({ "session": { "org": "TestOrg", "project": "proj", "label": "orchestrator" } });

        socket.subscribe(seat.clone(), false, true);
        let opened = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(opened["what"], seat, "the seat's open went");
        assert_eq!(opened["review"], json!(true), "carrying the page's own read");

        socket.relist(seat, false, false);
        let relisted = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(relisted["review"], json!(false), "and a relist's own scope wins");
    }

    /// **A seat is the page's own to re-open after a drop.** The subscription
    /// the page left behind is not re-asked by this half; the shown seat is
    /// re-attached by the page's own `relist`, and the rest wait for a click.
    #[tokio::test]
    async fn a_reconnect_re_asks_a_subject_but_never_a_seat() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        socket.subscribe(json!("home"), true, false);
        socket.subscribe(
            json!({ "session": { "org": "TestOrg", "project": "proj", "label": "orchestrator" } }),
            true,
            false,
        );
        let _ = stub.heard_until(|v| v["kind"] == "subscribe" && v["what"] == json!("home")).await;
        let _ = stub
            .heard_until(|v| {
                v["kind"] == "subscribe" && v["what"]["session"]["label"] == "orchestrator"
            })
            .await;

        stub.kill.send(()).expect("the stub drops its connections");
        let again = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(again["what"], json!("home"), "the reconnect stopped re-asking a subject");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), stub.heard.recv()).await.is_err(),
            "a seat re-attached itself on resume instead of waiting for a click",
        );
    }

    /// **A relist asks once and adds no reader**, which is what keeps the
    /// unsubscribe count level with the server's after a resume.
    #[tokio::test]
    async fn a_relist_asks_once_without_raising_the_count() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        socket.subscribe(json!("home"), false, false);
        let _ = stub.heard_until(|v| v["kind"] == "subscribe").await;

        socket.relist(json!("home"), true, false);
        let relisted = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(relisted["what"], json!("home"));
        assert_eq!(relisted["answering"], true, "the relist's declaration rode the frame");

        // One held reader, so one re-ask: a relist that counted would ask twice.
        stub.kill.send(()).expect("the stub drops its connections");
        let _ = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), stub.heard.recv()).await.is_err(),
            "the relist raised the count, so the reconnect asked twice",
        );
    }

    /// **A seat opened while the socket was down is asked when it comes
    /// back.** Its first subscribe never went, so this is not the resume rule
    /// - only a seat that was live on the old connection is left to the page.
    #[tokio::test]
    async fn a_seat_opened_while_down_is_asked_on_reconnect() {
        let mut stub = stub().await;
        let (socket, mut rx) = connected(&stub).await;
        stub.kill.send(()).expect("the stub drops its connections");
        loop {
            if let SocketEvent::Status(Status::Connecting) = next_event(&mut rx).await {
                break;
            }
        }
        let seat = json!({ "session": { "org": "TestOrg", "project": "proj", "label": "w1" } });
        socket.subscribe(seat.clone(), true, false);

        let asked = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(asked["what"], seat, "a seat opened during the drop was never asked for");
        assert_eq!(asked["answering"], true, "with the declaration the page made");
    }

    /// **A relist on a fresh connection asks once**, starting the entry at the
    /// one reader the page's own store is: a page-driven reconnect builds a
    /// new socket, and the shown seat re-attaches into a list that is empty.
    #[tokio::test]
    async fn a_relist_on_a_fresh_connection_asks_once() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        let seat =
            json!({ "session": { "org": "TestOrg", "project": "proj", "label": "orchestrator" } });

        socket.relist(seat.clone(), true, false);
        let asked = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(asked["what"], seat, "the relist asked for the seat");
        assert_eq!(asked["answering"], true, "with the declaration the page holds");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), stub.heard.recv()).await.is_err(),
            "the relist asked more than once",
        );
    }

    /// **A showing crosses as its own frame**, `null` included: it is the
    /// wire's state assertion for the seat on screen, and "nothing of mine"
    /// is one of its states.
    #[tokio::test]
    async fn a_showing_crosses_as_its_own_frame() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        let seat = json!({ "org": "TestOrg", "project": "proj", "label": "orchestrator" });

        socket.showing(Some(seat.clone()));
        let shown = stub.heard_until(|v| v["kind"] == "showing").await;
        assert_eq!(shown["seat"], seat, "the seat rode the frame");

        socket.showing(None);
        let cleared = stub.heard_until(|v| v["kind"] == "showing").await;
        assert_eq!(cleared["seat"], Value::Null, "nothing on screen crosses as null");
    }

    /// **A vault enrolment claim crosses as its own frame**: the device id the
    /// page minted and the purpose it sealed, which is what makes a rotation
    /// reach this connection.
    #[tokio::test]
    async fn a_vault_enrolment_claim_crosses_as_its_own_frame() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;

        socket.claim_vault_enrolment(
            "0192e1c0-0000-7000-8000-0000000000cc".to_owned(),
            "vault".to_owned(),
        );
        let claim = stub.heard_until(|v| v["kind"] == "vault_enrolment_claim").await;
        assert_eq!(claim["enrolment"], "0192e1c0-0000-7000-8000-0000000000cc");
        assert_eq!(claim["purpose"], "vault");
    }

    /// **A seat released after a resume has nothing on the wire to give back**
    /// until its click re-attached it: the drop took the server's entry, and
    /// the reconnect never asked for it again.
    #[tokio::test]
    async fn an_unsubscribe_for_a_seat_the_new_connection_never_asked_is_not_sent() {
        let mut stub = stub().await;
        let (socket, mut rx) = connected(&stub).await;
        let seat = json!({ "session": { "org": "TestOrg", "project": "proj", "label": "w1" } });
        socket.subscribe(seat.clone(), true, false);
        let _ = stub.heard_until(|v| v["kind"] == "subscribe").await;

        stub.kill.send(()).expect("the stub drops its connections");
        loop {
            if let SocketEvent::Status(Status::Open) = next_event(&mut rx).await {
                break;
            }
        }
        socket.unsubscribe(seat);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), stub.heard.recv()).await.is_err(),
            "an unsubscribe went for a seat the new connection never subscribed",
        );
    }

    /// An unsubscribe drops its held entry: the reconnect that follows does
    /// not ask for it again.
    #[tokio::test]
    async fn an_unsubscribe_drops_one_held_entry() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        socket.subscribe(json!("home"), true, false);
        socket.subscribe(json!("usage"), false, false);
        let _ = stub.heard_until(|v| v["kind"] == "subscribe" && v["what"] == json!("home")).await;
        let _ = stub.heard_until(|v| v["kind"] == "subscribe" && v["what"] == json!("usage")).await;
        socket.unsubscribe(json!("home"));
        let _ = stub.heard_until(|v| v["kind"] == "unsubscribe").await;
        stub.kill.send(()).expect("the stub drops its connections");
        // The first frame the fresh connection hears is the surviving ask.
        let again = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(again["what"], json!("usage"));
    }

    /// **A snapshot answers its subscription**, so a refusal that follows
    /// pops the NEXT key and not one already answered (`socket.test.ts`
    /// pins the same three cases).
    #[tokio::test]
    async fn a_snapshot_takes_its_key_off_the_outstanding_list() {
        let mut stub = stub().await;
        let (socket, mut rx) = connected(&stub).await;
        socket.subscribe(json!("home"), true, false);
        let home =
            stub.heard_until(|v| v["kind"] == "subscribe" && v["what"] == json!("home")).await;
        stub.say
            .send(json!({ "kind": "snapshot", "subject": "home", "data": {}, "ask": home["ask"] }))
            .expect("the stub answers");
        // The answer really landed before the second ask goes out.
        let _ = event_of(&mut rx, "message").await;
        socket.subscribe(
            json!({ "session": { "org": "a", "project": "b", "label": "orchestrator" } }),
            true,
            false,
        );
        let seat = stub.heard_until(|v| v["kind"] == "subscribe").await;
        stub.say
            .send(json!({
                "kind": "error",
                "what": "subscribe",
                "why": "no session there",
                "ask": seat["ask"],
            }))
            .expect("the stub refuses");
        let refused = event_of(&mut rx, "refused").await;
        let SocketEvent::Refused { key, ask, .. } = refused else { unreachable!("filtered") };
        assert_eq!(
            key, "session:a\u{0}b\u{0}orchestrator",
            "the refusal lands on the ask that is really outstanding, not the answered one"
        );
        assert_eq!(
            ask,
            seat["ask"].as_u64().expect("the answered ask"),
            "and carries that ask's id"
        );
    }

    /// **A subscription the server holds twice is given back twice.** A role
    /// escalation is the ordinary way a subject gets two entries, and a set
    /// would send the first unsubscribe and swallow the second, leaving a dead
    /// seat's subscription and its work-watch hold until the connection
    /// closed.
    #[tokio::test]
    async fn an_unsubscribe_gives_back_every_entry_the_server_holds() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        socket.subscribe(json!("home"), false, false);
        socket.subscribe(json!("home"), false, false);
        let _ = stub.heard_until(|v| v["kind"] == "subscribe").await;
        let _ = stub.heard_until(|v| v["kind"] == "subscribe").await;

        socket.unsubscribe(json!("home"));
        let _ = stub.heard_until(|v| v["kind"] == "unsubscribe").await;
        socket.unsubscribe(json!("home"));
        let _ = stub.heard_until(|v| v["kind"] == "unsubscribe").await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), stub.heard.recv()).await.is_err(),
            "a third unsubscribe went for a subject held twice",
        );
    }

    /// A subject two callers hold is asked for twice on a reconnect, and one
    /// unsubscribe does not drop the entry the other caller still needs.
    /// **The count is asserted exactly** - one re-ask where two were held is
    /// the server reading a seat as half-watched (`socket.test.ts` counts
    /// frames the same way).
    #[tokio::test]
    async fn a_subject_two_callers_hold_is_asked_for_twice() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        socket.subscribe(json!("home"), true, false);
        socket.subscribe(json!("home"), true, false);
        // Both went out, in order.
        let _ = stub.heard_until(|v| v["kind"] == "subscribe").await;
        let _ = stub.heard_until(|v| v["kind"] == "subscribe").await;
        // The first drop: BOTH open subscriptions are re-asked.
        stub.kill.send(()).expect("the stub drops its connections");
        let _ = stub.heard_until(|v| v["kind"] == "subscribe").await;
        let second = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(second["what"], json!("home"), "the second ask is the same subject");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), stub.heard.recv()).await.is_err(),
            "exactly two, not three: the count is what the server was told"
        );
        // One caller leaves: the entry survives with a count of one.
        socket.unsubscribe(json!("home"));
        let _ = stub.heard_until(|v| v["kind"] == "unsubscribe").await;
        stub.kill.send(()).expect("the stub drops its connections");
        let re_asked = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(re_asked["what"], json!("home"), "the survivor is re-asked");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), stub.heard.recv()).await.is_err(),
            "and only once"
        );
        // The second caller leaves: now the entry goes with it, and the next
        // reconnect asks for nothing.
        socket.unsubscribe(json!("home"));
        let _ = stub.heard_until(|v| v["kind"] == "unsubscribe").await;
        stub.kill.send(()).expect("the stub drops its connections");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), stub.heard.recv()).await.is_err(),
            "the last unsubscribe dropped the entry, so nothing is re-asked"
        );
    }

    /// **A subscribe made while the socket is down is asked ONCE at the
    /// connect.** The disconnected wait holds it and the reconnect's re-ask
    /// sends it - queuing its key in both places left a phantom outstanding
    /// entry, and a later refusal would land on the phantom while the real
    /// seat kept reading as loading.
    #[tokio::test]
    async fn a_subscribe_made_while_down_is_asked_once_at_the_connect() {
        let mut stub = stub().await;
        let (socket, mut rx) = connected(&stub).await;
        stub.kill.send(()).expect("the stub drops its connections");
        // The drop is seen, and the retry window is where the subscribe
        // lands - "made while down" as the bridge can really meet it.
        loop {
            if let SocketEvent::Status(Status::Connecting) = next_event(&mut rx).await {
                break;
            }
        }
        socket.subscribe(json!("home"), true, false);
        // The reconnect's re-ask is the ONE frame: the hold queued the
        // subscription, not an outstanding key as well.
        let ask = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), stub.heard.recv()).await.is_err(),
            "one frame, not one from the hold and one from the re-ask"
        );
        // The snapshot answers it; the refusal that follows has nothing to
        // attribute to and must NOT read as a refused subscribe.
        stub.say
            .send(json!({ "kind": "snapshot", "subject": "home", "data": {}, "ask": ask["ask"] }))
            .expect("the stub answers");
        let _ = event_of(&mut rx, "message").await;
        stub.say
            .send(json!({ "kind": "error", "what": "subscribe", "why": "nothing outstanding" }))
            .expect("the stub refuses");
        let refused = tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                if let SocketEvent::Refused { .. } = next_event(&mut rx).await {
                    return true;
                }
            }
        })
        .await;
        assert!(refused.is_err(), "no subscribe was outstanding, so nothing is attributed");
    }

    /// **An ask-less `client_message` refusal attributes to the oldest
    /// WRITTEN ask, not the smallest id.** A subscribe queued during the dial
    /// window carries an id minted before the reconnect's re-ask loop runs, so
    /// the re-ask is written first with the larger id; the refusal belongs to
    /// the re-ask's key.
    #[tokio::test]
    async fn a_client_message_refusal_attributes_to_the_oldest_written_ask() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let addr = listener.local_addr().expect("the bound address");
        let (dialing_tx, dialing_rx) = tokio::sync::oneshot::channel::<()>();
        let (go_tx, go_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            // First connection: handshake, read the held subscribe, then drop.
            let (stream, _) = listener.accept().await.expect("the first connection");
            let ws = tokio_tungstenite::accept_async(stream).await.expect("first handshake");
            let (writer, mut reader) = ws.split();
            loop {
                match reader.next().await {
                    Some(Ok(Message::Text(text))) => {
                        let value: Value = serde_json::from_str(&text).expect("json frame");
                        if value["kind"] == json!("subscribe") {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                    other => panic!("the first connection ended before a subscribe: {other:?}"),
                }
            }
            drop(writer);
            drop(reader);

            // Second connection: accept the TCP leg and hold the handshake
            // while the test queues its ask, then finish it.
            let (stream, _) = listener.accept().await.expect("the second connection");
            let _ = dialing_tx.send(());
            go_rx.await.expect("the test queued the ask");
            let ws = tokio_tungstenite::accept_async(stream).await.expect("second handshake");
            let (mut writer, mut reader) = ws.split();
            let mut heard = Vec::new();
            while heard.len() < 2 {
                match reader.next().await {
                    Some(Ok(Message::Text(text))) => {
                        let value: Value = serde_json::from_str(&text).expect("json frame");
                        if value["kind"] == json!("subscribe") {
                            heard.push(value);
                        }
                    }
                    Some(Ok(_)) => {}
                    other => panic!("the second connection ended early: {other:?}"),
                }
            }
            writer
                .send(Message::Text(
                    json!({ "kind": "error", "what": "client_message", "why": "unknown" })
                        .to_string()
                        .into(),
                ))
                .await
                .expect("the refusal went");
            // Keep the link open until the client reads the refusal.
            tokio::time::sleep(Duration::from_millis(500)).await;
            heard
        });

        let (tx, mut rx) = mpsc::unbounded_channel();
        let socket = Socket::open_with_frames(
            format!("ws://{addr}/socket"),
            tx,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        );
        loop {
            if let SocketEvent::Status(Status::Open) = next_event(&mut rx).await {
                break;
            }
        }
        socket.subscribe(json!("home"), true, false);
        // The first connection is still open until the server drops it after
        // reading the subscribe; wait for the second dial to reach its
        // handshake.
        dialing_rx.await.expect("the reconnect dialled");
        socket.subscribe(json!("usage"), true, false);
        go_tx.send(()).expect("complete the handshake");

        match event_of(&mut rx, "refused").await {
            SocketEvent::Refused { key, ask, .. } => {
                assert_eq!(key, "home", "the refusal belongs to the frame written first");
                assert_eq!(ask, 3, "the re-ask's id, not the queued smaller one");
            }
            other => panic!("a refusal expected, got {other:?}"),
        }
        let heard = server.await.expect("the server task joins");
        assert_eq!(heard[0]["what"], json!("home"), "the re-ask was written first: {heard:?}");
        assert_eq!(heard[0]["ask"], json!(3));
        assert_eq!(heard[1]["what"], json!("usage"), "the queued ask was written after: {heard:?}");
        assert_eq!(heard[1]["ask"], json!(2));
    }

    /// A close of our own making fails what a command was holding with ITS
    /// wording, not the drop's: `socket.ts` tells the two apart, and a
    /// caller that reads "the socket dropped" learns the wrong thing.
    #[tokio::test]
    async fn an_own_close_says_the_connection_was_closed() {
        let mut stub = stub().await;
        let (socket, _rx) = connected(&stub).await;
        // A reply-carrying command: the answer rides a reply, so a close
        // that beats it is what the caller reads.
        let waiting = tokio::spawn({
            let socket = socket.clone();
            async move { socket.dispatch(json!({ "spawn_thread": {} }), true).await }
        });
        // **The frame really on the wire** before the close lands on it -
        // awaiting the stub's own read, not a sleep whose margin is a coin
        // flip under load.
        let _ = stub.heard_until(|v| v["kind"] == "command").await;
        socket.close();
        match waiting.await.expect("the task joins") {
            Err(why) => assert_eq!(why, "the connection was closed"),
            Ok(_) => panic!("a command whose reply died is answered with the reason"),
        }
    }

    /// **One snapshot answers ONE of a subject's asks**, not all of them: a
    /// subject two callers hold has two outstanding keys, and a refusal
    /// still finds the second after the first is answered.
    #[tokio::test]
    async fn one_snapshot_answers_one_of_a_subjects_asks() {
        let mut stub = stub().await;
        let (socket, mut rx) = connected(&stub).await;
        socket.subscribe(json!("home"), true, false);
        socket.subscribe(json!("home"), true, false);
        let first = stub.heard_until(|v| v["kind"] == "subscribe").await;
        let second = stub.heard_until(|v| v["kind"] == "subscribe").await;
        assert_eq!(first["ask"], json!(1), "the first ask is 1");
        assert_eq!(second["ask"], json!(2), "the second is 2");
        stub.say
            .send(json!({ "kind": "snapshot", "subject": "home", "data": {}, "ask": 1 }))
            .expect("the answer");
        let _ = event_of(&mut rx, "message").await;
        // The second ask is still owed, so a refusal lands on it...
        stub.say
            .send(json!({ "kind": "error", "what": "subscribe", "why": "still owed", "ask": 2 }))
            .expect("the refusal");
        let refused = event_of(&mut rx, "refused").await;
        let SocketEvent::Refused { key, ask, .. } = refused else { unreachable!("filtered") };
        assert_eq!(key, "home", "the second ask was still outstanding");
        assert_eq!(ask, 2, "attributed by the echoed ask");
        // ...and the one after that has nothing left to attribute to.
        stub.say
            .send(json!({ "kind": "error", "what": "subscribe", "why": "nothing" }))
            .expect("the refusal");
        let seen = event_of(&mut rx, "message").await;
        let SocketEvent::Message { value, .. } = seen else { unreachable!("filtered") };
        assert_eq!(value["what"], "subscribe", "nothing outstanding reads as a plain frame");
    }

    /// **A reply the server never sends is not a caller parked forever.** An
    /// older server answers a command it does not know with an `error` frame
    /// that names no reply, so nothing resolves the pending oneshot; the
    /// dispatch gives up on its own bound instead of waiting for the socket
    /// to drop.
    #[tokio::test]
    async fn a_dispatch_whose_reply_never_comes_gives_up_on_its_bound() {
        let mut stub = stub().await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let socket = Socket::open_with_reply_bound(
            stub.url.clone(),
            tx,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
            Arc::new(|_| {}),
            Duration::from_millis(50),
        );
        loop {
            if let SocketEvent::Status(Status::Open) = next_event(&mut rx).await {
                break;
            }
        }
        let waiting = tokio::spawn({
            let socket = socket.clone();
            async move {
                socket
                    .dispatch(
                        json!({ "spawn_thread": { "project_key": "proj", "label": "w1" } }),
                        true,
                    )
                    .await
            }
        });
        let _ = stub.heard_until(|v| v["kind"] == "command").await;
        // The version-skew refusal, exactly as an older server writes it: it
        // names no reply, because the frame it could not read named none to it.
        stub.say
            .send(json!({
                "kind": "error",
                "what": "client_message",
                "why": "that is not a message this server knows",
                "seat": null,
                "dispatch_id": null,
            }))
            .expect("the refusal");
        let why = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .expect("the dispatch gives up on its own bound")
            .expect("the task joins")
            .expect_err("no reply was sent");
        assert!(why.contains("did not answer"), "{why}");
    }

    /// **A despawn is exempt from the bound.** Its server path removes a
    /// worktree and reaps a branch before it answers, and that removal can
    /// run for minutes (#1922 measured 5-23 s, #1113 minutes); a bound would
    /// report a failure while the server is still deleting, and the retry
    /// would meet a tree that is going away.
    #[tokio::test]
    async fn a_despawn_whose_reply_never_comes_is_not_bounded() {
        let mut stub = stub().await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let socket = Socket::open_with_reply_bound(
            stub.url.clone(),
            tx,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
            Arc::new(|_| {}),
            Duration::from_millis(50),
        );
        loop {
            if let SocketEvent::Status(Status::Open) = next_event(&mut rx).await {
                break;
            }
        }
        let mut waiting = tokio::spawn({
            let socket = socket.clone();
            async move {
                socket
                    .dispatch(
                        json!({ "despawn_thread": { "project_key": "proj", "label": "w1" } }),
                        true,
                    )
                    .await
            }
        });
        let sent = stub.heard_until(|v| v["kind"] == "command").await;
        let id = sent["reply_to"].as_u64().expect("a reply id");
        // Several times the injected bound: the dispatch must still be
        // waiting, because a despawn has no honest finite bound.
        assert!(
            tokio::time::timeout(Duration::from_millis(200), &mut waiting).await.is_err(),
            "the despawn waits past the reply bound"
        );
        // And its reply still finds the caller.
        stub.say
            .send(json!({ "kind": "reply", "reply_to": id, "body": "gone" }))
            .expect("the reply");
        let body = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .expect("the reply resolves the dispatch")
            .expect("the task joins")
            .expect("the dispatch resolves");
        assert_eq!(body, Some(json!("gone")));
    }

    /// Answer every probe the client sends, from a task of its own: a stub
    /// that reads and replies is what a live link looks like from here.
    fn answer_probes(stub: &Stub) -> tokio::task::JoinHandle<()> {
        let mut spoken = stub.spoken.subscribe();
        let say = stub.say.clone();
        tokio::spawn(async move {
            while let Ok(frame) = spoken.recv().await {
                if frame.get("kind").and_then(Value::as_str) == Some("ping") {
                    let _ = say.send(json!({ "kind": "pong" }));
                }
            }
        })
    }

    /// Releases the capture gate's holder thread however its test ends, a
    /// panic included, so a failed run cannot strand the gate.
    struct ReleaseCapture(std::sync::mpsc::Sender<()>);

    impl Drop for ReleaseCapture {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    /// **A probe nobody answers ends the connection, and the retry redials.**
    /// A half-open socket gives no other evidence: the stub accepts and reads
    /// but never answers, which is exactly what a peer behind a dead link
    /// looks like from here.
    #[tokio::test(start_paused = true)]
    async fn an_unanswered_probe_drops_the_connection_and_redials() {
        // **The dead line is the repair for an unattributable drop** (row
        // 16dc664b), so this test reads the line the run loop wrote: the
        // server it dialled and the seat the page showed.
        //
        // **The capture gate is held by a helper thread**, not by this async
        // task: the gate serialises capture tests against each other clearing
        // the buffer, and its std guard cannot be held across this test's
        // paused-time awaits. The helper blocks on a std channel, never an
        // executor thread, and exits when the release below drops.
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _held = crate::log_capture::capture();
            let _ = ready_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(60));
        });
        let release = ReleaseCapture(release_tx);
        ready_rx.recv().expect("the capture gate is held");
        let mut stub = stub().await;
        let peer = stub
            .url
            .trim_start_matches("ws://")
            .split('/')
            .next()
            .expect("the stub's address")
            .to_owned();
        let (socket, mut rx) = connected_paused(&stub).await;
        // The page states the seat it draws, as the real page does - twice,
        // because a switch is the normal case and the cache must be
        // last-wins: a first-wins cache would name the seat the page left at
        // exactly the drop this line exists to explain.
        let first = json!({ "org": "Busytools", "project": "forge", "label": "previous" });
        socket.showing(Some(first));
        let _left = stub
            .heard_until_paused(|frame| {
                frame["kind"] == "showing" && frame["seat"]["label"] == "previous"
            })
            .await;
        let seat = json!({ "org": "Busytools", "project": "forge", "label": "orchestrator" });
        socket.showing(Some(seat));
        let shown = stub
            .heard_until_paused(|frame| {
                frame["kind"] == "showing" && frame["seat"]["label"] == "orchestrator"
            })
            .await;
        assert_eq!(shown["seat"]["label"], "orchestrator", "the showing reached the wire");

        // The quiet earns a probe, and the probe is watched going out before
        // the link is called dead.
        tokio::time::advance(LIVENESS_EVERY).await;
        let probe = stub.heard_until_paused(|frame| frame["kind"] == "ping").await;
        assert_eq!(probe["kind"], "ping", "the quiet is what earns the probe");

        // Nobody answers it, so the deadline is the evidence.
        tokio::time::advance(LIVENESS_DEAD).await;
        loop {
            match next_event_paused(&mut rx, "the unanswered probe reports the drop").await {
                SocketEvent::Status(Status::Connecting) => break,
                SocketEvent::Status(Status::Open) => panic!("a live link was called dead"),
                _ => {}
            }
        }

        // **The line names the server and the seat** (row 9ac4cf0c): the drop
        // joins the server's own connection from the shell log alone.
        let lines = crate::log_capture::lines();
        let dead = lines
            .iter()
            .find(|line| line.contains("client_socket_liveness_dead") && line.contains(&peer))
            .unwrap_or_else(|| panic!("no dead line for {peer}; caught: {lines:?}"));
        assert!(
            dead.contains("Busytools/forge/orchestrator"),
            "the dead line names the seat the page showed: {dead}",
        );
        assert!(
            !dead.contains("Busytools/forge/previous"),
            "the cache is last-wins: the seat the page left is not named: {dead}",
        );

        // And the drop path's retry redials rather than sitting the link out.
        tokio::time::advance(Duration::from_millis(RETRY_MS)).await;
        loop {
            if let SocketEvent::Status(Status::Open) =
                next_event_paused(&mut rx, "the retry dials again").await
            {
                break;
            }
        }

        // **The seat does not outlive its connection.** The page re-states a
        // non-null seat on open; one it left while the link was down must not
        // be named by the next death. This link shows nothing.
        tokio::time::advance(LIVENESS_EVERY).await;
        let _probe = stub.heard_until_paused(|frame| frame["kind"] == "ping").await;
        tokio::time::advance(LIVENESS_DEAD).await;
        loop {
            match next_event_paused(&mut rx, "the redialled link's probe expires too").await {
                SocketEvent::Status(Status::Connecting) => break,
                SocketEvent::Status(Status::Open) => panic!("a live link was called dead"),
                _ => {}
            }
        }
        let lines = crate::log_capture::lines();
        let deaths: Vec<&String> = lines
            .iter()
            .filter(|line| line.contains("client_socket_liveness_dead") && line.contains(&peer))
            .collect();
        let every = format!("each death of this stub's links wrote one line: {lines:?}");
        assert_eq!(deaths.len(), 2, "{every}");
        assert!(
            !deaths[1].contains("Busytools/forge/orchestrator"),
            "a seat cleared with its connection is not named by the next death: {}",
            deaths[1],
        );
        drop(release);
        holder.join().expect("the capture holder ends");
    }

    /// **An answered probe keeps the link open across spell after spell.**
    #[tokio::test(start_paused = true)]
    async fn an_answered_probe_keeps_the_connection_open() {
        let stub = stub().await;
        answer_probes(&stub);
        let (_socket, mut rx) = connected_paused(&stub).await;

        for _ in 0..3 {
            tokio::time::advance(LIVENESS_EVERY).await;
            loop {
                match next_event_paused(&mut rx, "the answered probe keeps the link open").await {
                    SocketEvent::Message { value, .. } => {
                        assert_eq!(value["kind"], "pong", "the probe is answered");
                        break;
                    }
                    SocketEvent::Status(Status::Connecting) => {
                        panic!("an answered probe was called dead");
                    }
                    _ => {}
                }
            }
            // The deadline then passes with the answer already read.
            tokio::time::advance(LIVENESS_DEAD).await;
        }
    }

    /// **The beat reports progress as `Alive`, which the page's silence line
    /// counts.** An idle desktop link carries no application frames at all -
    /// the server's WebSocket control pings are bytes tungstenite drops - so
    /// without this the page would call a perfectly healthy link quiet. The
    /// stub's text frame stands in for any inbound bytes here; a real idle
    /// link's are the server's control pings.
    #[tokio::test(start_paused = true)]
    async fn the_liveness_beat_reports_progress_as_alive() {
        let stub = stub().await;
        let (_socket, mut rx) = connected_paused(&stub).await;

        // Bytes cross inside the quiet spell, and the beat that finds them
        // says alive rather than reaching for a probe.
        stub.say.send(json!({ "kind": "pong" })).expect("the stub broadcasts");
        settle(200).await;
        tokio::time::advance(LIVENESS_EVERY).await;
        settle(200).await;

        loop {
            match next_event_paused(&mut rx, "the progress is reported as alive").await {
                SocketEvent::Alive => break,
                SocketEvent::Status(Status::Connecting) => panic!("a live link was called dead"),
                _ => {}
            }
        }
    }

    /// **Bytes in flight are reported inside the page's read bound.** A frame
    /// still crossing hands the page no message yet, and the beat's fifteen
    /// seconds is far outside the five-second bound a read is judged by; the
    /// byte counter's progress goes on its own cadence, and only while bytes
    /// move.
    #[tokio::test(start_paused = true)]
    async fn bytes_in_flight_are_reported_before_the_beat() {
        let stub = stub().await;
        let (_socket, mut rx) = connected_paused(&stub).await;
        stub.say.send(json!({ "kind": "pong" })).expect("the stub broadcasts bytes");
        settle(200).await;

        tokio::time::advance(PROGRESS_EVERY).await;
        settle(200).await;
        let mut progress = 0;
        let mut alive = false;
        while let Ok(event) = rx.try_recv() {
            match event {
                SocketEvent::Progress => progress += 1,
                SocketEvent::Alive => alive = true,
                _ => {}
            }
        }
        assert!(progress >= 1, "bytes moved without a progress report");
        assert!(!alive, "the progress report waited for the liveness beat");

        // **A still link reports nothing further**: the counter has not
        // moved since the last report, so the page's clock ages honestly.
        tokio::time::advance(PROGRESS_EVERY).await;
        settle(200).await;
        while let Ok(event) = rx.try_recv() {
            assert!(
                !matches!(event, SocketEvent::Progress),
                "a link with no bytes reported progress",
            );
        }
    }

    /// **A beat that finds nothing says nothing.** Without bytes there is no
    /// `Alive`, which is what lets the page's line go quiet when the shell's
    /// own loop stops reporting.
    #[tokio::test(start_paused = true)]
    async fn a_beat_with_no_progress_reports_no_alive() {
        let mut stub = stub().await;
        let (_socket, mut rx) = connected_paused(&stub).await;

        tokio::time::advance(LIVENESS_EVERY).await;
        // **The beat ran**: its probe is the evidence, so an `Alive` this
        // test does not find cannot be a beat that never happened.
        let probe = stub.heard_until_paused(|frame| frame["kind"] == "ping").await;
        assert_eq!(probe["kind"], "ping", "the quiet earned its probe");

        while let Ok(event) = rx.try_recv() {
            assert!(
                !matches!(event, SocketEvent::Alive),
                "a beat with no bytes at all called the page alive",
            );
        }
    }

    /// **A dial that never completes is abandoned at its bound and retried.**
    /// A peer that accepts TCP and never finishes the handshake would
    /// otherwise strand the retry loop on one dial for ever, which is this
    /// cut's failure wearing a second face.
    #[tokio::test(start_paused = true)]
    async fn a_dial_that_never_completes_is_abandoned_at_its_bound_and_retried() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let addr = listener.local_addr().expect("the bound address");
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&accepted);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { return };
                counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                // Held open, never answered: the handshake pends for ever.
                tokio::spawn(async move {
                    let _held = stream;
                    std::future::pending::<()>().await;
                });
            }
        });

        let (tx, _rx) = mpsc::unbounded_channel();
        let _socket = Socket::open_with_frames(
            format!("ws://{addr}/socket"),
            tx,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        );
        let real = std::time::Instant::now() + PAUSED_WAIT;
        while accepted.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            assert!(std::time::Instant::now() < real, "the dial reached the peer");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }

        // The bound passes with no handshake, and the retry dials again.
        tokio::time::advance(DIAL_BOUND).await;
        tokio::time::advance(Duration::from_millis(RETRY_MS)).await;
        let real = std::time::Instant::now() + PAUSED_WAIT;
        while accepted.load(std::sync::atomic::Ordering::Relaxed) < 2 {
            assert!(std::time::Instant::now() < real, "the abandoned dial is retried");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// **An expired deadline dies with the socket that earned it.** Every
    /// probe is answered, but a second later than the bound - so the first
    /// connection is called dead, and the answer that lands afterwards
    /// belongs to a socket nobody is reading. The redial's connection is a
    /// fresh lifetime, and the stale deadline must not reap it at once.
    #[tokio::test(start_paused = true)]
    async fn an_expired_deadline_dies_with_the_socket_that_earned_it() {
        let stub = stub().await;
        let mut spoken = stub.spoken.subscribe();
        let say = stub.say.clone();
        tokio::spawn(async move {
            while let Ok(frame) = spoken.recv().await {
                if frame.get("kind").and_then(Value::as_str) == Some("ping") {
                    let say = say.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(LIVENESS_DEAD + Duration::from_secs(1)).await;
                        let _ = say.send(json!({ "kind": "pong" }));
                    });
                }
            }
        });

        let (_socket, mut rx) = connected_paused(&stub).await;
        tokio::time::advance(LIVENESS_EVERY).await;
        tokio::time::advance(LIVENESS_DEAD).await;
        loop {
            if let SocketEvent::Status(Status::Connecting) =
                next_event_paused(&mut rx, "the expired deadline ends its own socket").await
            {
                break;
            }
        }

        tokio::time::advance(Duration::from_millis(RETRY_MS)).await;
        loop {
            if let SocketEvent::Status(Status::Open) =
                next_event_paused(&mut rx, "the redial opens a fresh connection").await
            {
                break;
            }
        }
        // The late answer lands now, and a carried-over deadline would have
        // reaped the fresh connection the moment it opened.
        for _ in 0..5 {
            tokio::time::advance(Duration::from_millis(100)).await;
            while let Ok(event) = rx.try_recv() {
                assert!(
                    !matches!(event, SocketEvent::Status(Status::Connecting)),
                    "a replaced socket's deadline reaped the new connection",
                );
            }
        }
    }

    /// **A probe the page asks for goes out at once**, rather than waiting
    /// out the quiet: a page returning from the background asks because its
    /// own timers slept through the spell.
    #[tokio::test(start_paused = true)]
    async fn a_probe_the_page_asks_for_goes_out_at_once() {
        let mut stub = stub().await;
        let (socket, _rx) = connected_paused(&stub).await;
        // The page asks only a server that has said it speaks the probe.
        stub.say
            .send(json!({ "kind": "greeting", "version": 20, "settings": {} }))
            .expect("the greeting lands");
        settle(200).await;
        let asked = tokio::time::Instant::now();
        socket.ping();
        let probe = stub.heard_until_paused(|frame| frame["kind"] == "ping").await;
        assert_eq!(probe["kind"], "ping", "the page's ask is the probe that went");
        // **Out of the quiet's reach.** The wait creeps the paused clock, so
        // a dropped ask would be answered by the 15 s beat instead; a probe
        // inside the spell is the page's own.
        assert!(
            asked.elapsed() < LIVENESS_EVERY,
            "the probe arrived only after the quiet earned one, so the page's ask was dropped",
        );
    }

    /// **A pre-liveness server is never probed.** Its answer would be a
    /// `client_message` refusal, and this half books one on the oldest
    /// subscribe still waiting - a healthy subject marked refused every quiet
    /// spell.
    #[tokio::test(start_paused = true)]
    async fn an_older_server_is_not_probed() {
        let mut stub = stub().await;
        let (socket, mut rx) = connected_paused(&stub).await;
        stub.say
            .send(json!({ "kind": "greeting", "version": 19, "settings": {} }))
            .expect("the greeting lands");
        settle(200).await;

        // **The page's ask is refused by the same greeting.** The timed beat
        // is only half the rule; a return asks through this arm.
        socket.ping();
        settle(200).await;
        if let Ok(frame) = stub.heard.try_recv() {
            panic!("a page ask went to a pre-liveness server: {frame}");
        }

        // The first beat sees the greeting's own bytes as progress and
        // resets; the SECOND is a whole quiet spell with nothing, which is
        // where a probe would be earned - and refused.
        tokio::time::advance(LIVENESS_EVERY).await;
        settle(200).await;
        tokio::time::advance(LIVENESS_EVERY).await;
        settle(200).await;
        tokio::time::advance(LIVENESS_DEAD).await;
        settle(200).await;

        if let Ok(frame) = stub.heard.try_recv() {
            panic!("a pre-liveness server was probed: {frame}");
        }
        while let Ok(event) = rx.try_recv() {
            assert!(
                !matches!(event, SocketEvent::Status(Status::Connecting)),
                "an older server's silence reaped it",
            );
        }
    }

    /// **The page's ask waits for a greeting.** A return can land before the
    /// greeting is read, and a pre-liveness server's refusal would be booked
    /// on a subscribe.
    #[tokio::test(start_paused = true)]
    async fn a_page_probe_before_the_greeting_is_not_sent() {
        let mut stub = stub().await;
        let (socket, _rx) = connected_paused(&stub).await;
        socket.ping();
        settle(200).await;
        if let Ok(frame) = stub.heard.try_recv() {
            panic!("a probe went before the greeting was read: {frame}");
        }
    }

    /// **Bytes that predate the page's ask are not its answer.** The counter
    /// is snapshotted with the ask, so only progress after it clears the
    /// probe - otherwise a frame that arrived earlier would satisfy the
    /// question at the next beat.
    #[tokio::test(start_paused = true)]
    async fn pre_ask_bytes_do_not_answer_a_page_probe() {
        let stub = stub().await;
        let (socket, mut rx) = connected_paused(&stub).await;
        stub.say
            .send(json!({ "kind": "greeting", "version": 20, "settings": {} }))
            .expect("the greeting lands");
        stub.say.send(json!({ "kind": "probe", "pad": "x" })).expect("a frame lands");
        settle(300).await;
        // The frames' bytes are in, and the client has read them.
        while rx.try_recv().is_ok() {}

        socket.ping();
        settle(200).await;
        tokio::time::advance(LIVENESS_DEAD).await;
        settle(200).await;

        let mut dropped = false;
        while let Ok(event) = rx.try_recv() {
            dropped |= matches!(event, SocketEvent::Status(Status::Connecting));
        }
        assert!(
            dropped,
            "bytes that predate the probe answered it, so a dead link survived the deadline",
        );
    }

    /// **A second page ask does not push the deadline out.** The ones already
    /// out stands, as the page's own deadline does.
    #[tokio::test(start_paused = true)]
    async fn a_second_page_probe_does_not_push_the_deadline() {
        let stub = stub().await;
        let (socket, mut rx) = connected_paused(&stub).await;
        stub.say
            .send(json!({ "kind": "greeting", "version": 20, "settings": {} }))
            .expect("the greeting lands");
        settle(200).await;

        socket.ping();
        settle(100).await;
        tokio::time::advance(Duration::from_secs(5)).await;
        settle(100).await;
        socket.ping();
        settle(100).await;
        tokio::time::advance(Duration::from_secs(5)).await;
        settle(200).await;

        let mut dropped = false;
        while let Ok(event) = rx.try_recv() {
            dropped |= matches!(event, SocketEvent::Status(Status::Connecting));
        }
        assert!(dropped, "the second ask pushed the first deadline out");
    }

    /// **A pong that answered the first ask keeps it answered after a second
    /// ask.** The page's probe returns early while one is out; the shell must
    /// not re-snapshot the counter, or the answer would stop counting as
    /// progress and the first deadline would reap a live link.
    #[tokio::test(start_paused = true)]
    async fn a_pong_answering_the_first_ask_survives_a_second_ask() {
        let stub = stub().await;
        let (socket, mut rx) = connected_paused(&stub).await;
        stub.say
            .send(json!({ "kind": "greeting", "version": 20, "settings": {} }))
            .expect("the greeting lands");
        settle(200).await;

        socket.ping();
        settle(200).await;
        stub.say.send(json!({ "kind": "pong" })).expect("the answer lands");
        settle(300).await;

        socket.ping();
        settle(200).await;
        tokio::time::advance(LIVENESS_DEAD).await;
        settle(200).await;

        while let Ok(event) = rx.try_recv() {
            assert!(
                !matches!(event, SocketEvent::Status(Status::Connecting)),
                "the second ask re-snapshotted the counter, so the first answer stopped counting",
            );
        }
    }

    /// **An upload's end outlives the shipping bound.** The end flushes and
    /// links every file of a share before it answers, so a 200 MB share on a
    /// phone's storage takes seconds; a timeout there would make the sheet's
    /// retry start over. Everything else keeps the shipping bound, and a
    /// despawn stays unbounded.
    #[test]
    fn the_uploads_end_gets_its_own_bound() {
        let bound = Duration::from_secs(30);
        assert_eq!(REPLY_BOUND, Duration::from_secs(10), "the shipping bound is 10 s");
        let plain = json!({ "cancel": {} });
        assert_eq!(reply_bound_for(&plain, REPLY_BOUND), Some(REPLY_BOUND));
        let end = json!({ "file_upload_end": { "key": {}, "upload_id": 1 } });
        assert_eq!(reply_bound_for(&end, bound), Some(Duration::from_secs(120)));
        let begin = json!({ "file_upload_begin": { "key": {}, "files": [] } });
        assert_eq!(reply_bound_for(&begin, bound), Some(bound));
        let despawn = json!({ "despawn_thread": {} });
        assert_eq!(reply_bound_for(&despawn, bound), None);
    }

    /// **The shipping liveness pair is the value the book states.** What the
    /// book tells a client author to expect, and the floor the server's own
    /// write bound sets for the peer that is slow rather than dead.
    #[test]
    fn the_shipping_liveness_pair_is_the_documented_pair() {
        assert_eq!(LIVENESS_EVERY, Duration::from_secs(15), "a probe after 15 s of quiet");
        assert_eq!(LIVENESS_DEAD, Duration::from_secs(10), "and 10 s without a byte in answer");
    }

    /// A stub that speaks one text frame in two halves: the first written at
    /// once, the rest only when the test says so. Nothing else is answered.
    ///
    /// **The bytes are a valid frame in progress**, which is the state a
    /// message-level deadline mistakes for silence.
    async fn partial_frame_stub(payload_len: usize, first: usize) -> (String, mpsc::Sender<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let addr = listener.local_addr().expect("the bound address");
        let (finish, mut finished) = mpsc::channel::<()>(1);
        tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else { return };
            let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else { return };
            let mut payload = String::with_capacity(payload_len + 40);
            payload.push_str("{\"kind\":\"greeting\",\"pad\":\"");
            payload.push_str(&"a".repeat(payload_len));
            payload.push_str("\"}");
            let bytes = payload.as_bytes();
            let mut frame = Vec::with_capacity(bytes.len() + 10);
            // FIN | text, and a 64-bit length: a server frame is unmasked.
            frame.push(0x81);
            frame.push(0x7f);
            frame.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
            frame.extend_from_slice(bytes);
            let socket = ws.get_mut();
            if socket.write_all(&frame[..first]).await.is_err() {
                return;
            }
            let _ = socket.flush().await;
            if finished.recv().await.is_none() {
                return;
            }
            if socket.write_all(&frame[first..]).await.is_err() {
                return;
            }
            let _ = socket.flush().await;
            std::future::pending::<()>().await;
        });
        (format!("ws://{addr}/socket"), finish)
    }

    /// **A frame still arriving is not silence.** tungstenite hands a message
    /// over only once the frame is complete, and the server may spend its
    /// whole write bound on one; a message-level deadline would reap a live
    /// peer mid-frame, redial, and re-ask the same record for ever. The byte
    /// counter is the evidence, so the partial frame keeps the link alive and
    /// the message then completes on the same connection.
    #[tokio::test(start_paused = true)]
    async fn a_slow_frame_is_not_called_dead() {
        let (url, finish) = partial_frame_stub(512 * 1024, 64 * 1024).await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let _socket =
            Socket::open_with_frames(url, tx, Arc::new(|_| {}), Arc::new(|_| {}), Arc::new(|_| {}));
        loop {
            if let SocketEvent::Status(Status::Open) =
                next_event_paused(&mut rx, "the socket opened").await
            {
                break;
            }
        }
        // The first half is on the wire; give the runtime real time to read
        // it, which is what advances the counter. The wait is real rather
        // than virtual because the socket is, and a loaded runner has held
        // I/O-adjacent work for seconds.
        settle(1_000).await;

        // Past a quiet spell, then past the deadline that follows it. The
        // settle between them is what makes the second advance reach a timer
        // the first one armed: a deadline counting messages reaps on the
        // second, while the byte counter made the first a no-op.
        tokio::time::advance(LIVENESS_EVERY).await;
        settle(200).await;
        tokio::time::advance(LIVENESS_DEAD).await;
        settle(200).await;
        while let Ok(event) = rx.try_recv() {
            assert!(
                !matches!(event, SocketEvent::Status(Status::Connecting)),
                "a frame still arriving was called silence",
            );
        }

        // The rest of the frame lands, and the message finishes on a live link.
        let _ = finish.send(()).await;
        loop {
            match next_event_paused(&mut rx, "the slow frame completes").await {
                SocketEvent::Message { value, .. } => {
                    assert_eq!(value["kind"], "greeting", "the frame completed whole");
                    break;
                }
                SocketEvent::Status(Status::Connecting) => {
                    panic!("the slow frame's connection was reaped");
                }
                _ => {}
            }
        }
    }

    /// **A frame still crossing reports progress, not a message.** The stub
    /// writes one frame in two halves; the byte counter moves with the first,
    /// so a `Progress` report is due on its own cadence while no message
    /// exists yet - the evidence the page's read bound needs to tell a
    /// crossing link from a dead one, and the reason the counter sits under
    /// the framing rather than after it.
    #[tokio::test(start_paused = true)]
    async fn a_crossing_frame_reports_progress_before_it_is_a_message() {
        let (url, finish) = partial_frame_stub(512 * 1024, 64 * 1024).await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let _socket =
            Socket::open_with_frames(url, tx, Arc::new(|_| {}), Arc::new(|_| {}), Arc::new(|_| {}));
        loop {
            match next_event_paused(&mut rx, "the socket opened").await {
                SocketEvent::Status(Status::Open) => break,
                SocketEvent::Message { .. } => panic!("a message before the frame completed"),
                _ => {}
            }
        }
        // The first half is on the wire; real time advances the counter as
        // the runtime reads it.
        settle(1_000).await;
        // **Progress is due on its own cadence, with the frame incomplete.**
        tokio::time::advance(PROGRESS_EVERY).await;
        settle(200).await;
        let mut progress = 0;
        while let Ok(event) = rx.try_recv() {
            match event {
                SocketEvent::Progress => progress += 1,
                SocketEvent::Message { .. } => panic!("a half frame was delivered as a message"),
                _ => {}
            }
        }
        assert!(progress >= 1, "bytes crossed with no progress report");

        // The rest lands, and the frame completes as one message.
        let _ = finish.send(()).await;
        loop {
            match next_event_paused(&mut rx, "the crossing frame completes").await {
                SocketEvent::Message { value, .. } => {
                    assert_eq!(value["kind"], "greeting", "the frame completed whole");
                    break;
                }
                SocketEvent::Status(Status::Connecting) => {
                    panic!("the crossing frame's connection was reaped");
                }
                _ => {}
            }
        }
    }

    /// **The byte-progress cadence sits inside the page's read bound.**
    /// The bound is the page's own `READ_BOUND_MS`; a cadence at or past it
    /// would leave a frame crossing with no stamp inside the window that
    /// judges the read, and the measured phone path would re-ask. The
    /// figure is read from `client/src/read-bound.ts` so the cross-language
    /// pair cannot drift in one half only.
    #[test]
    fn the_progress_cadence_sits_inside_the_pages_read_bound() {
        let source = include_str!("../../src/read-bound.ts");
        let declared = source
            .lines()
            .find(|line| line.trim_start().starts_with("export const READ_BOUND_MS"))
            .expect("read-bound.ts declares READ_BOUND_MS");
        // **A plain millisecond literal or nothing.** Scraping digits from
        // an expression would read `5 * 1000` as 51000 and pass; any other
        // shape fails here loudly instead.
        let literal = declared
            .split('=')
            .nth(1)
            .expect("the declaration carries its value")
            .split(';')
            .next()
            .expect("the statement ends")
            .trim();
        assert!(
            !literal.is_empty() && literal.chars().all(|c| c.is_ascii_digit() || c == '_'),
            "READ_BOUND_MS must be a plain millisecond literal",
        );
        let bound_ms: u64 =
            literal.replace('_', "").parse().expect("READ_BOUND_MS is a millisecond count");
        assert!(
            PROGRESS_EVERY < Duration::from_millis(bound_ms),
            "the progress cadence must be shorter than the page's read bound",
        );
    }
}
