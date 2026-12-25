//! What a client and this server exchange.
//!
//! Both enums are tagged on `kind`, which is added beside a message's own
//! fields rather than replacing anything, so a reader can tell what a
//! message is without knowing its shape. **The tag is the contract**:
//! adding a variant is compatible and renaming one is not.

use forge_primitives::document::DocumentKind;
use forge_primitives::git_diff::LayerState;
use forge_primitives::{ClientConfig, SessionSlot};
use forge_workspace::DictateAxes;
use forge_workspace::env::git_diff::content::FileContent;
use serde::{Deserialize, Serialize};

use super::wire::{ReviewedThreadWire, StreamVersion};
use crate::live::fleet_news;
use crate::{Command, SessionUpdate};

/// What a client can watch. A subscription names one of these and is
/// answered with that subject's snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    Home,
    /// One project's board detail: its rows, its schedules and its connector
    /// subscriptions.
    ///
    /// A subject of its own rather than fields of [`Subject::Home`] because
    /// the board is its own page's data: the home is a glance at the fleet,
    /// and carrying every project's rows made a home read about 708 KB, most
    /// of it board data a home page draws none of (#2517).
    ///
    /// **One project per subscription** (#3384): a fleet-wide read built
    /// every project's detail and walked the held seats of every project
    /// whenever a copy's content moved, which on the live fleet cost up to
    /// ~63 s and delayed every seat open behind it. A page draws one
    /// project's board, so that is what it names.
    Board {
        org: String,
        name: String,
    },
    /// Every project's closed rows: the terminal rows still in the live
    /// set followed by the archive, one read.
    ///
    /// A subject of its own because the board page draws it only when its
    /// toggle is open, and the archive grows without bound: a page that
    /// never opens the toggle should not carry the history. The page reads
    /// it once per opening and releases it with the answer; a task write
    /// that archives or restores a row is heard by the board's own store,
    /// and the next opening reads the shelf again.
    Archived,
    Session(SessionSlot),
    /// The token/cost pool, scanned on the ask.
    ///
    /// It belongs to no seat - the report is the whole session-JSONL pool,
    /// bucketed by project and model - and no update carries it: the pool
    /// changes as transcripts are written, and nothing in the stream says a
    /// transcript's tokens moved. So a subscription is answered with one scan
    /// and hears nothing after it, and a client asks again by subscribing
    /// again.
    Usage,
    /// The models page's read: whether `[dictate]` is on, the models forge
    /// runs and where their choice came from, and the speaking role's own
    /// status.
    ///
    /// Carried as a subject of its own rather than inside `Home` because
    /// the models page draws the whole read and home carries only the
    /// enabled flag, the preflight snapshot and the model directory,
    /// without the in-use rows, joins or speaking status. Unlike `Usage`
    /// it does hear updates: a catalogue landing arrives as
    /// `SessionUpdate::DictateModelsChanged` and the preflight's load
    /// signal as `SessionUpdate::DictateAvailability`.
    DictateModels,
    /// One client's dictation: the take frames of the connection that
    /// subscribed, and nothing else.
    ///
    /// **One subscription per client, not per seat.** Every seat a client
    /// visits keeps its own subscription, and every one of them grows; the
    /// dictate subscription does not, because a take belongs to the
    /// connection rather than to the seat it records for. It carries no read
    /// state - a subscribe is answered with a `null` snapshot - and hears
    /// only the five take frames (`DictateStarted`, `DictateLevel`,
    /// `DictateTranscribing`, `DictateProgress`, `DictateEnded`), still gated
    /// on the take's initiator so a second client cannot hear a take it did
    /// not start. `DictateOverrides` stays on the seat's subject, and
    /// `DictateAvailability` and `DictateModelsChanged` ride `DictateModels`.
    ///
    /// It exists so a take's phases do not queue behind a seat's bulk: the
    /// connection's writer serves this subject's frames ahead of seat frames,
    /// so a `dictate_started` does not wait out a seat snapshot in front of
    /// it.
    Dictate,
}

impl Subject {
    /// Whether an update belongs to what this subscription asked for.
    ///
    /// A session subscription is a seat, so the workspace is ASKED which seat
    /// a variant routes to rather than this matching the variants itself.
    ///
    /// A home subscription is a row per seat plus the App-level facts, and it
    /// takes the classification that already exists for the row half:
    /// [`fleet_news`], which is what the view folding this stream draws the
    /// fleet from. It is narrow on purpose - a row states a seat's lifecycle,
    /// its status and its pending state, and no row shows a word of its
    /// conversation - so a second table of variants here would both drift and
    /// hand a home subscriber every token of every seat in the fleet.
    ///
    /// **The fleet region is not the whole home.** The service status
    /// carries no slot and is not fleet news: it comes with the slot-less
    /// arm below, and without it a client would draw what it read once at
    /// subscribe for the life of the connection. The account pool is a home
    /// field too, but its announcement is also a fleet redraw, so it
    /// arrives through the first arm.
    pub fn covers(&self, update: &SessionUpdate) -> bool {
        match self {
            // **The board's own variants are not the home's.** A cron or a
            // connector set left the home's payload with the rows, so a home
            // subscriber that heard one would be asked to re-read for news its
            // snapshot cannot carry (rule 25). `TasksChanged` stays: the
            // fleet's counts are derived from the same tasks, so the home's
            // answer does carry its effect.
            //
            // **A review store write is slot-less and still not the home's.**
            // No field of the home carries a review row; only a seat's record
            // does, and the transport patches the seats the scope names.
            //
            // **Two slot-less vault frames cross for their own reader.** The
            // enrolment list and the lock state left the home read with the
            // settings page's residue, so this gate carries
            // `VaultLockChanged`/`BiometricEnrolmentsChanged` to a home
            // subscriber for forwarding only: `mark_patches` keeps them out
            // of the dirty set, and the vault consumer reads them on its own.
            Self::Home => {
                (fleet_news(update).any()
                    || (update.slot().is_none()
                        && !matches!(update, SessionUpdate::ReviewsChanged { .. })))
                    && !board_detail(update)
            }
            // The board snapshot carries ONE project's rows, crons and
            // connector sets, so the variants that move them - plus the seat
            // events a row's `stale` mark is read from - belong here, and only
            // when the project they move is this subscription's. A row's
            // time-derived marks are the page's own clock, not a frame.
            //
            // **A thread's status is routed by its own slot**, not by
            // `update.slot()`: `ThreadStatusChanged` carries no `key` and
            // [`SessionUpdate::slot`] answers `None` for it even though its
            // `status.slot` names the seat.
            Self::Board { org, name } => {
                let project = match update {
                    SessionUpdate::ThreadStatusChanged { status, .. } => Some(&status.slot),
                    _ => update.slot(),
                };
                project.is_some_and(|slot| slot.org() == org && slot.project() == name)
                    && (board_detail(update)
                        || matches!(update, SessionUpdate::TasksChanged { .. })
                        || seat_liveness(update))
            }
            // **Two subjects hear nothing.**
            //
            // The closed view, because nothing stays subscribed: a client
            // asks once per opening of its toggle and releases the subject
            // with the answer; a task write that archives or restores a row
            // reaches that page through the board's own store, and the next
            // opening reads the shelf again.
            //
            // The token pool, because nothing carries it: its snapshot is a
            // scan, and a transcript's tokens moving is not an update any
            // variant announces.
            Self::Archived | Self::Usage => false,
            // **A take is not the seat's.** The take family (`DictateStarted`,
            // `DictateLevel`, `DictateTranscribing`, `DictateProgress`,
            // `DictateEnded`) names the seat it records for, so the slot test
            // alone would keep carrying it here; it belongs to the
            // connection's dictate subscription, where the take can be served
            // ahead of the seat's bulk. `DictateOverrides` is not a take frame
            // and stays on the seat.
            Self::Session(seat) => update.slot() == Some(seat) && !is_dictate(update),
            // The take family, gated on its initiator by the connection's own
            // routing: another client's take is not this subscription's.
            Self::Dictate => is_dictate(update),
            // The check's own landing, and the load's signal: a page open
            // during a first 3 GB download hears models finished loading
            // through `DictateAvailability` and is patched, so its state
            // chips are not stuck on `pending` until the next check. The
            // feed belongs to no seat, so nothing else reaches here.
            Self::DictateModels => matches!(
                update,
                SessionUpdate::DictateModelsChanged { .. } | SessionUpdate::DictateAvailability
            ),
        }
    }
}

/// Whether an update is one of a take's own news.
///
/// The family that rides [`Subject::Dictate`]: a take's start, its meter,
/// its phases and the end that settles it. The seat a take records for hears
/// none of them.
pub fn is_dictate(update: &SessionUpdate) -> bool {
    update.is_take()
}

/// Whether this update is a seal: written after the frames already held
/// and before later bulk, with a take's frame held back while its write
/// is still owed.
///
/// **The client's record replacement set is two of these** (`REPLACES` in
/// `client/src/session/apply.ts`: `connected`, `session_replaced`).
/// `spawning` stays in this ordering set: the client treats it as an
/// ignored announcement rather than a wipe.
///
/// **A seal keeps its emission order with the seat's bulk.** Written ahead of
/// frames already queued, the old run's frames would arrive after the wipe
/// and read as a hole in the new run. The connection asks this to write a
/// seal onto the bulk queue as soon as it lands - after the frames already
/// held - and to hold a take's frame back while that write is still owed.
pub fn is_seal(update: &SessionUpdate) -> bool {
    matches!(
        update,
        SessionUpdate::Spawning { .. }
            | SessionUpdate::Connected { .. }
            | SessionUpdate::SessionReplaced { .. }
    )
}

/// The updates whose whole effect is the board's own snapshot.
///
/// Crons and connector sets moved out of the home's payload with the rows
/// (#2517), so the home must not hear them; the board carries both.
fn board_detail(update: &SessionUpdate) -> bool {
    matches!(
        update,
        SessionUpdate::CronSchedulesChanged { .. }
            | SessionUpdate::ConnectorSubscriptionsChanged { .. }
            | SessionUpdate::TaskDetail { .. }
    )
}

/// The seat events a board row's `stale` mark is read from.
///
/// `seat_is_live` reads the domain/agent registry and the thread registry,
/// and these are the frames that change either: a seat starting, connecting,
/// being replaced, releasing, failing to connect, or a thread's status
/// moving. Turn frames are not here - a task write is what moves a row's work,
/// and a page's own beat advances its clocks.
///
/// **The coverage is not exact.** A session task exiting and a worktree
/// rollback release the handle with no frame of their own, and `Spawning`
/// fires before the handle exists - so in those windows a row's mark can lag
/// until the seat's next covered frame, or until the page's beat re-reads.
fn seat_liveness(update: &SessionUpdate) -> bool {
    matches!(
        update,
        SessionUpdate::Spawning { .. }
            | SessionUpdate::Connected { .. }
            | SessionUpdate::SessionReplaced { .. }
            | SessionUpdate::Releasing { .. }
            | SessionUpdate::ConnectionFailed { .. }
            | SessionUpdate::ThreadStatusChanged { .. }
    )
}

/// Why the server pushed a whole record on a live subscription.
///
/// **A push is not an answer.** A subscribe answer carries `ask`; a pushed
/// record carries `push` and no `ask`, and a pushed record is adopted as the
/// server's current full record for the subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotPush {
    /// A sessionless subscription's session appeared: the refused
    /// subscription receives its full record on the same subscription.
    Session,
    /// A numbered `connected` or `session_replaced` frame crossed a watched seat.
    Replacement,
}

/// What a client sends.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClientMessage {
    /// A liveness probe, sent by a transport after a quiet spell and by the
    /// page on a return from the background.
    ///
    /// **Application-level rather than a WebSocket control frame**: a browser
    /// page cannot send a Ping, so control frames would leave the web build
    /// with no probe at all. Any inbound frame answers one; this exists so a
    /// quiet peer is always asked something.
    Ping,
    Subscribe {
        what: Subject,
        /// Whether this client can answer the prompts it is shown.
        ///
        /// Off unless the client says otherwise, because the browser and
        /// terminal hand-offs raise only where a view can draw them: a
        /// client counted as able to answer one it has no surface to draw
        /// would leave the call parked on a card nobody sees. A client with
        /// a dock to answer from says so here; the connection registers with
        /// the core accordingly before it forwards anything.
        ///
        /// **It is the CONNECTION's role, not the subject's.** The core keeps
        /// one role per connection and it only ever rises, so a client that
        /// can answer states it on the first subscribe it makes - usually the
        /// home - and not only while a seat it could draw is showing.
        ///
        /// **What it guards is the two viewer hand-offs.** Every update is
        /// delivered to every subscriber regardless of role, and a
        /// permission, question or tool ask parks for the person whoever is
        /// attached - a client that attaches later reads it from
        /// `pending_asks`. The role decides only whether the browser and
        /// terminal hand-off may raise: with no answerer they fail closed
        /// rather than park a tab or a keyboard nobody can take.
        #[serde(default)]
        answering: bool,
        /// The review page's own read: refresh the branch diff's base before
        /// the record is encoded, and pin the stats and content reads to the
        /// sha that refresh resolved.
        ///
        /// **Off for every other read.** The ordinary record read is the one
        /// behind every seat page and must not wait on the network; a page
        /// that draws a diff asks again with this set when it opens, so the
        /// state beside that diff belongs to the moment it was read.
        #[serde(default)]
        review: bool,
        /// The client-minted ask id: unique among the asks the client mints
        /// and strictly increasing. A fresh connection starts at 1 and keeps
        /// one counter across its automatic redials. The server treats the id
        /// opaquely and echoes it: the snapshot answering this subscribe
        /// carries it, and so does every error answering it - a refusal, a
        /// `RELEASED_BEFORE_ANSWER` and a bound refusal alike - so a client
        /// matches each answer to the ask it sent by id rather than by
        /// position.
        ask: u64,
    },
    Unsubscribe {
        what: Subject,
    },
    /// Which seat this connection has on screen, `None` when it shows none.
    ///
    /// **A state assertion, not an event**: the last one wins and repeating it
    /// is a no-op. A showing spends a seat's diamond, its failure mark and its
    /// death trace - once the seat is also subscribed, so a client that keeps
    /// every visited seat subscribed spends nothing until the reader opens
    /// one. Nothing answers it.
    Showing {
        seat: Option<SessionSlot>,
    },
    /// **This connection holds an enrolment's sealed blob.** The client names
    /// the device id it minted and the purpose it sealed, and the core checks
    /// that the row exists before trusting it. A matched claim marks the
    /// connection for `vault_rotated` - even while the session is locked -
    /// and answers with the refresh token the session holds now when it holds
    /// one, so a client holding this run's material reseals from it and one
    /// that restarted without material keeps it for its next release. A
    /// statement, not a command: a refused claim is silence, and the client's
    /// next start falls back to the password.
    VaultEnrolmentClaim {
        enrolment: String,
        purpose: String,
    },
    /// `reply_to` is set only when the client wants an answer - which is the
    /// seven commands whose reply rides a oneshot, and nothing else.
    ///
    /// Boxed because a command is 360 bytes and every other variant here is
    /// a fraction of that (clippy::large_enum_variant). Serde writes a box
    /// as the value inside it, so the wire form is unchanged.
    Command {
        command: Box<Command>,
        reply_to: Option<u64>,
    },
    More {
        conversation: SessionSlot,
        before: Option<String>,
        turns: u32,
    },
    /// The frames a seat's stream emitted between two numbers, for a client
    /// that read a gap in them.
    ///
    /// **The numbers are the seat's own**, minted as each frame crossed, so a
    /// repair folds into the client's stream exactly where the frames fell
    /// rather than reading as a second conversation. `epoch` is the occupant
    /// those numbers belong to: a seat whose occupant has changed has started
    /// counting again, and a repair across the two is refused rather than
    /// answered.
    SeatRange {
        slot: SessionSlot,
        epoch: Option<forge_primitives::SessionId>,
        from: u64,
        to: u64,
        /// The client-minted ask id, from the same client-side counter as
        /// `subscribe`'s: unique among the asks the client mints and
        /// strictly increasing. A fresh connection starts at 1 and keeps one
        /// counter across its automatic redials. The server treats the id
        /// opaquely and echoes it: the `seat_frames` answer carries it, and so
        /// does a `seat_range` error - beside the epoch this ask named.
        ask: u64,
    },
    /// One commit's own diff, for the review canvas' commit scopes.
    ///
    /// Asked on demand rather than carried on the record: a branch can
    /// hold dozens of commits, and every reader of a record would pay
    /// their content on every read for a scope only one page draws.
    CommitDiff {
        session: SessionSlot,
        sha: String,
    },
    /// Attach this connection to one of a seat's browser rows (a tab or a
    /// person window), as a viewer.
    ///
    /// `tab` is the row to view; `None` is the asking seat's current tab,
    /// else its profile's first. The answer is a `browser_view` naming the
    /// profile's wire id and the tab, then a `browser_nav_state`, then frames
    /// as they paint. Attaching again replaces what this connection was
    /// viewing.
    BrowserView {
        seat: SessionSlot,
        tab: Option<u16>,
        /// Answers the attach: `{"ok": true, "profile": <the one attached>,
        /// "tab": <the tab>}`, or `{"ok": false, "why": ...}` with the
        /// server's own words. **A raise that cannot be answered is a dark
        /// surface**, so a client that can wait sends one; the profile and tab
        /// are what the page's Done lowers.
        reply_to: Option<u64>,
    },
    /// Open the page a parked hand-off named: the same attach, addressed by
    /// the page's CDP target instead of a tab number.
    ///
    /// **A number is not an identity across a host restart.** The successor
    /// host's first tab takes number 1 again, so an ask parked through the
    /// replacement must name its page; a page that is gone is refused with
    /// the tabs that are open now.
    BrowserViewPage {
        seat: SessionSlot,
        target: String,
        /// The same answer `BrowserView` gives: the profile and tab attached,
        /// or the server's refusal.
        reply_to: Option<u64>,
    },
    /// The files a person chose for a page's dialog, or none for a dismiss.
    ///
    /// **The bytes cross base64** because the wire is JSON; the server
    /// writes them to its own temp directory and hands the host the paths,
    /// because the host reads a file's content at the moment it is answered.
    BrowserFileAnswer {
        id: u64,
        files: Vec<BrowserFileWire>,
    },
    /// Stop viewing the attached profile. **Lowering the takeover is a
    /// detach**: the idle clock counts an attached viewer as a use, and a
    /// connection that switched profiles must not leave a phantom viewer on
    /// the old one.
    BrowserDetach,
    /// Attach this connection to one of a seat's terminals, as a viewer. The
    /// answer is a `terminal_view` carrying the screen as a VT stream, then
    /// output frames as the shell writes them.
    TerminalView {
        seat: SessionSlot,
        /// The terminal id, or `None` to open the seat's terminal - creating
        /// it when the seat has none - and attach to it. **The person's door
        /// on a seat every agent has left alone.**
        #[serde(default)]
        id: Option<u16>,
        /// **The grid the client will draw on**, sent with the attach so the
        /// repaint is laid out for it: a client that attached first and
        /// resized after had to draw nothing until a second repaint arrived,
        /// which read as the screen flushing.
        #[serde(default)]
        cols: Option<u16>,
        #[serde(default)]
        rows: Option<u16>,
        /// Answers the attach: `{"ok": true, "id": <the one attached>}` or
        /// `{"ok": false, "why": ...}`. A raise that cannot be answered is a
        /// dark surface, so a client that can wait sends one.
        reply_to: Option<u64>,
    },
    /// Stop viewing the attached terminal: the idle clock and the resize
    /// arbitration both read the truth from it.
    TerminalDetach,
    /// The attached surface changed size: the PTY and the model resize.
    TerminalResize {
        seat: SessionSlot,
        id: u16,
        cols: u16,
        rows: u16,
    },
    /// Client-driven flow control, so a phone that backgrounded stops being
    /// written to rather than being dropped. A resume is answered with a
    /// fresh `terminal_view`, because the frames it missed are not replayed.
    TerminalPause {
        paused: bool,
    },
    /// Take the person's control of an attached terminal, or give it back.
    /// **One controller at a time, like the browser's role**: a take always
    /// lands, and the previous holder hears it lost the role.
    TerminalControl {
        seat: SessionSlot,
        id: u16,
        take: bool,
    },
    /// The person's close door: end the terminal's process group.
    TerminalClose {
        seat: SessionSlot,
        id: u16,
    },
    /// One input event from the controlling viewer.
    ///
    /// `seq` is the viewer's own ordering: the server drops an event at or
    /// below the last one the role carried, so a superseded gesture never
    /// lands late. The event is the gesture, not CDP - the server maps it.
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
    /// The controller's surface changed size: the page is laid out to it.
    ///
    /// `width` and `height` are the surface's DEVICE pixels - the client
    /// multiplies its CSS box by the ratio it draws at - and `scale` is that
    /// ratio, which the host gives CEF.
    BrowserResize {
        width: u32,
        height: u32,
        scale: f64,
    },
    /// The tabs of this seat's profile, for a client's strip. Answered
    /// through `reply_to` with `{"ok": true, "tabs": {
    /// "profile", "id", "up", "connected", "closing_at_ms", "rows" }}`, and
    /// then pushed as a `browser_tabs` whenever they change.
    BrowserTabs {
        seat: SessionSlot,
        reply_to: Option<u64>,
    },
    /// One document, read for a viewer's route.
    ///
    /// `path` resolves against the seat's working directory, under one of
    /// its project's configured `document_roots` entries, or under the
    /// seat's documents root (the remembered launch root when present, else
    /// the project's live derived root) - the three accepted roots in the
    /// protocol 61 shape. `reviewable` is what the hand-off asked for -
    /// the hand-off's own fact, refused on a PDF because that kind can
    /// never carry a review. Whether the DOCUMENT is reviewable is the
    /// read's own answer, not this flag's echo. The answer is a
    /// `document_read` message or an `error` naming it; those are its only
    /// two. HTML and SVG reads carry their threads' placement client-side.
    DocumentRead {
        session: SessionSlot,
        path: String,
        reviewable: bool,
    },
    /// One file's whole content at a revision, for the review page's
    /// between-hunk expansion.
    ///
    /// The record's diff carries bounded hunks, so the lines BETWEEN them
    /// are exactly what it does not carry - and only a page whose reader
    /// opened a gap needs them, which is why this is asked for on demand
    /// rather than carried on every record. `sha` names the scope's own
    /// revision: a commit's tree for a commit scope, and `None` for the
    /// seat's branch tip, which is the new side of the all-changes diff.
    /// The answer is a `file_content` message; a read that could not run
    /// answers as itself rather than as an error.
    FileContent {
        session: SessionSlot,
        path: String,
        sha: Option<String>,
    },
    /// One page's own perf records, for a client with no shell to write them.
    ///
    /// **The records stay JSON, unparsed here**: they are the page's instrument
    /// (`client/src/perf.ts`), and the server's part is the file - written
    /// beside `forge.log` so a web client produces diagnostics like the shells
    /// do. Nothing answers it; a batch that could not be written is a debug
    /// record, not the client's failure.
    ClientPerf {
        records: Vec<serde_json::Value>,
    },
    /// Start or stop tailing one call's output on this connection.
    ///
    /// **A state assertion, not a request**: set semantics per
    /// `(connection, session, call_id)`. `watch: true` starts one watch - a
    /// duplicate `true` adds nothing - that pushes the current tail, then
    /// each change, then one final tail when the call's ending frame is
    /// folded, and stops. `watch: false` stops it, and an unknown key is a
    /// no-op. Nothing answers it.
    CallOutputWatch {
        session: SessionSlot,
        call_id: String,
        watch: bool,
    },
    /// One dispatch's own transcript, read on demand for an open agent row.
    ///
    /// `dispatch` is the dispatch id (the `Task`/`Agent` call's tool-use id),
    /// `before` is the `u:<uuid>` cursor a page answered with or `None` for
    /// the newest page, and `turns` is the turn count `more` asks with,
    /// clamped to 1..=SUBSCRIBE_TURNS like a `more` ask: it sizes the sidecar
    /// row read (`turns * 150` rows), and both the store and the sidecar
    /// pages are cut under `[server] more_page_cap_kb`. Answered by a
    /// `dispatch_page`.
    Dispatch {
        conversation: SessionSlot,
        dispatch: String,
        before: Option<String>,
        turns: u32,
    },
    /// Start or stop tailing one dispatch's new frames on this connection.
    ///
    /// **A state assertion, not a request**: set semantics per
    /// `(connection, seat, dispatch)`, at most 32 watches; a duplicate `true`,
    /// an invalid seat or dispatch id, or an insert past the cap is ignored.
    /// Nothing answers it; new frames arrive as `dispatch_frame` - the
    /// dispatch's parented frames and its own task lifecycle frames too.
    WatchDispatch {
        conversation: SessionSlot,
        dispatch: String,
        watch: bool,
    },
}

/// One chosen file on the wire: its name and its bytes, base64.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserFileWire {
    pub name: String,
    pub data: String,
}

/// What the server sends.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerMessage {
    /// The answer to [`ClientMessage::Ping`], and proof the peer is reading.
    Pong,
    /// The effective config, pushed once after the greeting and again after
    /// every applied reload. Server-wide rather than seat-scoped: every
    /// connection is handed the same document, and a connection that attaches
    /// while a reload is in flight reads the current load here - which is
    /// why no settings read verb exists.
    Settings { document: forge_primitives::SettingsDocument },
    Greeting {
        version: u32,
        /// The build that sent this, in the two forms a view's own
        /// header draws. The greeting is the only thing a client is
        /// guaranteed to have before it reads or refuses anything, so a skew
        /// can name both halves from here and nowhere else.
        forge_version: String,
        forge_version_short: String,
        settings: ClientSettings,
    },
    /// A subject's whole read: its answer to a subscribe, and the only whole
    /// record a subscription is sent.
    ///
    /// **`version` is the number the record is at.** A client keeps it with
    /// the store and applies only the patch numbered `version + 1`. A patch
    /// that lands before this answer is held, and this answer seeds the
    /// store: the read is at least as new as the patch. Any other number is a
    /// gap, answered by one more whole read. A reconnect resets the store and
    /// the number together, so a patch can never apply over a base from
    /// another connection.
    Snapshot {
        subject: Subject,
        version: StreamVersion,
        data: serde_json::Value,
        /// The ask id the subscribe carried, echoed so a client matches the
        /// whole read to the ask it minted. **A wire snapshot carries exactly
        /// one of `ask` and `push`**: `ask` is a subscribe's answer, `push` is
        /// a whole record the server pushed on a live subscription.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask: Option<u64>,
        /// Why the server pushed this record, when it is not an answer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        push: Option<SnapshotPush>,
    },
    /// One subject's change: the typed patch its record's twin defines.
    ///
    /// **Only the fields that moved cross.** An absent field means unchanged,
    /// a present `null` clears an optional value, and a list field crosses as
    /// `set`/`removed` entries addressed by id. An unchanged subject sends
    /// nothing at all - there is no periodic re-send.
    ///
    /// **`version` is `None` for a seat.** A seat's stream is numbered by its
    /// own frames (`Update::seq`), so its patch is a whole-field replacement
    /// applied as it arrives rather than a number in that sequence. Every
    /// record subject carries the next number of its stream.
    Patch {
        subject: Subject,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<StreamVersion>,
        data: serde_json::Value,
    },
    /// Boxed for the same reason as a command: the update is the largest
    /// thing on this wire and every other variant is small beside it.
    Update {
        update: Box<SessionUpdate>,
        /// The number the frame's oldest update was minted under, `None` for
        /// a frame belonging to no seat, for a take frame, for a
        /// `VoiceAudio` clip, for the out-of-band `call_output` answer
        /// (`seq: null`, `span: 1`), and for the forged delivery turn
        /// (`chat_appended`, `seq: null`, `span: 0`).
        ///
        /// **A client reads the numbers to see what it missed.** Every
        /// numbered frame the workspace emits for a seat is numbered on that
        /// seat's counter, so a client that reads 5 and then 7 knows exactly
        /// one frame went missing and asks the seat for it (`seat_range`);
        /// the snapshot's `header.seq` says where a fresh reader joins. The
        /// unsequenced seat-bearing frames the workspace fanout emits are the
        /// `voice_audio` clip and the five take frames, whose wire names are
        /// `dictate_started`, `dictate_level`, `dictate_transcribing`,
        /// `dictate_progress` and `dictate_ended` - not every `dictate_*`
        /// frame: `dictate_overrides` carries a seat `key` and a seat `seq`,
        /// while `dictate_availability` and `dictate_models_changed` name no
        /// seat at all. Two further seat-bearing `None` frames are built on
        /// the connection rather than emitted by the fanout: the out-of-band
        /// `read_call_output` answer (`call_output`, `seq: null`,
        /// `span: 1`) and the forged delivery turn (`chat_appended`,
        /// `seq: null`, `span: 0`).
        ///
        /// **A take frame names a seat and is still `None`.** The take family
        /// (`DictateStarted`, `DictateLevel`, `DictateTranscribing`,
        /// `DictateProgress`, `DictateEnded`) rides the connection's `dictate`
        /// subject rather than the seat's, so it is never numbered and never
        /// enters the seat's ring. `DictateOverrides` is not a take frame: it
        /// names a seat, stays on `Subject::Session`, is numbered on the
        /// seat's counter and can be ringed. `DictateAvailability` and
        /// `DictateModelsChanged` ride `Subject::DictateModels` and are
        /// unnumbered only because they name no seat.
        ///
        /// **A voice clip names its seat and is still `None`.** It rides the
        /// seat's own subject, but its order is its own inner clip `seq`, so
        /// it never consumes a seat number and never enters the seat's ring.
        seq: Option<u64>,
        /// How many of the seat's numbers this frame stands for: 1 for a
        /// frame that is one update, and n for a run the batch folded into
        /// one - a run of token appends crosses as the single frame they
        /// draw as, and its span is what keeps the client from reading the
        /// numbers it already drew as a gap.
        ///
        /// **0 only on the turn the batch forges from a delivery**, which
        /// has no number; every other frame stands for at least one, the
        /// out-of-band `read_call_output` answer (`seq: null`, `span: 1`)
        /// included.
        span: u64,
    },
    /// A page of one conversation, in answer to `more`: turns, each with the
    /// key the server named it by and the messages it ran as - and a turn over
    /// the page's budget as several pieces of itself. Grouping a run of calls
    /// inside a turn is the client's, so the messages cross and no drawing of
    /// them does.
    Page {
        conversation: SessionSlot,
        turns: Vec<crate::transport::wire::TurnWire>,
        cursor: Option<String>,
    },
    /// The rendered turns a turn end settled, in the server's own transcript
    /// fold.
    ///
    /// **The delta that replaces the newest-page pull a turn end used to
    /// make** (rule 32: a subscription is one whole read, then updates and
    /// deltas). Sent right after the `update` carrying `turn_complete` or
    /// `turn_cancelled` for the same seat, to a connection subscribed to that
    /// seat. `turns` carries the rows the fold settled for that turn end -
    /// the rows added since the previous turn end in the server's held
    /// conversation - in the same `TurnWire` shape a page serves, with no
    /// cursor.
    ///
    /// **The delta (`reread: false`) is sent only when that turn end settled
    /// at least one rendered turn from a current held conversation**: a turn
    /// end with nothing new, a stale epoch whose replacement is coming, an
    /// unsubscribed seat, and a turn-end frame with no seat sequence number
    /// send no delta. `seq` is the seat sequence number of the turn-end
    /// `update` this frame follows.
    ///
    /// **`reread: true` with `turns` empty is the explicit re-read cue**: the
    /// server could not build the turn end's settled rows for a subscribed
    /// seat whose turn-end frame carried `seq` (it holds no current
    /// conversation for the seat, the rows added since the previous turn end
    /// were lost, the occupant moved, or the build failed, timed out or
    /// panicked); an occupant move met when catch-up fails is treated as a
    /// stale epoch and sends no cue. The client answers it with exactly one
    /// newest-page `more` (rule 32's data-loss clause). A subscribe snapshot
    /// may cross before a frame for the same turn end; clients must not wait
    /// for one.
    SettledTurns {
        slot: SessionSlot,
        turns: Vec<crate::transport::wire::TurnWire>,
        seq: u64,
        reread: bool,
    },
    /// The answer to `seat_range`: the frames numbered in `from..=to`, each
    /// with the number it was minted under, oldest first.
    ///
    /// **Answered from the seat's own window while it holds them, and from the
    /// transcript below that.** A range the window has shed comes back as the
    /// conversation's own rows numbered to END at the range's end, so a client
    /// resumes where it was reading instead of asking again for a stretch that
    /// cannot arrive. A range from another epoch, or one forge holds no seat
    /// for, is an `error` naming `seat_range`.
    SeatFrames {
        slot: SessionSlot,
        epoch: Option<forge_primitives::SessionId>,
        frames: Vec<SeatFrameWire>,
        /// The ask id the `seat_range` carried, echoed so a client matches
        /// the repaired stretch to the ask that asked for it.
        ask: u64,
    },
    /// The answer to `commit_diff`: one commit's own bounded diff, in the
    /// same layer shape the record's content read carries, so a client
    /// draws both scopes through one parse.
    ///
    /// **A `sha` git cannot read is the scan's own `scan_failed` layer, not
    /// an `error`** - the diff-viewer contract keeps a read that answered
    /// something apart from a read that could not run, and the client draws
    /// the state as itself. Only a seat forge holds no session for is an
    /// `error` naming `commit_diff`.
    CommitDiff {
        sha: String,
        files: LayerState<Vec<FileContent>>,
        /// Something was withheld for the read's budget, the flag the
        /// record's own content read carries.
        truncated: bool,
    },
    /// The answer to `file_content`: the file's lines at the revision asked
    /// for, or why the read could not run.
    ///
    /// `session`, `path` and `sha` are named back so a page holding two
    /// seats, two scopes or several files routes each answer to its own ask.
    FileContent {
        session: SessionSlot,
        path: String,
        sha: Option<String>,
        content: crate::transport::wire::FileContentWire,
    },
    /// The answer to a `Command` that carried a `reply_to`, including a
    /// refusal, so a client awaiting one is never left watching a channel
    /// that stays empty.
    Reply { reply_to: u64, body: serde_json::Value },
    /// One tab's viewer state: which viewer controls it, how many are
    /// attached, and whether the page's focused node is editable.
    ///
    /// Sent on attach and whenever one of them changes, so every viewer draws
    /// the same truth about who is driving. `id` is the profile's wire id, the
    /// same one the binary frames carry; `tab` is the tab this state is for;
    /// and `viewer` is THIS connection's own - the number `controller` names
    /// when this viewer holds the role, so a bar can say "Take control"
    /// rather than guessing. **`editable` is the phone's keyboard**: it rises
    /// while the page's focused node is one a person can type into, and drops
    /// when focus leaves it.
    BrowserView {
        id: u16,
        profile: String,
        tab: u16,
        controller: Option<u64>,
        viewers: u32,
        viewer: u64,
        editable: bool,
    },
    /// One terminal's screen, as a VT stream a client can draw, and where the
    /// byte stream continues from.
    TerminalView {
        seat: SessionSlot,
        id: u16,
        cols: u16,
        rows: u16,
        /// The last sequence the repaint reflects; the next frame carries
        /// one above it.
        seq: u32,
        /// The visible screen as a VT stream, valid UTF-8.
        screen: String,
        /// How many clients are attached.
        viewers: u32,
        /// This connection's own viewer number, so a control change can say
        /// whether the holder is this viewer.
        viewer: u64,
        /// The connection holding the person's control, `None` when the agent
        /// does.
        controller: Option<u64>,
    },
    /// Who holds a terminal's input, pushed to every viewer of it on a take
    /// or a release.
    TerminalControl { seat: SessionSlot, id: u16, controller: Option<u64> },
    /// Where the viewed tab's history sits: what the bar's arrows may do.
    BrowserNavState { id: u16, tab: u16, can_back: bool, can_forward: bool },
    /// The viewed tab's browser stopped.
    ///
    /// A host that died under a viewer is said out loud: a frozen last frame
    /// reads as a slow page, and the person has no way to tell the two apart.
    BrowserSurfaceFailed { id: u16, tab: u16, reason: String },
    /// The tabs of the viewer's profile, as a client's strip draws them.
    ///
    /// Pushed to a connection that asked with `browser_tabs`, once per change:
    /// `up` is the host process, `connected` is a driver attached to it, and
    /// `closing_at_ms` is the idle clock's deadline.
    BrowserTabs {
        id: u16,
        profile: String,
        up: bool,
        connected: bool,
        closing_at_ms: Option<u64>,
        rows: Vec<forge_primitives::browser::BrowserTabRow>,
    },
    /// A page asked for a file: the shell opens its picker and answers
    /// [`ClientMessage::BrowserFileAnswer`] under the same id. **`tab` is the
    /// tab that asked**, so a viewer is asked only for the one it is on.
    BrowserFileDialog { id: u64, tab: u16, multiple: bool },
    /// A page's download finished on the server: the shell opens its save
    /// door and writes the bytes, or says `error` and writes nothing. `tab`
    /// is the tab it started from.
    BrowserDownload {
        /// The tab the download started from. **Absent on a profile-level
        /// notice**: the backlog carries every tab's offers, so the ones it
        /// dropped may belong to any tab of the profile.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab: Option<u16>,
        name: String,
        /// The file's bytes, base64; absent when `error` says why not.
        data: Option<String>,
        error: Option<String>,
        /// Whether the offer was dropped before the viewer read it, rather
        /// than a save that failed: the shell titles the two differently.
        /// Additive and defaulted - an older client reads the loss as the
        /// refusal it already draws.
        #[serde(default)]
        dropped: bool,
        /// How many offers the backlog dropped. **The title says one loss or
        /// many from it**, so it agrees with the count in the body. Additive
        /// and absent on a save.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lost: Option<u64>,
    },
    Error {
        what: String,
        why: String,
        /// The conversation the refusal belongs to, where it belongs to one: a
        /// `more` for a seat the server could not answer names its seat, so a
        /// client holding several seats' asks drains only its own. Optional and
        /// additive - a client of either age reads it, and a refusal that names
        /// no seat is read the way it always was.
        seat: Option<SessionSlot>,
        /// The dispatch a refused command answered by, echoed from what the
        /// press minted: a composer with sends out on two seats marks the one
        /// the core refused rather than both (#1583).
        dispatch_id: Option<u64>,
        /// Echoed for a subscribe error (refusal, `RELEASED_BEFORE_ANSWER`,
        /// bound refusal) and for a `seat_range` error; a `client_message`
        /// refusal echoes the raw frame's ask when it named one; absent for
        /// every other error.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask: Option<u64>,
        /// For a `seat_range` error: the epoch the refused ask named.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epoch: Option<forge_primitives::SessionId>,
    },
    /// One document, as the read answered: the seat it was read for, the
    /// path it resolved to, the bytes, the detected kind, the flag the
    /// hand-off passed, the document's own hash, and the review the
    /// document already carries.
    ///
    /// `session` is named back so a client holding two seats routes each
    /// answer to its own viewer - the same reason a refusal names its seat.
    /// `bytes` are base64: the ceiling makes a document up to a third
    /// larger than its file, well inside the socket's own frame bound.
    /// `document_kind` and not `kind`: a field named `kind` collides with
    /// the envelope's own tag.
    ///
    /// `threads` and `reviews` are the document scope's own (`doc:<path>`)
    /// store read, taken in the same handler: the viewer draws its comments,
    /// and each thread carries where its anchor sits in THIS document - the
    /// code review's re-anchoring, resolved here because only the server
    /// holds the whole file's lines. A thread the revision left nowhere is
    /// carried with an `outdated` landing rather than dropped. HTML and SVG
    /// threads are placed by the client viewer against the rendered
    /// document and cross with `resolution: null`; a read whose bytes are
    /// not text carries no landing either.
    /// `content_hash` crosses as DECIMAL DIGITS for the same reason a
    /// thread's anchor hash does - JS numbers are exact only to 2^53.
    DocumentRead {
        session: SessionSlot,
        path: String,
        document_kind: DocumentKind,
        bytes: String,
        reviewable: bool,
        content_hash: String,
        threads: Vec<ReviewedThreadWire>,
        reviews: Vec<forge_primitives::ReviewSet>,
    },
    /// A page of one dispatch's transcript, in answer to a `dispatch`.
    ///
    /// `messages` carry the dispatch's own frames first (the Task/Agent
    /// assistant `tool_use` call frame and the own task lifecycle frames the
    /// store kept - `task_started`, `task_progress` coalesced to the newest
    /// or dropped, `task_notification`; a sidecar page prepends the call
    /// frame alone), then the page slice of its parented frames, oldest
    /// first within the page. Own frames count against
    /// `[server] more_page_cap_kb` and stay outside the cursor and cut
    /// arithmetic.
    /// `cursor` is the `u:<uuid>` ask for the page above when the server
    /// holds older frames, else `None`; `state` says what the read found:
    /// `frames` when messages are carried, `empty` when the answer carries
    /// no frames (a dispatch the server knows with none yet (a sidecar meta
    /// exists for it with no frames; a store entry with no frames is treated
    /// as absent and falls through), or an older-page ask that reached the
    /// start of what the store or sidecar kept), `unavailable` when the
    /// dispatch could not be read.
    DispatchPage {
        conversation: SessionSlot,
        dispatch: String,
        messages: Vec<serde_json::Value>,
        cursor: Option<String>,
        state: DispatchPageState,
    },
    /// One new frame of an open, watched dispatch, pushed while its row is
    /// open. `msg` is one of the CLI's frames, the same shape a turn's
    /// `messages` hold. A watched dispatch's parented frames and its own task
    /// lifecycle frames (never the call frame) cross here.
    DispatchFrame {
        conversation: SessionSlot,
        dispatch: String,
        msg: Box<forge_primitives::Message>,
    },
}

/// What a `dispatch_page` read found: the frames it carries, no frames at
/// all, or a dispatch that could not be read.
///
/// `empty` means the answer carries no frames: a dispatch the server knows
/// with none yet (a sidecar meta exists for it with no frames; a store entry
/// with no frames is treated as absent and falls through), or an older-page
/// ask that reached the start of what the store or sidecar kept.
/// `unavailable` means the dispatch could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchPageState {
    /// The answer carries `messages`.
    Frames,
    /// The answer carries no frames: a dispatch the server knows with none
    /// yet (a sidecar meta exists for it with no frames; a store entry with
    /// no frames is treated as absent and falls through), or an older-page
    /// ask that reached the start of what the store or sidecar kept.
    Empty,
    /// The dispatch could not be read.
    Unavailable,
}

/// One repaired frame: the number the seat minted for it, and the update
/// itself in the same shape a live `update` carries.
///
/// **The same shape is the point.** A repaired frame folds through the same
/// pipeline a live one does, so a client has one path for a conversation's
/// frames rather than a second one for the frames it had to ask for.
#[derive(Debug, Serialize, Deserialize)]
pub struct SeatFrameWire {
    pub seq: u64,
    pub update: SessionUpdate,
}

/// What the client draws with, from `forge.toml` by way of the server.
///
/// The client never reads the config file: `[client] mark`, `[client] theme`
/// and `[client] font` arrive here, and `None` on any of them means the
/// built-in rather than a pinned value - a commented line in a hand-authored
/// file has to mean "unset".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ClientSettings {
    pub mark: Option<String>,
    pub theme: Option<String>,
    pub font: Option<String>,
    /// The axes a client that captures starts on and resets to: the
    /// `[dictate]` keys, over the crate's own defaults. A client that
    /// captures sends the values in force with each take, so this is the
    /// default it departs from rather than anything the server remembers.
    pub dictate: DictateAxes,
}

impl ClientSettings {
    /// The client's settings: the `[client]` keys off the config, and the
    /// axes the workspace resolved.
    pub fn new(client: &ClientConfig, dictate: DictateAxes) -> Self {
        Self {
            mark: client.mark.clone(),
            theme: client.theme.clone(),
            font: client.font.clone(),
            dictate,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pool's frame with an empty pool, which is all these routing tests
    /// read of it.
    fn accounts_changed() -> SessionUpdate {
        SessionUpdate::AccountsChanged {
            accounts: forge_workspace::AccountPoolView {
                loading: Vec::new(),
                all_loaded: false,
                gateway: forge_workspace::AccountGatewayView {
                    ready: false,
                    port: 0,
                    bind_error: None,
                },
                usage: Vec::new(),
            },
        }
    }

    /// Encode `message`, assert the wire carries `kind`, and decode it back,
    /// answering the JSON and the decoded frame.
    fn round_trip<T: Serialize, U: serde::de::DeserializeOwned>(
        message: &T,
        kind: &str,
    ) -> (String, U) {
        let json = serde_json::to_string(message).expect("encode");
        assert!(json.contains(&format!("\"kind\":\"{kind}\"")), "{json}");
        let decoded = serde_json::from_str(&json)
            .unwrap_or_else(|error| panic!("{json} decoded into another message: {error}"));
        (json, decoded)
    }

    /// **The pool's fields are inline, not nested, and every field the client
    /// narrows crosses.** The client reads the frame's payload with the same
    /// function it reads a home snapshot's `accounts` field with, so
    /// `accounts_changed.loading` has to be the row list itself, and the
    /// gateway, the usage rows and their names have to be the same shapes.
    #[test]
    fn the_pools_frame_carries_the_pool_inline() {
        let mut update = accounts_changed();
        let SessionUpdate::AccountsChanged { accounts } = &mut update else {
            unreachable!("the helper builds this variant")
        };
        accounts.loading.push(forge_workspace::AccountLoadingRow {
            display_name: "A".to_owned(),
            state: forge_workspace::LoadingState::Ready,
            last_error: None,
            retry_after: Some(std::time::Duration::from_secs(30)),
            auth: forge_primitives::account::AccountAuth::Token,
            at_cap: true,
            cooling: false,
        });
        accounts.all_loaded = true;
        accounts.gateway.ready = true;
        accounts.gateway.port = 8787;
        accounts.gateway.bind_error = Some("port in use".to_owned());
        accounts.usage.push(forge_workspace::AccountUsageView {
            display_name: "A".to_owned(),
            snapshot: None,
        });

        let json = serde_json::to_value(&update).expect("encode");
        let body = json.get("accounts_changed").expect("the variant tag is the frame's key");
        assert!(body.get("accounts").is_none(), "the payload is not nested twice: {body}");
        assert_eq!(body["all_loaded"], true);
        assert_eq!(body["gateway"]["port"].as_u64(), Some(8787), "the port crosses: {body}");
        assert_eq!(body["gateway"]["bind_error"], "port in use");
        assert_eq!(body["loading"][0]["display_name"], "A");
        assert_eq!(body["loading"][0]["state"], "ready");
        assert_eq!(body["loading"][0]["at_cap"], true, "the selection signal crosses");
        assert_eq!(body["loading"][0]["cooling"], false);
        assert_eq!(body["usage"][0]["display_name"], "A");
        assert!(body["usage"][0]["snapshot"].is_null(), "an absent snapshot crosses as null");
        let back: SessionUpdate = serde_json::from_value(json).expect("decode");
        let SessionUpdate::AccountsChanged { accounts } = back else {
            panic!("the frame decoded into another variant")
        };
        assert_eq!(accounts.loading.len(), 1, "the row survives the round trip");
        assert_eq!(accounts.gateway.bind_error.as_deref(), Some("port in use"));
        assert_eq!(accounts.usage.len(), 1);
    }

    /// **A file chooser and its answer name the same dialog.** The answer's
    /// bytes cross base64 because the wire is JSON, and a client that lost
    /// the id would hand the server files for a dialog it cannot match.
    #[test]
    fn a_browser_file_dialog_and_its_answer_round_trip() {
        let ask = ServerMessage::BrowserFileDialog { id: 7, tab: 2, multiple: true };
        let (json, decoded) = round_trip::<_, ServerMessage>(&ask, "browser_file_dialog");
        let ServerMessage::BrowserFileDialog { id, tab, multiple } = decoded else {
            panic!("{json} decoded into another message")
        };
        assert_eq!((id, multiple), (7, true));

        let answer = ClientMessage::BrowserFileAnswer {
            id: 7,
            files: vec![BrowserFileWire { name: "cv.pdf".to_owned(), data: "AAEC".to_owned() }],
        };
        let (json, decoded) = round_trip::<_, ClientMessage>(&answer, "browser_file_answer");
        let ClientMessage::BrowserFileAnswer { id, files } = decoded else {
            panic!("{json} decoded into another message")
        };
        assert_eq!(id, 7);
        assert_eq!(tab, 2, "the ask names the tab it belongs to");
        assert_eq!(files[0].name, "cv.pdf");
        assert_eq!(files[0].data, "AAEC", "the bytes cross base64");

        // **A download carries either bytes or its refusal, never both.**
        let saved = ServerMessage::BrowserDownload {
            tab: Some(2),
            name: "report.pdf".to_owned(),
            data: Some("AAEC".to_owned()),
            error: None,
            dropped: false,
            lost: None,
        };
        let (json, decoded) = round_trip::<_, ServerMessage>(&saved, "browser_download");
        let ServerMessage::BrowserDownload { tab, name, data, error, dropped, lost } = decoded
        else {
            panic!("{json} decoded into another message")
        };
        assert_eq!(tab, Some(2), "the save names the tab it started from");
        assert_eq!(name, "report.pdf");
        assert_eq!(data.as_deref(), Some("AAEC"));
        assert!(error.is_none());
        assert!(!dropped, "a save the person can take is not a dropped offer");
        assert!(lost.is_none(), "and a save carries no loss count");

        let refused = ServerMessage::BrowserDownload {
            tab: Some(2),
            name: "huge.bin".to_owned(),
            data: None,
            error: Some("this file is larger than 32 MiB".to_owned()),
            dropped: false,
            lost: None,
        };
        let (json, decoded) = round_trip::<_, ServerMessage>(&refused, "browser_download");
        let ServerMessage::BrowserDownload { data, error, dropped, .. } = decoded else {
            panic!("{json} decoded into another message")
        };
        assert!(data.is_none(), "a refusal carries no bytes");
        assert!(error.is_some_and(|why| why.contains("32 MiB")));
        assert!(!dropped, "a write that failed is not a dropped offer");

        // **A drop carries the flag the shell reads**, under that key: the
        // two samples above both say false, and a rename or a skip would
        // leave the shell's title silently wrong. **It names no tab and
        // carries its count**: the loss is the profile's, and the title is
        // pluralized from `lost`.
        let dropped = ServerMessage::BrowserDownload {
            tab: None,
            name: "download".to_owned(),
            data: None,
            error: Some("2 finished downloads were dropped".to_owned()),
            dropped: true,
            lost: Some(2),
        };
        let (json, decoded) = round_trip::<_, ServerMessage>(&dropped, "browser_download");
        assert!(json.contains("\"dropped\":true"), "the wire key the shell reads: {json}");
        assert!(json.contains("\"lost\":2"), "and the count the title is read from: {json}");
        assert!(!json.contains("\"tab\""), "a profile-level loss names no tab: {json}");
        let ServerMessage::BrowserDownload { dropped, lost, tab, .. } = decoded else {
            panic!("{json} decoded into another message")
        };
        assert!(dropped, "and it round-trips as a drop");
        assert_eq!(lost, Some(2), "with its count");
        assert_eq!(tab, None, "and no tab");
    }

    /// **A viewer's attach, its state, and the input it sends.**
    ///
    /// The profile id is what pairs the state with the binary frames, and the
    /// tab is which of them the viewer is on; the input carries the person's
    /// gesture and its own sequence, never a CDP method - the server is what
    /// maps one to the other.
    #[test]
    fn a_browser_view_and_its_input_round_trip() {
        let attached = ClientMessage::BrowserView {
            seat: SessionSlot::orchestrator("TestOrg", "proj"),
            tab: Some(3),
            reply_to: Some(41),
        };
        let (json, decoded) = round_trip::<_, ClientMessage>(&attached, "browser_view");
        let ClientMessage::BrowserView { seat, tab, reply_to } = decoded else {
            panic!("{json} decoded into another message")
        };
        assert_eq!(seat, SessionSlot::orchestrator("TestOrg", "proj"), "the seat crosses");
        assert_eq!(tab, Some(3), "and the tab it named");
        assert_eq!(reply_to, Some(41), "and the answer the asker waits on");

        // **A null tab is the badge's start door**: it crosses as JSON `null`
        // and decodes to `None`, which the server reads as the seat's own tab.
        let start = ClientMessage::BrowserView {
            seat: SessionSlot::orchestrator("TestOrg", "proj"),
            tab: None,
            reply_to: Some(43),
        };
        let (json, decoded) = round_trip::<_, ClientMessage>(&start, "browser_view");
        assert!(json.contains("\"tab\":null"), "no tab is JSON null: {json}");
        let ClientMessage::BrowserView { tab, reply_to, .. } = decoded else {
            panic!("{json} decoded into another message")
        };
        assert_eq!(tab, None, "the start door survives the wire");
        assert_eq!(reply_to, Some(43), "and the answer the asker waits on");

        let paged = ClientMessage::BrowserViewPage {
            seat: SessionSlot::orchestrator("TestOrg", "proj"),
            target: "page-3".to_owned(),
            reply_to: Some(42),
        };
        let (json, decoded) = round_trip::<_, ClientMessage>(&paged, "browser_view_page");
        let ClientMessage::BrowserViewPage { seat, target, reply_to } = decoded else {
            panic!("{json} decoded into another message")
        };
        assert_eq!(seat, SessionSlot::orchestrator("TestOrg", "proj"), "the seat crosses");
        assert_eq!(target, "page-3", "and the page the hand-off named");
        assert_eq!(reply_to, Some(42), "and the answer the asker waits on");

        let view = ServerMessage::BrowserView {
            id: 3,
            profile: "shared".to_owned(),
            tab: 2,
            controller: Some(9),
            viewers: 2,
            viewer: 9,
            editable: true,
        };
        let (json, decoded) = round_trip::<_, ServerMessage>(&view, "browser_view");
        let ServerMessage::BrowserView { id, tab, controller, viewers, viewer, editable, .. } =
            decoded
        else {
            panic!("{json} decoded into another message")
        };
        assert_eq!(id, 3, "the id the frames carry");
        assert_eq!(tab, 2, "the tab the state is for");
        assert_eq!(controller, Some(9), "who holds the role");
        assert_eq!(viewers, 2, "and how many are attached");
        assert_eq!(viewer, 9, "and this connection's own number");
        assert!(editable, "and whether the page's focused node takes typing");

        let input = ClientMessage::BrowserInput {
            seq: 4,
            event: forge_primitives::browser::BrowserInputEvent::Mouse {
                action: forge_primitives::browser::MouseAction::Press,
                x: 1.0,
                y: 2.0,
                button: 0,
                clicks: 1,
                modifiers: forge_primitives::browser::InputModifiers::default(),
            },
        };
        let (json, decoded) = round_trip::<_, ClientMessage>(&input, "browser_input");
        assert!(json.contains("\"action\":\"press\""), "the gesture crosses as itself: {json}");
        let ClientMessage::BrowserInput { seq, event } = decoded else {
            panic!("{json} decoded into another message")
        };
        assert_eq!(seq, 4);
        assert!(matches!(event, forge_primitives::browser::BrowserInputEvent::Mouse { .. }));

        let failed = ServerMessage::BrowserSurfaceFailed {
            id: 3,
            tab: 2,
            reason: "the browser host exited".to_owned(),
        };
        let json = serde_json::to_string(&failed).expect("encode");
        assert!(json.contains("\"kind\":\"browser_surface_failed\""), "{json}");
        assert!(json.contains("\"tab\":2"), "the failure names the tab that stopped: {json}");
    }

    /// **The strip's whole read crosses as one list**, so a client draws the
    /// tabs, the host's health and the idle deadline from one frame rather
    /// than a read per field. The rows carry the owning session, which is what
    /// the strip groups by.
    #[test]
    fn a_browser_tabs_list_carries_its_rows_and_the_profile_state() {
        let asked = ClientMessage::BrowserTabs {
            seat: SessionSlot::orchestrator("TestOrg", "proj"),
            reply_to: Some(7),
        };
        let json = serde_json::to_string(&asked).expect("encode");
        assert!(json.contains("\"kind\":\"browser_tabs\""), "{json}");

        let list = ServerMessage::BrowserTabs {
            id: 4,
            profile: "TestOrg/default".to_owned(),
            up: true,
            connected: false,
            closing_at_ms: Some(1_760_000_000_000),
            rows: vec![forge_primitives::browser::BrowserTabRow {
                number: 2,
                title: "portal".to_owned(),
                url: "https://x/".to_owned(),
                owner: SessionSlot::thread("TestOrg", "proj", "w"),
                person: false,
                opener: None,
                state: forge_primitives::browser::BrowserTabState::InUse,
                dialog: Some(forge_primitives::browser::BrowserTabDialog {
                    kind: "confirm".to_owned(),
                    message: "Leave this page?".to_owned(),
                }),
            }],
        };
        let (json, decoded) = round_trip::<_, ServerMessage>(&list, "browser_tabs");
        assert!(
            json.contains("\"dialog\":{\"kind\":\"confirm\""),
            "the dialog crosses with its kind: {json}"
        );
        let ServerMessage::BrowserTabs { id, up, connected, closing_at_ms, rows, .. } = decoded
        else {
            panic!("{json} decoded into another message")
        };
        assert_eq!(id, 4, "the id the binary frames carry");
        assert!(up && !connected, "the host and the driver are two facts");
        assert_eq!(closing_at_ms, Some(1_760_000_000_000));
        assert_eq!(rows.len(), 1, "and the rows the strip draws");
        assert_eq!(rows[0].owner, SessionSlot::thread("TestOrg", "proj", "w"));
    }

    /// A subscribe that declares nothing about `answering` reads as one that
    /// cannot answer: the browser and terminal hand-offs raise on an
    /// answering client, so the default has to be the safe one. The `ask` is
    /// required at v51, so the frame here carries it.
    #[test]
    fn a_subscribe_omitting_answering_decodes_as_not_answering() {
        let declared: ClientMessage =
            serde_json::from_str(r#"{"kind":"subscribe","what":"home","ask":1}"#)
                .expect("a subscribe that omits answering decodes");
        let ClientMessage::Subscribe { answering, .. } = declared else {
            panic!("a subscribe that omits answering is still a subscribe")
        };
        assert!(!answering, "a client that declares nothing about answering cannot answer");
    }

    /// **A page's fired prompt row carries its schedule on the row itself.**
    /// The block is the same field the live frame carries, filled from the
    /// one pairing record, so a reloaded row draws as the live one did and
    /// the page needs no separate map (#3001).
    #[test]
    fn a_page_row_carries_its_cron_block() {
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let page = ServerMessage::Page {
            conversation: seat,
            turns: vec![crate::transport::wire::TurnWire {
                key: Some("t1".to_owned()),
                messages: vec![serde_json::json!({
                    "type": "user",
                    "uuid": "p-1",
                    "cron": {"cron_id": "c1", "description": "Morning summary"},
                })],
            }],
            cursor: None,
        };
        let (json, decoded) = round_trip::<_, ServerMessage>(&page, "page");
        assert!(json.contains("\"cron\":{\"cron_id\":\"c1\""), "{json}");
        let ServerMessage::Page { turns, .. } = decoded else {
            panic!("{json} decoded into another message")
        };
        assert_eq!(
            turns[0].messages[0]["cron"]["description"], "Morning summary",
            "the schedule a reloaded row draws its block from",
        );
    }

    /// The document read a viewer's route makes, and the answer it gets.
    ///
    /// The request names the seat whose tree the path resolves against; the
    /// answer names that seat BACK, so a client holding two seats routes
    /// each answer to its own viewer rather than to whichever asked last.
    #[test]
    fn a_document_read_request_and_its_answer_round_trip_through_json() {
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let asked = ClientMessage::DocumentRead {
            session: seat.clone(),
            path: "docs/readme.md".to_owned(),
            reviewable: true,
        };
        let (json, decoded) = round_trip::<_, ClientMessage>(&asked, "document_read");
        let ClientMessage::DocumentRead { session, path, reviewable } = decoded else {
            panic!("{json} decoded into another message")
        };
        assert_eq!(session, seat, "the seat whose tree the path resolves against");
        assert_eq!(path, "docs/readme.md");
        assert!(reviewable, "the reviewable flag the request carried");

        let answer = ServerMessage::DocumentRead {
            session: seat.clone(),
            path: "/Users/me/proj/docs/readme.md".to_owned(),
            document_kind: DocumentKind::Markdown,
            bytes: "aGk=".to_owned(),
            reviewable: true,
            content_hash: "18446744073709551615".to_owned(),
            threads: Vec::new(),
            reviews: Vec::new(),
        };
        let (json, decoded) = round_trip::<_, ServerMessage>(&answer, "document_read");
        assert!(
            json.contains("\"content_hash\":\"18446744073709551615\""),
            "the document's hash crosses as decimal digits, as a thread's anchor does: {json}",
        );
        let ServerMessage::DocumentRead {
            session,
            path,
            document_kind,
            bytes,
            reviewable,
            content_hash,
            threads,
            reviews,
        } = decoded
        else {
            panic!("{json} decoded into another message")
        };
        assert_eq!(session, seat, "the answer names its seat back");
        assert_eq!(path, "/Users/me/proj/docs/readme.md", "the resolved absolute path");
        assert_eq!(document_kind, DocumentKind::Markdown, "the kind the read detected");
        assert_eq!(bytes, "aGk=", "the document's bytes, base64, as they cross");
        assert!(reviewable);
        assert_eq!(content_hash, "18446744073709551615", "the hash survives the round trip");
        assert!(threads.is_empty(), "an uncommented document carries no threads");
        assert!(reviews.is_empty(), "and no review sets");
    }

    /// The HTML and SVG document kinds cross the wire as their own names,
    /// both directions, so a viewer routes them to the HTML/SVG renderer
    /// rather than refusing them as an unknown extension.
    #[test]
    fn the_html_and_svg_document_kinds_round_trip_through_document_read() {
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        for (kind, name) in [(DocumentKind::Html, "html"), (DocumentKind::Svg, "svg")] {
            let answer = ServerMessage::DocumentRead {
                session: seat.clone(),
                path: format!("/Users/me/proj/docs/page.{name}"),
                document_kind: kind.clone(),
                bytes: "aGk=".to_owned(),
                reviewable: true,
                content_hash: "7".to_owned(),
                threads: Vec::new(),
                reviews: Vec::new(),
            };
            let (json, decoded) = round_trip::<_, ServerMessage>(&answer, "document_read");
            assert!(
                json.contains(&format!("\"document_kind\":\"{name}\"")),
                "the kind crosses as its own name: {json}",
            );
            let ServerMessage::DocumentRead { document_kind, .. } = decoded else {
                panic!("{json} decoded into another message")
            };
            assert_eq!(document_kind, kind);
        }
    }

    /// **A page's perf batch crosses as its own message**, with the records
    /// exactly as the page serialised them: the server writes them, it does
    /// not re-shape them, so a field the page learned reaches the file.
    #[test]
    fn a_client_perf_batch_round_trips_with_its_records() {
        let batch = ClientMessage::ClientPerf {
            records: vec![serde_json::json!({
                "schema": "forge-perf/v1",
                "kind": "frame",
                "run_id": "r",
                "ts_ms": 3,
                "ms": 120.5,
            })],
        };
        let (json, decoded) = round_trip::<_, ClientMessage>(&batch, "client_perf");
        let ClientMessage::ClientPerf { records } = decoded else {
            panic!("{json} decoded into another message")
        };
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["kind"], "frame", "the page's own shape survives");
        assert_eq!(records[0]["ms"], 120.5);
    }

    #[test]
    fn a_subscribe_round_trips_through_json() {
        let sent = ClientMessage::Subscribe {
            what: Subject::Home,
            answering: true,
            review: false,
            ask: 5,
        };
        let (json, back) = round_trip::<_, ClientMessage>(&sent, "subscribe");
        let ClientMessage::Subscribe { what, answering, ask, .. } = back else {
            panic!("{json} decoded into another message");
        };
        assert_eq!(what, Subject::Home, "the subject survives the round trip");
        assert!(answering, "and so does the capability the client declared");
        assert_eq!(ask, 5, "and the ask id the client minted");
    }

    /// **The wire ask is required on both ask-bearing frames.** A subscribe
    /// or `seat_range` without an `ask` is a v50 frame and must fail decode
    /// rather than defaulting to a shared id. The same shapes with the ask
    /// decode, so each failure below is the missing field alone.
    #[test]
    fn subscribe_and_seat_range_require_an_ask() {
        let subscribe: ClientMessage =
            serde_json::from_str(r#"{"kind":"subscribe","what":"home","ask":1}"#)
                .expect("a subscribe with an ask decodes");
        assert!(
            matches!(subscribe, ClientMessage::Subscribe { ask: 1, .. }),
            "the subscribe kept its ask",
        );

        let slot = r#"{"org":"TestOrg","project":"proj","label":"orchestrator"}"#;
        let with_ask = format!(
            r#"{{"kind":"seat_range","slot":{slot},"epoch":null,"from":1,"to":2,"ask":3}}"#
        );
        let range: ClientMessage =
            serde_json::from_str(&with_ask).expect("a seat_range with an ask decodes");
        assert!(
            matches!(range, ClientMessage::SeatRange { ask: 3, .. }),
            "the seat_range kept its ask",
        );

        assert!(
            serde_json::from_str::<ClientMessage>(r#"{"kind":"subscribe","what":"home"}"#).is_err(),
            "a v50 subscribe carries no ask and must not decode",
        );
        let without_ask =
            format!(r#"{{"kind":"seat_range","slot":{slot},"epoch":null,"from":1,"to":2}}"#);
        assert!(
            serde_json::from_str::<ClientMessage>(&without_ask).is_err(),
            "a v50 seat_range carries no ask and must not decode",
        );
    }

    /// **A `seat_range` error omits `epoch` when the ask named none.** The
    /// key is skipped rather than written as null, and an ask that named an
    /// epoch carries it, so a reader tells "no epoch" from a value on the
    /// wire's own shape.
    #[test]
    fn a_seat_range_error_omits_an_absent_epoch() {
        let none_epoch = ServerMessage::Error {
            what: "seat_range".to_string(),
            why: "no such seat".to_string(),
            seat: None,
            dispatch_id: None,
            ask: Some(1),
            epoch: None,
        };
        let value = serde_json::to_value(&none_epoch).expect("the error encodes");
        let object = value.as_object().expect("the error is a json object");
        assert_eq!(object.get("what"), Some(&serde_json::json!("seat_range")));
        assert_eq!(object.get("ask"), Some(&serde_json::json!(1)));
        assert!(!object.contains_key("epoch"), "an absent epoch is omitted, not null: {value}");

        let with_epoch = ServerMessage::Error {
            what: "seat_range".to_string(),
            why: "stale epoch".to_string(),
            seat: None,
            dispatch_id: None,
            ask: Some(1),
            epoch: Some(forge_primitives::SessionId::from("occ")),
        };
        let value = serde_json::to_value(&with_epoch).expect("the error encodes");
        assert_eq!(
            value.get("epoch"),
            Some(&serde_json::json!("occ")),
            "a named epoch crosses: {value}"
        );
    }

    /// **The exact frames Dock.svelte writes for a vault answer decode.** The
    /// fixture is the same file the client test asserts the dock writes, so
    /// neither side can drift into a different nesting on its own.
    #[test]
    fn the_docks_vault_answer_frames_decode() {
        use forge_primitives::vault::VaultAskDecision;

        let frames: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../client/src/composer/vault-answer-frames.json"
        ))
        .expect("the shared frames are json");

        for name in ["approve", "send_back"] {
            let frame = frames.get(name).expect("the shared frame exists");
            let json = serde_json::json!({
                "kind": "command",
                "command": frame,
                "reply_to": null,
            })
            .to_string();
            let ClientMessage::Command { command, reply_to } =
                serde_json::from_str(&json).expect("the dock's answer decodes")
            else {
                panic!("the dock's answer decoded into another message");
            };
            assert!(reply_to.is_none());
            let Command::RespondVaultAsk { answer, .. } = *command else {
                panic!("the dock's answer carries another command");
            };
            match name {
                "approve" => {
                    assert_eq!(answer.decision, VaultAskDecision::Approve);
                    assert_eq!(answer.master_password.as_deref(), Some("open sesame"));
                    assert_eq!(answer.two_factor.as_deref(), Some("123456"));
                }
                _ => assert!(
                    matches!(
                        &answer.decision,
                        VaultAskDecision::SendBack { note }
                            if note == "ask for the password, not the TOTP"
                    ),
                    "the send-back variant survives: {:?}",
                    answer.decision,
                ),
            }
        }
    }

    /// The models subject hears its own landing and the load's signal -
    /// the only push that says the models finished loading - and nothing
    /// else. It is the whole live half of that page: a subscriber that
    /// never hears a landing reads as quiet, not as broken.
    #[test]
    fn the_models_subject_hears_the_landing_and_the_load() {
        let landing = SessionUpdate::DictateModelsChanged {
            models: forge_workspace::catalogue::DictateModelsSnapshot {
                enabled: true,
                models_dir: None,
                speaking: forge_workspace::tts::SpeakingStatus {
                    enabled: false,
                    models_dir: None,
                    voices: Vec::new(),
                    voice: "af_heart".to_owned(),
                },
                in_use: Vec::new(),
            },
        };

        assert!(
            Subject::DictateModels.covers(&landing),
            "the check's landing is the subject's whole live half",
        );
        assert!(
            Subject::DictateModels.covers(&SessionUpdate::DictateAvailability),
            "and the preflight's signal, so a page open during a first download re-reads its \
             state chips instead of drawing `pending` until the next check",
        );
        assert!(
            !Subject::DictateModels.covers(&accounts_changed()),
            "another machine-level update is not the models page's to redraw",
        );
        assert!(
            Subject::Home.covers(&landing),
            "and the slot-less arm carries it home, which is what the client's own census \
             classifies it against",
        );
    }

    /// The pool belongs to no seat, so a home subscription hears it and a
    /// seat's does not.
    ///
    /// **Both home arms carry it, and the slot-less one is the load-bearing
    /// assertion here.** `fleet_news` classifies it a redraw because the
    /// band's own card is part of the region the web home re-sends; taking it
    /// out of that arm would leave this test green, because the slot-less arm
    /// below delivers it anyway. What the test can fail on is the variant
    /// gaining a seat: a key would send the pool to one session's page and
    /// leave every other subscriber drawing a card that never moves.
    #[test]
    fn the_pools_announcement_reaches_home_and_no_seat() {
        let update = accounts_changed();
        let seat = SessionSlot::orchestrator("TestOrg", "proj");

        assert!(update.slot().is_none(), "the pool addresses no seat, which is what routes it");
        assert!(Subject::Home.covers(&update), "home is the only subscription that could carry it");
        assert!(
            !Subject::Session(seat).covers(&update),
            "a seat's subscription is a seat, and the pool is not one",
        );
    }

    /// The output read reaches the seat that asked and not the home: it is a
    /// row's own content, and no home row draws a word of conversation.
    ///
    /// **The keyed pair is what this fails on.** A `CallOutput` that lost its
    /// slot would be taken by the home's slot-less arm - sending one seat's
    /// tail to every fleet subscriber - so `Session(covers)` and
    /// `Home(does not)` are asserted together.
    #[test]
    fn the_output_read_reaches_its_seat_and_not_the_home() {
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let update = SessionUpdate::CallOutput {
            key: seat.clone(),
            call_id: "tu-1".to_owned(),
            output: forge_primitives::CallOutput::NoPath,
        };

        assert!(
            Subject::Session(seat.clone()).covers(&update),
            "the seat that asked is sent its own answer",
        );
        assert!(
            !Subject::Home.covers(&update),
            "and the home is not: no row draws a conversation's words, and the slot-less arm \
             would take it if the key went",
        );
    }

    /// A parked draft is home news on its own: the seat's row moves into the
    /// needs-you group while the draft is held and back out when it resolves,
    /// so a home-ONLY subscriber that was never sent the pair reads the fleet
    /// as it stood before the draft - exactly the symptom #1758 was filed
    /// for, with no session page open to forward it.
    #[test]
    fn the_slack_draft_pair_reaches_home_and_its_seat() {
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        for update in [
            SessionUpdate::SlackPostPending {
                key: seat.clone(),
                draft: forge_primitives::slack::SlackDraft {
                    id: uuid::Uuid::new_v4(),
                    workspace: "acme".to_owned(),
                    conversation: "C1".to_owned(),
                    conversation_label: "acme".to_owned(),
                    thread_ts: None,
                    text: "hello".to_owned(),
                    operation: forge_primitives::slack::SlackDraftOperation::Post,
                    thread: None,
                    tagged: Vec::new(),
                },
            },
            SessionUpdate::SlackDraftResolved {
                key: seat.clone(),
                id: uuid::Uuid::new_v4(),
                ending: forge_primitives::slack::SlackDraftEnding::Abandoned,
            },
        ] {
            assert!(
                fleet_news(&update).any(),
                "admitted by the redraw arm, not by the wildcard: {update:?}",
            );
            assert!(Subject::Home.covers(&update), "so the home is sent it: {update:?}");
            assert!(
                Subject::Session(seat.clone()).covers(&update),
                "and the seat it routes on is sent it too: {update:?}",
            );
        }
    }

    /// A document hand-off has to reach the client wherever the reader is:
    /// the ask is drawn on the raise, and the home subscription is the one
    /// every client holds. A reader sitting on the home never heard the
    /// seat-keyed raise until the redraw arm carried it (measured in the
    /// e2e, 2026-10-12), so this pins the arm by name - dropping it leaves
    /// the home silent and the ask undrawn.
    #[test]
    fn a_document_hand_off_reaches_home_and_its_seat() {
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        for update in [
            SessionUpdate::DocumentHandOffPending {
                key: seat.clone(),
                id: uuid::Uuid::new_v4(),
                path: "/proj/docs/plan.md".to_owned(),
                reviewable: true,
                reason: "approve the plan before I cut it".to_owned(),
            },
            SessionUpdate::DocumentHandOffResolved {
                key: seat.clone(),
                id: uuid::Uuid::new_v4(),
                ending: forge_primitives::document::DocumentHandOffEnding::NotNow,
            },
        ] {
            assert!(
                fleet_news(&update).any(),
                "admitted by the redraw arm, not by the wildcard: {update:?}",
            );
            assert!(Subject::Home.covers(&update), "so the home is sent it: {update:?}");
            assert!(
                Subject::Session(seat.clone()).covers(&update),
                "and the seat it routes on is sent it too: {update:?}",
            );
        }
    }

    /// The fixture's own board subscription: one project, `proj` in
    /// `TestOrg`.
    fn board_subject() -> Subject {
        Subject::Board { org: "TestOrg".to_owned(), name: "proj".to_owned() }
    }

    /// The section pushes reach the BOARD, and the task push reaches the home
    /// too (#2517).
    ///
    /// **The home keeps `TasksChanged` because its snapshot still carries it**:
    /// the fleet row's queue and waiting counts are derived from the same
    /// tasks. Crons and connector sets left the home's payload with the rows,
    /// so the home must not hear them (rule 25); the board snapshot carries
    /// all three.
    #[test]
    fn the_section_pushes_reach_the_board_and_tasks_also_home() {
        let tasks = SessionUpdate::TasksChanged {
            key: SessionSlot::orchestrator("TestOrg", "proj"),
            tasks: Vec::new(),
        };
        assert!(
            fleet_news(&tasks).any(),
            "admitted by the redraw arm, not by the wildcard: {tasks:?}",
        );
        assert!(board_subject().covers(&tasks), "the board draws every row: {tasks:?}");
        assert!(
            Subject::Home.covers(&tasks),
            "and the home's fleet counts are derived from the same tasks: {tasks:?}",
        );

        for update in [
            SessionUpdate::CronSchedulesChanged {
                key: SessionSlot::orchestrator("TestOrg", "proj"),
                crons: Vec::new(),
            },
            SessionUpdate::ConnectorSubscriptionsChanged {
                key: SessionSlot::orchestrator("TestOrg", "proj"),
                gotify: Vec::new(),
                slack: Vec::new(),
            },
        ] {
            assert!(board_subject().covers(&update), "the board draws both: {update:?}");
            assert!(
                !Subject::Home.covers(&update),
                "the home's snapshot carries neither, so it must not be asked to \
                 re-read for it: {update:?}",
            );
        }

        assert!(
            !board_subject().covers(&accounts_changed()),
            "and nothing outside the board's own three reaches it",
        );
    }

    /// **A board row's `stale` mark is read from seat liveness**, so the
    /// frames that move the registries behind `seat_is_live` reach the board -
    /// and a turn frame does not (#2517).
    #[test]
    fn the_seat_liveness_frames_reach_the_board_and_a_turn_frame_does_not() {
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        let model = || forge_primitives::CurrentModel {
            resolved_id: "claude".to_owned(),
            display_name_short: "claude".to_owned(),
            display_name_long: "claude".to_owned(),
            requested_id: None,
            catalog_id: None,
            supports_effort: false,
            supported_effort_levels: Vec::new(),
            supports_auto_mode: None,
            supports_adaptive_thinking: None,
            is_authoritative: true,
        };
        for update in [
            SessionUpdate::Spawning { key: seat.clone() },
            SessionUpdate::Connected {
                key: seat.clone(),
                session_id: forge_primitives::SessionId::new("s"),
                cwd: "/tmp".to_owned(),
                current_model: model(),
                available_models: Vec::new(),
                mode: None,
                history: Vec::new(),
                dropped: 0,
                compaction_count: 0,
            },
            SessionUpdate::SessionReplaced {
                key: seat.clone(),
                session_id: forge_primitives::SessionId::new("s"),
                cwd: "/tmp".to_owned(),
                current_model: model(),
                available_models: Vec::new(),
                mode: None,
                history: Vec::new(),
                dropped: 0,
                compaction_count: 0,
            },
            SessionUpdate::Releasing { key: seat.clone() },
            SessionUpdate::ConnectionFailed { key: seat.clone(), message: "gone".to_owned() },
            SessionUpdate::ThreadStatusChanged {
                project_key: forge_workspace::ProjectKey::new("TestOrg-proj"),
                action: forge_workspace::protocol::ThreadStatusAction::Removed,
                status: forge_primitives::ThreadStatus {
                    label: "w1".to_owned(),
                    charter: "a thread".to_owned(),
                    status: forge_primitives::ThreadLiveness::Running,
                    session_id: "s".to_owned(),
                    slot: seat.clone(),
                    spawned_at: std::time::SystemTime::UNIX_EPOCH,
                    spawned_by: seat.clone(),
                    diagnostic: None,
                    heal_attempt: None,
                    heal_next_at: None,
                    activity: None,
                },
            },
        ] {
            assert!(
                board_subject().covers(&update),
                "a row's owner-gone chip is read from these: {update:?}",
            );
        }

        assert!(
            !board_subject()
                .covers(&SessionUpdate::TurnComplete { key: seat, terminal_reason: None }),
            "a turn frame moves no board row's marks",
        );
    }

    /// **A board subscription is one project's** (#3384): the frames that
    /// move a board row are only its own when they name the project the
    /// subscription asked for, so a task write in one project does not cost
    /// every other project's board a re-read. A thread's status is routed by
    /// its own slot, because `ThreadStatusChanged` carries no `key` and
    /// `SessionUpdate::slot` answers `None` for it.
    #[test]
    fn a_board_subscription_covers_only_its_own_project() {
        let own = SessionSlot::orchestrator("TestOrg", "proj");
        let foreign = SessionSlot::orchestrator("TestOrg", "other");
        // The identity is the pair, and a fixture fleet cannot carry two
        // projects of one name (`config.rs` refuses it), so the org half is
        // asserted directly.
        let foreign_org = SessionSlot::orchestrator("OtherOrg", "proj");
        let board = board_subject();

        let moving = |key: SessionSlot| {
            [
                SessionUpdate::TasksChanged { key: key.clone(), tasks: Vec::new() },
                SessionUpdate::TaskDetail {
                    key: key.clone(),
                    project: key.project().to_owned(),
                    row: None,
                },
                SessionUpdate::CronSchedulesChanged { key: key.clone(), crons: Vec::new() },
                SessionUpdate::ConnectorSubscriptionsChanged {
                    key: key.clone(),
                    gotify: Vec::new(),
                    slack: Vec::new(),
                },
                SessionUpdate::Spawning { key: key.clone() },
            ]
        };
        for update in moving(own.clone()) {
            assert!(board.covers(&update), "the subscription's own project moves: {update:?}");
        }
        for update in moving(foreign.clone()) {
            assert!(
                !board.covers(&update),
                "another project's move is not this subscription's: {update:?}",
            );
        }
        for update in moving(foreign_org.clone()) {
            assert!(
                !board.covers(&update),
                "the same name under another org is not this subscription's: {update:?}",
            );
        }

        let thread_status = |slot: &SessionSlot| SessionUpdate::ThreadStatusChanged {
            project_key: forge_workspace::ProjectKey::new(format!(
                "{}-{}",
                slot.org(),
                slot.project()
            )),
            action: forge_workspace::protocol::ThreadStatusAction::Removed,
            status: forge_primitives::ThreadStatus {
                label: "w1".to_owned(),
                charter: "a thread".to_owned(),
                status: forge_primitives::ThreadLiveness::Running,
                session_id: "s".to_owned(),
                slot: slot.clone(),
                spawned_at: std::time::SystemTime::UNIX_EPOCH,
                spawned_by: slot.clone(),
                diagnostic: None,
                heal_attempt: None,
                heal_next_at: None,
                activity: None,
            },
        };
        assert!(
            board.covers(&thread_status(&own)),
            "its own thread's status moves a row's marks: {:?}",
            thread_status(&own),
        );
        assert!(
            !board.covers(&thread_status(&foreign)),
            "another project's thread status is not this subscription's: {:?}",
            thread_status(&foreign),
        );
    }

    /// The board subject's JSON is the client's own contract: externally
    /// tagged, one project by org and name.
    #[test]
    fn a_board_subject_encodes_as_one_project() {
        let encoded = serde_json::to_value(board_subject()).expect("the subject encodes");
        assert_eq!(
            encoded,
            serde_json::json!({ "board": { "org": "TestOrg", "name": "proj" } }),
            "the client subscribes with this exact shape",
        );
    }

    /// **The page's own JSON answers a hand-off.** The client sends its answer
    /// as `{ ending: { type }, source }`, and a shape serde accepts from Rust
    /// but not from the page would answer nothing on a live socket - which is
    /// a decline the person never gave, or worse, a park that never ends.
    #[test]
    fn a_hand_off_answer_decodes_from_the_clients_own_json() {
        let sent = serde_json::json!({
            "kind": "command",
            "command": {
                "respond_browser_hand_off": {
                    "key": { "org": "TestOrg", "project": "proj", "label": "orchestrator" },
                    "id": "0192e1c0-0000-7000-8000-0000000000aa",
                    "answer": { "ending": { "type": "feedback" }, "source": "feedback" },
                },
            },
            "reply_to": null,
        });

        let ClientMessage::Command { command, .. } =
            serde_json::from_value::<ClientMessage>(sent).expect("the client's own shape decodes")
        else {
            panic!("a command frame is a command");
        };
        let Command::RespondBrowserHandOff { answer, .. } = *command else {
            panic!("the answer is the hand-off's");
        };
        assert_eq!(
            answer.ending,
            forge_primitives::browser::HandOffEnding::Feedback,
            "the person spoke",
        );
        assert_eq!(
            answer.source,
            forge_primitives::browser::HandOffSource::Feedback,
            "and the door that sent it is named",
        );
        assert_eq!(answer.client, None, "a client cannot know its own connection");
    }

    /// **A take belongs to the dictate subject and to no seat**, whatever seat
    /// it records for. This is the classification the connection filters on,
    /// and the seat's own `slot` match is exactly what would otherwise carry
    /// the family there: a `covers` that only compared slots would hand every
    /// take frame to the seat subscription.
    ///
    /// **Every variant, not the first one.** The family is one list in
    /// `SessionUpdate::take_initiator`, and a variant missing from it would
    /// ride the seat, where the client's reducer keeps no arm and drops it.
    #[test]
    fn a_take_belongs_to_the_dictate_subject_and_no_seat() {
        let seat = SessionSlot::for_label("TestOrg", "proj", Some("orchestrator"));
        let updates = [
            SessionUpdate::DictateStarted {
                key: seat.clone(),
                floor_db: -50.0,
                generation: 1,
                initiator: None,
            },
            SessionUpdate::DictateLevel {
                key: seat.clone(),
                peak_db: -20.0,
                generation: 1,
                initiator: None,
            },
            SessionUpdate::DictateTranscribing {
                key: seat.clone(),
                generation: 1,
                initiator: None,
            },
            SessionUpdate::DictateProgress {
                key: seat.clone(),
                generation: 1,
                done: 0,
                total: None,
                initiator: None,
            },
            SessionUpdate::DictateEnded {
                key: seat.clone(),
                outcome: crate::surface::DictateOutcome::Empty,
                generation: 1,
                surface: None,
                initiator: None,
            },
        ];

        for update in &updates {
            assert!(
                !Subject::Session(seat.clone()).covers(update),
                "the seat a take records for must not carry {update:?}",
            );
            assert!(Subject::Dictate.covers(update), "the dictate subject carries {update:?}");
            assert!(is_dictate(update), "and the routing classification names {update:?}");
        }
    }

    /// **The seal set is exactly the three seal frames.**
    /// `client/src/session/apply.ts` names the two record replacers in
    /// `REPLACES` (`connected`, `session_replaced`); `spawning` is a seal for
    /// stream ordering only (see `is_seal`). A frame outside the set must
    /// never make a take wait: the client draws a take on arrival, so only a
    /// seal can justify holding one back.
    #[test]
    fn a_seal_is_exactly_the_three_seal_frames() {
        let seat = SessionSlot::for_label("TestOrg", "proj", Some("orchestrator"));
        let model = forge_primitives::runtime::CurrentModel {
            requested_id: None,
            resolved_id: "claude-opus-5".to_owned(),
            display_name_short: "Opus".to_owned(),
            display_name_long: "Opus 5".to_owned(),
            catalog_id: None,
            supports_effort: false,
            supported_effort_levels: Vec::new(),
            supports_auto_mode: None,
            supports_adaptive_thinking: None,
            is_authoritative: true,
        };
        let seals = [
            SessionUpdate::Spawning { key: seat.clone() },
            SessionUpdate::Connected {
                key: seat.clone(),
                session_id: forge_primitives::SessionId::from(
                    "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
                ),
                cwd: "/tmp".to_owned(),
                current_model: model.clone(),
                available_models: Vec::new(),
                mode: None,
                history: Vec::new(),
                dropped: 0,
                compaction_count: 0,
            },
            SessionUpdate::SessionReplaced {
                key: seat.clone(),
                session_id: forge_primitives::SessionId::from(
                    "6c2d3e4f-5a60-4b71-c829-0d1e2f3a4b5c",
                ),
                cwd: "/tmp".to_owned(),
                current_model: model,
                available_models: Vec::new(),
                mode: None,
                history: Vec::new(),
                dropped: 0,
                compaction_count: 0,
            },
        ];
        for seal in &seals {
            assert!(is_seal(seal), "a seal frame must seal: {seal:?}");
        }

        assert!(
            !is_seal(&SessionUpdate::TurnCancelled { key: seat.clone() }),
            "an ordinary frame must not make a take wait",
        );
        assert!(
            !is_seal(&SessionUpdate::DictateStarted {
                key: seat,
                floor_db: -50.0,
                generation: 1,
                initiator: None,
            }),
            "nor may a take seal another take",
        );
    }

    /// **A snapshot answers with `ask` and never with `push`.** Both fields
    /// are omitted when absent, so the wire carries exactly one of them.
    #[test]
    fn snapshot_answer_carries_ask_without_push() {
        let message = ServerMessage::Snapshot {
            subject: Subject::Home,
            version: StreamVersion(1),
            data: serde_json::json!({}),
            ask: Some(7),
            push: None,
        };
        assert_eq!(
            serde_json::to_value(&message).expect("the snapshot encodes"),
            serde_json::json!({
                "kind": "snapshot",
                "subject": "home",
                "version": 1,
                "data": {},
                "ask": 7,
            }),
            "an answer carries ask and no push",
        );
    }

    /// **A pushed record carries `push` and never `ask`**, with both push
    /// words in snake_case.
    #[test]
    fn snapshot_push_carries_push_without_ask() {
        let replacement = ServerMessage::Snapshot {
            subject: Subject::Home,
            version: StreamVersion(1),
            data: serde_json::json!({}),
            ask: None,
            push: Some(SnapshotPush::Replacement),
        };
        assert_eq!(
            serde_json::to_value(&replacement).expect("the snapshot encodes"),
            serde_json::json!({
                "kind": "snapshot",
                "subject": "home",
                "version": 1,
                "data": {},
                "push": "replacement",
            }),
            "a replacement push carries push and no ask",
        );
        let session = ServerMessage::Snapshot {
            subject: Subject::Home,
            version: StreamVersion(1),
            data: serde_json::json!({}),
            ask: None,
            push: Some(SnapshotPush::Session),
        };
        assert_eq!(
            serde_json::to_value(&session).expect("the snapshot encodes"),
            serde_json::json!({
                "kind": "snapshot",
                "subject": "home",
                "version": 1,
                "data": {},
                "push": "session",
            }),
            "a session push carries push and no ask",
        );
    }

    /// **The watch frame round-trips on its own wire name**, as a strict
    /// boolean set on a seat and a call id.
    #[test]
    fn a_call_output_watch_round_trips_as_its_name() {
        let frame = r#"{"kind":"call_output_watch","session":{"org":"TestOrg","project":"proj","label":"orchestrator"},"call_id":"toolu_1","watch":true}"#;
        let decoded: ClientMessage = serde_json::from_str(frame).expect("the watch frame decodes");
        assert!(
            matches!(
                decoded,
                ClientMessage::CallOutputWatch { ref session, ref call_id, watch: true }
                    if session == &SessionSlot::orchestrator("TestOrg", "proj")
                        && call_id == "toolu_1"
            ),
            "the watch frame decoded as {decoded:?}",
        );
        assert_eq!(
            serde_json::to_string(&decoded).expect("the watch frame re-encodes"),
            frame,
            "the frame re-encodes to the client's exact bytes",
        );
    }

    /// serde's own rule for this enum's `rename_all`, for a variant with no
    /// explicit rename over it.
    fn snake_case(name: &str) -> String {
        let mut out = String::new();
        for (at, c) in name.chars().enumerate() {
            if c.is_ascii_uppercase() {
                if at != 0 {
                    out.push('_');
                }
                out.push(c.to_ascii_lowercase());
            } else {
                out.push(c);
            }
        }
        out
    }

    /// The wire names of [`Subject`] in declaration order, honouring an
    /// explicit `#[serde(rename = "...")]` on a variant.
    fn subject_wire_names() -> Vec<String> {
        let source = include_str!("envelope.rs");
        assert!(
            source.contains("#[serde(rename_all = \"snake_case\")]\npub enum Subject {"),
            "Subject no longer declares rename_all = \"snake_case\"; update this scanner",
        );
        let mut names = Vec::new();
        let mut inside = false;
        let mut closed = false;
        let mut pending_rename: Option<String> = None;
        for line in source.lines() {
            if !inside {
                inside = line.starts_with("pub enum Subject {");
                continue;
            }
            if line == "}" {
                closed = true;
                break;
            }
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("#[serde(rename = \"") {
                pending_rename = rest.split('"').next().map(str::to_owned);
                continue;
            }
            if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with("#[") {
                continue;
            }
            let variant: String =
                trimmed.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            if variant.starts_with(|c: char| c.is_ascii_uppercase()) {
                let wire = pending_rename.take().unwrap_or_else(|| snake_case(&variant));
                names.push(wire);
            } else {
                pending_rename = None;
            }
        }
        assert!(closed, "the Subject parse never reached the closing brace");
        assert!(names.len() > 1, "the enum parse read no Subject variants");
        names
    }

    /// **The book's Subjects section names every subject and nothing else.**
    /// The list is compared against the enum as an ordered set, so a missing
    /// name, a stale extra or a reordering fails here.
    #[test]
    fn the_book_subject_list_matches_the_enum() {
        let book = include_str!("../../../../docs/book/src/socket.md");
        let start = book.find("## Subjects").expect("the book has a Subjects section");
        let rest = &book[start..];
        let end = rest[3..].find("\n## ").map_or(rest.len(), |at| at + 3);
        let section = rest[..end].split_whitespace().collect::<Vec<_>>().join(" ");
        let listed = section
            .split_once("there are ")
            .and_then(|(_, after)| after.split_once(": "))
            .map(|(_, list)| list.split_once(". ").map_or(list, |(sentence, _)| sentence))
            .expect("the Subjects section states its count and list");
        let spans: Vec<&str> = listed.split('`').skip(1).step_by(2).collect();
        let names: Vec<String> = spans
            .iter()
            .filter_map(|span| {
                let name: String =
                    span.chars().take_while(|c| c.is_ascii_lowercase() || *c == '_').collect();
                let whole = name.len() == span.len();
                let with_arg = span[name.len()..].starts_with(' ');
                (name.starts_with(|c: char| c.is_ascii_lowercase()) && (whole || with_arg))
                    .then_some(name)
            })
            .collect();
        for span in &spans {
            let wire_example = span.starts_with('{');
            let known = names.iter().any(|name| {
                *span == name
                    || span.strip_prefix(name.as_str()).is_some_and(|rest| rest.starts_with(' '))
            });
            assert!(
                wire_example || known,
                "the Subjects list carries a token that is not a subject: `{span}`",
            );
        }
        assert!(
            !section.to_ascii_lowercase().contains("extensions"),
            "the removed subject stays off the list",
        );
        let words =
            ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"];
        let spelled = words
            .get(names.len())
            .map_or_else(|| names.len().to_string(), |word| (*word).to_owned());
        assert!(
            section.contains(&format!("there are {spelled}: ")),
            "the Subjects count is not the list's length: {} names",
            names.len(),
        );
        assert_eq!(
            names,
            subject_wire_names(),
            "the book's Subjects list is not the enum's, in order",
        );
    }
}
