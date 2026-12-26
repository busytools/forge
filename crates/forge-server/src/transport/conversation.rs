//! One seat's conversation, held by the transport and kept up to date.
//!
//! **The read is what costs.** Measured on a 68.9 MB transcript (13,451
//! messages), one request spends 202 ms reading and parsing the file, 18 ms
//! folding it into turns and 20 ms encoding those turns - so a fix caching
//! only the fold removes 8% of the cost it was written for. The transport
//! holds the read's own output and shares it: a page slices a window out of
//! it, and a subscribe encodes the newest of it.
//!
//! **A seat's history has two sources, and the seed never overwrites the
//! stream's.** The first is the session task, which produces the conversation:
//! the fold sees `Connected` for every seat that starts or resumes while the
//! transport runs, so the frames and the copy they build have one producer and
//! one order.
//!
//! The second is the seat's own transcript, read when the transport holds
//! nothing and a page opens on it - a sleeping seat has no live copy, and
//! waiting for the spawn that would carry the same history back is the wait
//! this exists to remove (`transport::wire::seed_from_transcript`). It only
//! ever inserts: a copy the stream inserted while the file was being read is
//! kept, and a copy of another occupant is waited for rather than replaced. A
//! transcript is a row subset - it carries no `Result` frames - so a seed over
//! a live copy would drop frames the stream had already delivered.
//!
//! **That is what makes a buffer unnecessary rather than merely deleted.** A
//! frame emitted before a seat is held finds no conversation and is dropped -
//! the precondition is that the fold is attached before the first
//! `Connected`, which the transport's own test asserts. A frame emitted
//! after is applied to what the seed left.
//!
//! **What is released is the front, and no more of it than the cap.** A page
//! cursor names a message in the conversation's own numbering rather than in
//! the held list's, so a cursor a drop has passed is answered as what it is -
//! the floor, with nothing above it - rather than as a window the client did
//! not ask for. The seat's copy is therefore kept for the seat's life, and
//! what that costs is bounded by the cap below rather than by the transcript.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use axum::extract::ws::Message as WsMessage;
use forge_primitives::{Message, SessionSlot};
// The window this copy is kept in. The fan-out's ring is sized from the same
// caps, because a ring exists to fill a copy that is behind; the ceilings' why,
// and what the drop costs, are stated there.
use forge_workspace::conversation_turns::{TurnScan, opens_for_debt};
use forge_workspace::conversation_window::{CONVERSATION_CAP, CONVERSATION_CAP_BYTES, Window};
// The delivered liveness rule, folded off the frames this copy sees - the same
// one the client's `inFlightOf` keeps and the core folds into a seat's own
// turn state.
use forge_workspace::{TurnLiveness, liveness_of};

use crate::SessionUpdate;
use crate::transcript::Rendered;
#[cfg(any(test, feature = "testing"))]
use crate::transport::envelope::Subject;

/// Where one turn-end frame's settled span sits, in the conversation's own
/// message numbering (`dropped + index`).
#[derive(Clone, Copy)]
struct TurnEndMark {
    seq: u64,
    from: usize,
    to: usize,
}

/// How many turn-end spans a copy remembers. A connection lagging a few
/// frames behind the fold still finds its own frame's span; an older one
/// keeps its live frames and recovers on a reconnect snapshot or a later
/// reader page (the newest-page `more` the client used to pull at each turn
/// end is gone). The bound is best-effort: past it a delta is skipped and
/// logged rather than rebuilt from the transcript.
const TURN_END_MARKS: usize = 8;

/// One seat's conversation: the messages, where its turns sit and how many
/// times it has compacted.
///
/// All three come out of one read and one fold, so a page cut on the fold's
/// boundaries and a record built from `messages` cannot disagree about where a
/// turn begins, and the count cannot describe a different conversation than
/// the one held.
pub struct Conversation {
    window: Window,
    /// The fold's boundaries and task endings, which a page is cut on.
    ///
    /// **Nothing but those is held**, because the transport draws nothing: a
    /// client folds the frames a page hands it, so the boundaries are what a
    /// page here is cut on and the endings are what its turns carry.
    rendered: Rendered,
    compaction_count: u32,
    /// The base a page cursor is measured from: the messages the cap has
    /// dropped off the front, ever - or the positive base a [`Self::tail`]
    /// copy carries when its front is a cut.
    ///
    /// **A page cursor is measured against this rather than against the held
    /// list.** A cursor names a message in the conversation's own numbering,
    /// which a drop does not move, so a cursor that outlived one still names
    /// the message it meant - and one naming a message the drop has taken is
    /// answered with the floor rather than with whatever now sits at its old
    /// place in the list. **Every reader uses it as that base or as a
    /// threshold, never as a count** (`page_within`'s subtraction,
    /// `floor_cursor`, and `below_the_floor`'s comparison), which is what lets
    /// a rebuilt copy carry a base it cannot count.
    dropped: usize,
    /// The newest frame number this copy reflects, which a reseed resets.
    ///
    /// **An answer's number is taken from it**, because a reseed lands before
    /// the fold's reset mark and a pre-seal number would have the client skip
    /// the new run's first frames (#2443).
    watermark: u64,
    /// The messages moved since the fold last ran.
    ///
    /// **Memoized rather than made incremental**, because making it
    /// incremental means deciding where a turn begins from the appended
    /// message alone - a second turn-boundary rule, which is the drift
    /// `turn_ranges`' own doc exists to prevent. One rule in one place, and
    /// it runs when the messages changed rather than once per request.
    ///
    /// **And it never runs under this lock.** The socket folds the core's
    /// stream in ONE task for every seat, so a fold holding a seat's lock
    /// stalls update delivery for every client on every seat.
    /// [`Held::fold`] is where it runs instead.
    dirty: bool,
    /// The messages are out being folded, so what is here is half a state.
    ///
    /// **A reader must wait rather than look.** A fold takes the messages out
    /// in O(1), renders them off the lock, and puts them back with the spans,
    /// so between those two the seat reads as no messages against the
    /// PREVIOUS fold's boundaries, and a page sliced on those walks off the
    /// end of an empty list. Two requests on one seat is the ordinary case
    /// for that, not an exotic one.
    folding: bool,
    /// The uuids of the delivery rows this transport forged.
    ///
    /// **A forged row is a frame no transcript has**, and nothing about its
    /// shape says so - it is a user row like the prompt it draws. Only the
    /// site that forged it knows, which is why the set lives here rather than
    /// in the row rule. [`Conversation::has_a_row`] is what reads it: a walk
    /// below the window names this seat's oldest row TO THE FILE, and naming
    /// one the file never wrote answers the read nothing - which reads as the
    /// end of the history.
    forged: std::collections::HashSet<String>,
    /// The occupant this copy was last seeded for.
    ///
    /// **What tells a copy of the previous run from the current one.** A seal
    /// is minted by the fanout and applied by the fold, and a read landing
    /// between the two would otherwise pair the new epoch's count with the old
    /// run's rows: a copy whose occupant is not the seat's is no copy at all.
    occupant: Option<forge_primitives::SessionId>,
    /// Whether the seat's turn is in flight right now, folded off the frames
    /// this copy has seen (`liveness_of` - the delivered rule: the model's
    /// own frames open a turn, its `Result` or error closes it).
    ///
    /// **The fold's caller carries this**, because the frame that would say it
    /// directly (`session_state_changed`) is never sent: the fold reads it as
    /// "the open turn the frames describe is live", which is what keeps a
    /// mid-call delivery from being cut off from a result that has not
    /// streamed yet (#2379).
    live: bool,
    /// Where the stream opens turns, folded over every frame this copy has
    /// seen rather than over the window: a cut moves the window's front, not
    /// the rule that says which frame opens a turn.
    scan: TurnScan,
    /// The thinking growth a cut took out of the turn open at the window's
    /// end, which the page serving that turn carries back into its first
    /// counter.
    ///
    /// **It never crosses a turn.** A `Result` closes the turn it belonged to,
    /// and a frame that opens a turn starts the next one with nothing carried.
    dropped_thinking: f64,
    /// The newest turn-end spans this copy applied, by the frame's seq.
    ///
    /// **Keyed by seq, not one running cursor**: the socket's fold and every
    /// connection read the same update stream, so the fold can be a few frames
    /// ahead of a connection handling a turn-end update; a single running span
    /// would already name a later turn end's span.
    turn_ends: std::collections::VecDeque<TurnEndMark>,
    /// The absolute position the next turn-end span starts from: where the
    /// last recorded turn end sat (or the seed's end).
    settled_to: usize,
    /// The stream epoch this copy reflects: the epoch stamped on the seal that
    /// reseeded it (or the seat's current epoch when a fresh copy is
    /// installed), so a settled-turn build validates the span it reads
    /// against the epoch its turn-end frame was minted in.
    stream_epoch: u64,
    /// This copy's generation. A fresh copy takes the seat's next generation
    /// and a reseed bumps it; a settled-turn snapshot captures it with the
    /// rows, and the cache refuses a write whose generation is no longer the
    /// seat's.
    generation: u64,
}

impl Conversation {
    /// A conversation from the history a connect or a resume carried.
    ///
    /// **It does not fold.** The spans come from the next
    /// [`Held::fold`], which runs on a blocking task; folding here would run
    /// an 18 ms render on whatever task built this, and that task is the
    /// socket's single stream folder.
    ///
    /// `carried` is the floor `history` arrives with: the messages the read it
    /// came from left behind a window that was taken before the history
    /// crossed (see [`Conversation::seed`]), so a window handed over on its
    /// own still tells the whole conversation's numbering.
    pub fn new(messages: Vec<Message>, compaction_count: u32, carried: usize) -> Self {
        // **The history is converted in place before the cut**, so what is
        // weighed and kept is the shape this copy holds rather than the shape
        // the wire carried; and the cut is still what bounds what the copy
        // costs, so a resume's transient is the history it handed over plus a
        // window rather than two transcripts.
        //
        // The liveness is read before the cut, off the same frames: the
        // seed's own ladder is what a copy materialised mid-turn reads from
        // before any frame arrives.
        let live = live_of_seed(&messages);
        let blocks = as_blocks(messages);
        // **The scan is primed over the whole history**, not the window: its
        // state is what the frames before a turn left, and a cut takes frames
        // the next opening would otherwise be read under.
        let mut scan = TurnScan::default();
        for message in &blocks {
            scan.opens(message);
        }
        let (window, shed) = Window::tail_of(&blocks);
        let dropped = carried.saturating_add(shed.frames);
        let settled_to = dropped.saturating_add(window.len());
        Self {
            window,
            rendered: Rendered { turns: Vec::new(), endings: HashMap::new() },
            compaction_count,
            dropped,
            watermark: 0,
            dirty: true,
            folding: false,
            forged: std::collections::HashSet::new(),
            occupant: None,
            live,
            scan,
            // A settled turn still draws its report, so a seed keeps the debt
            // its own cut produced whether or not the turn is still open.
            dropped_thinking: shed.thinking,
            turn_ends: std::collections::VecDeque::new(),
            settled_to,
            stream_epoch: 0,
            generation: 0,
        }
    }

    /// The conversation a seat with nothing behind it answers as.
    pub fn empty() -> Self {
        Self::new(Vec::new(), 0, 0)
    }

    /// The conversation a rebuilt copy answers as when its front is a CUT:
    /// the frames this copy will hold start past the seat's first frame, so a
    /// page reaching its front must hand a cursor the transcript can answer
    /// below it rather than the `null` a client reads as the conversation's
    /// first page.
    ///
    /// **The base is a positive number, not a count.** The copy holds none of
    /// the messages below its front, so their count is unknowable here - and
    /// any positive base is exact for every cursor this copy mints, because a
    /// cursor at or under the base is answered from the transcript by the
    /// window's own oldest row rather than by arithmetic on the number
    /// (`below_the_floor`). Without it the page reaching the front hands
    /// `cursor: null`, which a client reads as the conversation's first page:
    /// a seat whose window was evicted then opens on its last few turns with
    /// no way to page above them, and the loaded window stays shorter than the
    /// viewport.
    ///
    /// **The state is the constructor's, not a later mark's**, so a rebuild
    /// path cannot apply frames before saying the front is a cut and leave the
    /// page claiming the conversation's front again.
    pub fn tail() -> Self {
        let mut conversation = Self::empty();
        conversation.dropped = 1;
        conversation.settled_to = conversation.dropped.saturating_add(conversation.window.len());
        conversation
    }

    /// The occupant this copy was last seeded for.
    pub fn occupant(&self) -> Option<&forge_primitives::SessionId> {
        self.occupant.as_ref()
    }

    /// Say which occupant this copy is for.
    pub fn set_occupant(&mut self, occupant: Option<forge_primitives::SessionId>) {
        self.occupant = occupant;
    }

    /// The newest frame number this copy reflects.
    pub fn watermark(&self) -> u64 {
        self.watermark
    }

    /// Say how far this copy is current, which a reseed resets and an applied
    /// frame advances.
    pub fn set_watermark(&mut self, seq: u64) {
        self.watermark = seq;
    }

    /// Replace the whole conversation, which is what a connect, a resume or a
    /// `/new` says: the history it carries is the truth about this seat.
    ///
    /// **It marks the fold rather than running it**, for the reason
    /// [`Conversation::new`] gives: this is reached from the stream fold, and
    /// a render there stalls every seat rather than this one.
    ///
    /// `carried` is the floor the history arrives with - the messages the read
    /// it came from left behind a window taken before it crossed, which
    /// `Connected` and `SessionReplaced` carry beside the history they hand
    /// over (a resume's read is windowed at the emit). Without it a seat
    /// reseeded from a window reports the window's own front as the
    /// conversation's, and a client's walk below it stops there instead of
    /// crossing into the transcript.
    ///
    /// **The numbering restarts**, because a connect or a resume carries a
    /// transcript READ - a row subset, not this copy's frame sequence - so an
    /// index carried over it would be off by however far the two diverge. A
    /// cursor from before resolves by its own number again and is answered
    /// from the floor when that number falls below the front the new window
    /// starts at.
    pub fn seed(&mut self, messages: Vec<Message>, compaction_count: u32, carried: usize) {
        // **Converted before the cut.** The copy a seat already holds went
        // through `as_blocks` at its own seed, so a `<task-notification>` row
        // and the block it converts to are one frame. The cut then runs over
        // the converted history, so the window it keeps is the one weighed.
        let live = live_of_seed(&messages);
        let blocks = as_blocks(messages);
        let mut scan = TurnScan::default();
        for message in &blocks {
            scan.opens(message);
        }
        let (kept, shed) = Window::tail_of(&blocks);
        self.live = live;
        self.window = kept;
        self.scan = scan;
        self.dropped_thinking = shed.thinking;
        // **The boundaries go with the messages they describe.** The fold's
        // turns name a prefix of the messages, and a reader that saw the new
        // list under the old boundaries would slice off the end of it.
        // Clearing them makes the pair consistent at every instant; the next
        // fold rebuilds them.
        self.rendered.turns.clear();
        self.rendered.endings.clear();
        self.dropped = carried.saturating_add(shed.frames);
        self.settled_to = self.dropped.saturating_add(self.window.len());
        self.turn_ends.clear();
        // A frame whose id is no longer held cannot be met again, so the set
        // that answers "did forge forge this" holds only what the seat keeps.
        self.forged.retain(|id| self.window.messages().iter().any(|m| frame_id(m) == Some(id)));
        self.compaction_count = compaction_count;
        self.watermark = 0;
        self.dirty = true;
    }

    /// One frame the session emitted.
    pub fn append(&mut self, message: Message) {
        self.push(message);
    }

    /// One row this transport forged for display, which no transcript holds.
    ///
    /// **Forged rows are frames the file counts no row for**, and nothing
    /// about their shape says so - a delivery row is a user row like the
    /// prompt it draws. So the seat keeps their ids, and [`Self::has_a_row`]
    /// answers with them: a walk below the floor names the seat's oldest row
    /// to the file, and one the file never wrote answers nothing.
    pub fn append_forged(&mut self, message: Message) {
        if let Some(id) = frame_id(&message) {
            self.forged.insert(id.to_owned());
        }
        self.push(message);
    }

    /// Whether a transcript row carries `message`: the kinds the row rule
    /// reads, and nothing this transport forged for display.
    ///
    /// **The seat's own answer, because half of it is the seat's.** The rule
    /// knows the kinds a file writes; only the seat knows which of its own
    /// rows it minted, and a forged row is a user row like the prompt it
    /// draws. A walk below the window needs both halves: naming the file a row
    /// it does not carry answers the read nothing, which a client draws as the
    /// end of the history.
    pub fn has_a_row(&self, message: &Message) -> bool {
        forge_workspace::has_a_transcript_row(message)
            && !frame_id(message).is_some_and(|id| self.forged.contains(id))
    }

    fn push(&mut self, message: Message) {
        // **The scan sees every frame once, in stream order**, so its answer
        // stays exact across a fold (which empties the window, never the
        // scan). A queued prompt opens a turn in the fold the window serves,
        // so it opens one for the debt too.
        let opened = opens_for_debt(&mut self.scan, &message);
        // **A boundary that arrives moves the count**, the same way the
        // session task's own count does. Without this the record reports the
        // value its last SEED carried, which is stale for every compaction
        // since - and the header reads the count while the boundary draws its
        // own row.
        if matches!(message, Message::CompactBoundary { .. }) {
            self.compaction_count = self.compaction_count.saturating_add(1);
        }
        // Every frame's own claim about the turn folds in here, the same walk
        // a seat's `DomainSession` makes: the model's frames open a turn, its
        // `Result` or error closes it, anything else says nothing.
        if let Some(said) = liveness_of(&message) {
            self.live = said == TurnLiveness::Working;
        }
        // **Before the push, so the drop pays for the room it makes.** After
        // it, this one frame is what tips the store into a doubling the drop
        // is about to throw away. Both ceilings are the window's own.
        let shed = self.window.push(message, opened);
        // **Only a new turn clears the debt.** A settled turn is still the
        // newest turn a page serves, and its report draws the figure - so the
        // debt survives a `Result` and an `Error` alike, the two turn ends
        // `liveness_of` names, and only a frame that opens the next turn
        // starts with nothing carried.
        if opened {
            self.dropped_thinking = 0.0;
        } else {
            self.dropped_thinking += shed.thinking;
        }
        if shed.frames > 0 {
            self.dropped = self.dropped.saturating_add(shed.frames);
            // A forged row the seat no longer holds cannot be met again, so
            // the set that answers "did forge forge this" keeps only what it
            // keeps.
            let held: std::collections::HashSet<&str> =
                self.window.messages().iter().filter_map(frame_id).collect();
            self.forged.retain(|id| held.contains(id.as_str()));
            // The same reason a seed clears them: the boundaries name message
            // indices, and the drop has just moved every one of them.
            self.rendered.turns.clear();
            self.rendered.endings.clear();
        }
        self.dirty = true;
    }

    /// The messages if the fold is behind them, taken in O(1).
    fn take_dirty(&mut self) -> Option<Window> {
        if !self.dirty {
            return None;
        }
        self.dirty = false;
        self.folding = true;
        Some(std::mem::take(&mut self.window))
    }

    /// Put a fold back, with whatever arrived while it ran appended.
    ///
    /// `complete` is false when the render did not reach its end, which is the
    /// guard's path: the messages are back but the boundaries installed with
    /// them describe nothing.
    fn merge_fold(&mut self, mut folded: Window, rendered: Rendered, complete: bool) {
        let folded_len = folded.len();
        folded.append(&mut self.window);
        self.window = folded;
        self.rendered = rendered;
        self.folding = false;
        // The tail arrived while the fold ran and is not in those spans, and a
        // fold that did not finish has no spans at all - either way the next
        // reader folds again rather than cutting a turn on a list that has
        // moved.
        if !complete || self.window.len() != folded_len {
            self.dirty = true;
        }
    }

    pub fn messages(&self) -> &[Message] {
        self.window.messages()
    }

    pub fn rendered(&self) -> &Rendered {
        &self.rendered
    }

    pub fn compaction_count(&self) -> u32 {
        self.compaction_count
    }

    /// Set the count a copy reports, for a copy built from a window rather
    /// than seeded: the frames in the window carry only the boundaries after
    /// its front, and the stream's own count is what the record draws.
    pub fn set_compaction_count(&mut self, count: u32) {
        self.compaction_count = count;
    }

    /// The base a page's cursor is measured from: the messages the cap has
    /// dropped off the front, or the positive base a [`Self::tail`] copy
    /// carries for a front that is a cut.
    ///
    /// **A base, never a count.** Every reader uses it as the subtraction a
    /// cursor's index is resolved with or as the threshold a below-floor ask
    /// is compared against, so a copy that cannot know how many messages lie
    /// below its front still mints exact cursors.
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// The thinking growth a cut took out of the turn open at the window's
    /// end, which a page of that turn carries back into its first counter.
    pub fn dropped_thinking(&self) -> f64 {
        self.dropped_thinking
    }

    /// What this copy weighs, as the total budget counts it.
    pub fn bytes(&self) -> usize {
        self.window.bytes()
    }

    /// The stream epoch this copy reflects.
    pub fn stream_epoch(&self) -> u64 {
        self.stream_epoch
    }

    /// This copy's generation.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Set the stream epoch and generation a fresh or reseeded copy takes.
    pub(crate) fn set_copy_state(&mut self, stream_epoch: u64, generation: u64) {
        self.stream_epoch = stream_epoch;
        self.generation = generation;
    }

    /// Move this copy to the stream epoch a frame of its seat carried.
    pub(crate) fn set_stream_epoch(&mut self, stream_epoch: u64) {
        self.stream_epoch = stream_epoch;
    }

    /// Record the span a turn-end frame settled and move the next start
    /// past it. A seq that does not advance past the newest recorded mark is
    /// a replay (or an evicted older seq replayed) and changes nothing.
    pub fn note_turn_end(&mut self, seq: u64) {
        if self.turn_ends.back().is_some_and(|last| seq <= last.seq) {
            return;
        }
        let to = self.dropped.saturating_add(self.window.len());
        let from = self.settled_to.min(to);
        self.turn_ends.push_back(TurnEndMark { seq, from, to });
        if self.turn_ends.len() > TURN_END_MARKS {
            self.turn_ends.pop_front();
        }
        self.settled_to = to;
    }

    /// The absolute span a turn-end frame settled, once this copy applied
    /// that frame.
    pub fn turn_end_span(&self, seq: u64) -> Option<(usize, usize)> {
        self.turn_ends.iter().rev().find(|mark| mark.seq == seq).map(|mark| (mark.from, mark.to))
    }
}

/// The id a frame carries, for the frames that carry one.
pub(crate) fn frame_id(message: &Message) -> Option<&str> {
    match message {
        Message::User { uuid, .. } | Message::Assistant { uuid, .. } => uuid.as_deref(),
        Message::StopHookSummary { uuid, .. } | Message::CompactBoundary { uuid, .. } => Some(uuid),
        _ => None,
    }
}

/// A history as the CLI wrote it, with its task notices in the shape a view
/// reads an ending from.
///
/// **The read converts these and the seed must too.** `notices_as_blocks` is
/// applied where a conversation is READ off disk, and a held copy seeded from
/// a connect takes the history as the WIRE carries it - so a
/// resumed seat would serve a `<task-notification>` row as the reader's own
/// words, with the ending unread and, for a notice in the same turn as its
/// call, nothing ending that call at all. Idempotent, so a history that came
/// through the read is unchanged.
fn as_blocks(messages: Vec<Message>) -> Vec<Message> {
    crate::transcript::notices_as_blocks(messages)
}

/// The delivered ladder folded over a seed's own frames: the last frame that
/// says anything about the turn wins, the way every frame appended later
/// folds in (see [`Conversation::live`]).
fn live_of_seed(messages: &[Message]) -> bool {
    messages.iter().filter_map(liveness_of).next_back() == Some(TurnLiveness::Working)
}

/// The seat locks a test probe records, with the thread that took each.
///
/// **The catch-up's applies must run off the runtime** (#3391): each takes a
/// seat's fold lock, and a long fill inside an encode's poll parks a runtime
/// worker per frame until the runtime cannot schedule anything at all. A test
/// holds this probe's window around the covered path and asserts the covered
/// seat's acquisitions landed on the blocking pool - which under a
/// `#[tokio::test]` runtime pinned to one thread is any thread but its own.
///
/// Process-wide rather than per-[`Conversations`], because [`Held::lock`]
/// cannot see the set it belongs to. **A record names the seat it locked and
/// the window it was taken in**, so a lock from any other seat or window
/// never answers a test's assertions; **one window is open at a time** in a
/// process, and the project's nextest runner - one test per process - is also
/// what keeps a task outliving its window from recording into the next one.
#[cfg(test)]
pub(crate) mod lock_probe {
    use std::sync::Mutex;
    use std::sync::MutexGuard;

    #[derive(Default)]
    struct Probe {
        armed: bool,
        generation: u64,
        /// Window, the seat it locked, the thread that took the lock, and that
        /// thread's name at the time.
        records: Vec<(u64, usize, std::thread::ThreadId, Option<String>)>,
    }

    static WINDOW: Mutex<()> = Mutex::new(());
    static PROBE: Mutex<Probe> =
        Mutex::new(Probe { armed: false, generation: 0, records: Vec::new() });

    /// One test's window over the probe.
    ///
    /// **Held for the whole window**: a second window in the same process
    /// waits here until this one closes, so two windows cannot be open at
    /// once. `Drop` closes the window, which is what keeps a test panicking
    /// between `arm` and `take` from leaving it open.
    pub(crate) struct Arm {
        _window: MutexGuard<'static, ()>,
        generation: u64,
    }

    /// Open a window, waiting for any other window in this process to close.
    pub(crate) fn arm() -> Arm {
        let window = WINDOW.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let generation = {
            let mut probe = PROBE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            probe.generation += 1;
            probe.armed = true;
            probe.generation
        };
        Arm { _window: window, generation }
    }

    /// Answer the seat and thread of every lock taken in `arm`'s window, and
    /// drop that window's records. The window itself closes when the arm
    /// leaves scope.
    pub(crate) fn take(arm: &Arm) -> Vec<(usize, std::thread::ThreadId)> {
        take_named(arm).into_iter().map(|(seat, thread, _)| (seat, thread)).collect()
    }

    /// [`take`], with the thread name recorded when the lock was taken.
    pub(crate) fn take_named(arm: &Arm) -> Vec<(usize, std::thread::ThreadId, Option<String>)> {
        let mut probe = PROBE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let records = probe
            .records
            .iter()
            .filter(|(generation, _, _, _)| *generation == arm.generation)
            .map(|(_, seat, thread, name)| (*seat, *thread, name.clone()))
            .collect();
        probe.records.retain(|(generation, _, _, _)| *generation != arm.generation);
        records
    }

    impl Drop for Arm {
        fn drop(&mut self) {
            let mut probe = PROBE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            probe.armed = false;
            probe.records.retain(|(generation, _, _, _)| *generation != self.generation);
        }
    }

    /// Record one seat's fold lock, taken on this thread.
    pub(super) fn record(seat: usize) {
        let mut probe = PROBE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if probe.armed {
            let generation = probe.generation;
            probe.records.push((
                generation,
                seat,
                std::thread::current().id(),
                std::thread::current().name().map(str::to_owned),
            ));
        }
    }
}

/// One seat's conversation, and the fold that may be running over it.
///
/// **Two locks, because a fold must not be held against the stream and a
/// reader must not see half of one.** A fold takes the messages out in O(1)
/// under the mutex, renders them outside it - so the socket's single stream
/// folder never waits on a render - and puts them back under the mutex with
/// the spans. Between those two the seat holds no messages and the PREVIOUS
/// fold's boundaries, and a page sliced on those walks off the end of an
/// empty list.
///
/// So the mutex is paired with a condvar: a reader waits out a fold in
/// progress rather than looking at it. The wait is on the reader's own
/// blocking task, and it is bounded by one render.
pub struct Held {
    conversation: Mutex<Conversation>,
    folded: Condvar,
    /// What this copy weighs, kept beside the conversation so the total
    /// budget reads it without locking the seat.
    bytes: std::sync::atomic::AtomicUsize,
    /// When this seat was last touched, for the total budget's LRU.
    ///
    /// **A monotonic counter rather than a clock**, so two seats touched in
    /// the same instant still order. The counter lives on [`Conversations`].
    last_touch: std::sync::atomic::AtomicU64,
    /// The stream epoch this copy reflects, **readable without the fold
    /// lock**, so a settled-turn build's catch-up can check it on the runtime
    /// worker without waiting on the fold condvar. It moves under the same
    /// lock as the conversation's own `stream_epoch` so the two never
    /// disagree about which epoch the copy's rows belong to.
    stream_epoch: std::sync::atomic::AtomicU64,
    /// The occupant this copy belongs to, **readable without the fold lock**.
    ///
    /// A reader deciding whether a held copy is the seat's must not queue
    /// behind a fold: [`Held::lock`] waits on the fold's condvar, and that
    /// wait on a runtime worker is the starvation the transport spent a cut
    /// removing from its loop (row a40b8164). The value moves only where the
    /// conversation's own occupant does, in [`Conversations::reseed`].
    occupant: std::sync::RwLock<Option<forge_primitives::SessionId>>,
    /// How many readers have taken this copy's lock. **Test-only**: a path
    /// that must touch no conversation (the board's read) asserts the
    /// counter does not move, which is the one way to prove an absence no
    /// timing check can.
    #[cfg(any(test, feature = "testing"))]
    locks_taken: std::sync::atomic::AtomicU64,
}

impl Held {
    pub fn new(conversation: Conversation) -> Self {
        let bytes = conversation.bytes();
        let occupant = conversation.occupant().cloned();
        let stream_epoch = conversation.stream_epoch();
        Self {
            conversation: Mutex::new(conversation),
            folded: Condvar::new(),
            bytes: std::sync::atomic::AtomicUsize::new(bytes),
            last_touch: std::sync::atomic::AtomicU64::new(0),
            stream_epoch: std::sync::atomic::AtomicU64::new(stream_epoch),
            occupant: std::sync::RwLock::new(occupant),
            #[cfg(any(test, feature = "testing"))]
            locks_taken: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// The stream epoch this copy reflects, read without the fold lock.
    pub(crate) fn stream_epoch(&self) -> u64 {
        self.stream_epoch.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Move the copy's stream epoch and its lock-free mirror together. The
    /// caller holds the fold lock through `conversation`.
    fn move_stream_epoch(&self, conversation: &mut Conversation, epoch: u64) {
        conversation.set_stream_epoch(epoch);
        self.stream_epoch.store(epoch, std::sync::atomic::Ordering::Release);
    }

    /// How many readers have taken this copy's lock. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn locks_taken(&self) -> u64 {
        self.locks_taken.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// What this copy weighs, without locking the seat.
    pub fn bytes(&self) -> usize {
        self.bytes.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// When this seat was last touched, without locking the seat.
    pub fn last_touch(&self) -> u64 {
        self.last_touch.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Say this seat was just touched, at `seq`.
    pub fn touch(&self, seq: u64) {
        self.last_touch.store(seq, std::sync::atomic::Ordering::Relaxed);
    }

    /// Re-read the seat's weight from its conversation, answering the delta
    /// against what the budget last counted.
    fn reweigh(&self, conversation: &Conversation) -> isize {
        let new = conversation.bytes();
        let old = self.bytes.swap(new, std::sync::atomic::Ordering::Relaxed);
        new.cast_signed() - old.cast_signed()
    }

    /// Whether this copy belongs to the seat's current occupant.
    ///
    /// **A copy with no occupant matches anything, and so does a header
    /// naming nobody**: a transcript that named no session seeds a copy with
    /// no occupant, and a sleeping seat's header names no run - neither is
    /// discarded for lacking a fact nothing ever recorded.
    pub fn holds_occupant(&self, occupant: Option<&forge_primitives::SessionId>) -> bool {
        // **Never the fold lock**: this runs on async paths deciding whether
        // a copy is the seat's, and the fold lock waits on a condvar.
        let held = self.occupant.read().unwrap_or_else(PoisonError::into_inner);
        match (held.as_ref(), occupant) {
            (Some(held), Some(current)) => held == current,
            _ => true,
        }
    }

    /// Whether this copy is proven to belong to the seat's current occupant.
    ///
    /// **Stricter than [`Self::holds_occupant`]: both sides must name an
    /// occupant and they must agree.** A copy with no recorded occupant
    /// cannot prove its epoch's seal landed, so a pending seal-with-rows
    /// still refuses rather than rebuilding a tail over history it cannot
    /// carry.
    pub fn sealed_for(&self, occupant: Option<&forge_primitives::SessionId>) -> bool {
        // **Never the fold lock**, for the same reason as `holds_occupant`.
        let held = self.occupant.read().unwrap_or_else(PoisonError::into_inner);
        match (held.as_ref(), occupant) {
            (Some(held), Some(current)) => held == current,
            _ => false,
        }
    }

    /// Say which occupant this copy is for, **moving the lock-free mirror
    /// with the conversation it mirrors**.
    ///
    /// **The pair moves together or not at all**: the mirror is what a reader
    /// deciding "is this copy the seat's?" reads without the fold lock, so a
    /// writer that set one half would leave the other answering for the
    /// previous run. The caller holds the fold lock through `conversation`.
    fn reseat(
        &self,
        conversation: &mut Conversation,
        occupant: Option<&forge_primitives::SessionId>,
    ) {
        if let Some(occupant) = occupant {
            conversation.set_occupant(Some(occupant.clone()));
        }
        *self.occupant.write().unwrap_or_else(PoisonError::into_inner) =
            conversation.occupant().cloned();
    }

    /// The conversation, waiting out a fold that is running over it.
    pub fn lock(&self) -> std::sync::MutexGuard<'_, Conversation> {
        #[cfg(any(test, feature = "testing"))]
        self.locks_taken.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // **Which seat and thread take the fold lock is a test's question**:
        // the catch-up's applies must run under `spawn_blocking`, so no
        // acquisition may land on a runtime worker (#3391).
        #[cfg(test)]
        lock_probe::record(std::ptr::from_ref(self).addr());
        let mut conversation = self.conversation.lock().unwrap_or_else(PoisonError::into_inner);
        while conversation.folding {
            conversation = self.folded.wait(conversation).unwrap_or_else(PoisonError::into_inner);
        }
        conversation
    }

    /// Put a fold's result back and wake every reader waiting on it.
    fn install(&self, window: Window, rendered: Rendered, complete: bool) {
        let mut conversation = self.conversation.lock().unwrap_or_else(PoisonError::into_inner);
        conversation.merge_fold(window, rendered, complete);
        self.folded.notify_all();
    }

    /// Fold if needed, then read, retrying once if a reseed landed in between.
    ///
    /// **Two acquisitions, and the gap between them is why this retries.** A
    /// `Connected` or a `/resume` can replace the conversation
    /// between the fold and the read, and what a reader then holds is the new
    /// messages against boundaries the fold cleared - one turn covering the
    /// whole conversation rather than a window of them. The retry closes the
    /// common case; a second reseed inside the second window still gets
    /// through, which is stated in the PR rather than claimed away.
    pub fn read<T>(&self, read: impl FnOnce(&Conversation) -> T) -> T {
        for _ in 0..2 {
            self.fold();
            let conversation = self.lock();
            if conversation.dirty {
                drop(conversation);
                continue;
            }
            return read(&conversation);
        }
        read(&self.lock())
    }

    /// Fold if the messages moved, outside the lock and off the reactor.
    ///
    /// The caller is a blocking task that has nothing else to do with the
    /// conversation until this returns.
    pub fn fold(&self) {
        let Some(taken) = Folding::begin(self) else {
            return;
        };
        let rendered = crate::transcript::render(taken.messages(), taken.live());
        taken.finish(rendered);
    }
}

/// The messages a fold has taken out, and the promise that they go back.
///
/// **This is a guard rather than a straight-line take-and-restore because
/// the render between them is a place a panic can land**, and a panic there
/// with no guard is out of all proportion to its trigger: the messages are
/// dropped, `folding` stays set, and `notify_all` is never reached - so every
/// reader of the seat parks in [`Held::lock`] on a notification that never
/// comes, and the seat is wedged for the process's life. Through
/// [`Conversations::apply`] the same lock is the socket's single stream
/// folder, so it is every client on every seat that stops being delivered to
/// rather than one page.
///
/// With the guard, a panic costs one bad fold: the messages go back, the
/// boundaries are left for the next fold to rebuild, and the readers wake.
struct Folding<'a> {
    held: &'a Held,
    window: Option<Window>,
    live: bool,
}

impl<'a> Folding<'a> {
    /// Take the window if a fold is due, or `None` when there is nothing to
    /// do - a fold already running, or nothing moved.
    fn begin(held: &'a Held) -> Option<Self> {
        let mut conversation = held.conversation.lock().unwrap_or_else(PoisonError::into_inner);
        // A fold already running owns the messages; this caller has nothing
        // to do, and waiting here would be waiting on a peer rather than on
        // work it can start.
        if conversation.folding {
            return None;
        }
        let window = conversation.take_dirty()?;
        // Read with the window, under the same lock: the state the fold is
        // handed is the seat's own at the moment its messages went out.
        let live = conversation.live;
        Some(Self { held, window: Some(window), live })
    }

    /// The messages this fold took.
    fn messages(&self) -> &[Message] {
        self.window.as_ref().map_or(&[], Window::messages)
    }

    /// Whether the seat's turn was in flight when the window went out.
    fn live(&self) -> bool {
        self.live
    }

    /// Put the fold back and wake the readers.
    fn finish(mut self, rendered: Rendered) {
        let window = self.window.take().unwrap_or_default();
        self.held.install(window, rendered, true);
    }
}

impl Drop for Folding<'_> {
    /// Unwinding out of the render: the messages go back, and the seat stays
    /// due a fold so the next read rebuilds the boundaries.
    fn drop(&mut self) {
        let Some(window) = self.window.take() else {
            return;
        };
        self.held.install(
            window,
            // No boundaries: the fold did not reach its end, so the next one
            // rebuilds them rather than this leaving half of one behind.
            Rendered { turns: Vec::new(), endings: HashMap::new() },
            false,
        );
    }
}

/// How many built settled-turn deltas are shared across connections.
///
/// **Outside `[server] conversation_memory_budget_bytes`.** The cache holds
/// at most this many encoded `SettledTurns` frames; each entry's turns obey
/// `[server] more_page_cap_kb` (the sum of the served `TurnWire` bytes; the
/// whole turn end when that is 0), and the encoded `SettledTurns` frame adds
/// the JSON envelope overhead around those turns; a single frame over the
/// budget is still served because the builder keeps at least one. So the
/// entry count is its own bound rather than part of the conversation budget;
/// `configuration.md` documents the two together.
const SETTLED_DELTA_CACHE: usize = 8;

/// The key of one built settled-turn delta: everything the frame is a pure
/// function of.
///
/// The budget and cap are part of it so a subscriber under a reloaded setting
/// gets its own frame rather than one built for the previous caps; the epoch
/// and occupant keep a reused seq on a new stream run from matching the
/// previous run's frame.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct SettledDeltaKey {
    slot: SessionSlot,
    seq: u64,
    epoch: u64,
    occupant: Option<forge_primitives::SessionId>,
    budget: usize,
    cap: usize,
}

impl SettledDeltaKey {
    pub(crate) fn new(
        slot: &SessionSlot,
        seq: u64,
        epoch: u64,
        occupant: Option<&forge_primitives::SessionId>,
        budget: usize,
        cap: usize,
    ) -> Self {
        Self { slot: slot.clone(), seq, epoch, occupant: occupant.cloned(), budget, cap }
    }
}

/// One built `SettledTurns` frame, shared between connections subscribed to
/// the same seat's turn end.
///
/// **Encoded once per wire form a connection asks for.** The serialised text
/// is kept with a lazily filled frame for each `deflate` flag, so the second
/// subscriber clones cheap bytes rather than re-encoding or re-compressing
/// the delta.
pub(crate) struct SettledFrames {
    text: Arc<str>,
    plain: std::sync::OnceLock<WsMessage>,
    deflated: std::sync::OnceLock<WsMessage>,
}

impl SettledFrames {
    pub(crate) fn new(text: Arc<str>) -> Self {
        Self { text, plain: std::sync::OnceLock::new(), deflated: std::sync::OnceLock::new() }
    }

    /// The serialised `SettledTurns` JSON body.
    pub(crate) fn text(&self) -> Arc<str> {
        Arc::clone(&self.text)
    }

    /// The encoded frame for this wire form, when one connection already
    /// built it.
    pub(crate) fn cached(&self, deflate: bool) -> Option<WsMessage> {
        let cell = if deflate { &self.deflated } else { &self.plain };
        cell.get().cloned()
    }

    /// Keep one connection's encoded frame for the next subscriber in the
    /// same wire form.
    pub(crate) fn remember(&self, deflate: bool, frame: WsMessage) {
        let cell = if deflate { &self.deflated } else { &self.plain };
        let _ = cell.set(frame);
    }
}

/// One cached settled-turn delta: its key, the copy generation it was built
/// under, and the shared frames, or `None` when the span settled nothing.
struct SettledDeltaEntry {
    key: SettledDeltaKey,
    /// The copy generation the delta was built under. A write whose
    /// generation is no longer the seat's is refused, and an entry built for
    /// an older copy is dropped when an outcome is rejected as stale.
    generation: u64,
    /// The serialised frame and its per-wire-form encoding, or `None` when
    /// the span settled nothing.
    frames: Option<Arc<SettledFrames>>,
}

impl SettledDeltaEntry {
    fn matches(&self, key: &SettledDeltaKey) -> bool {
        self.key == *key
    }
}

/// What the settled-delta cache answered for one turn end.
pub(crate) enum SettledDeltaLookup {
    /// Nothing cached for this key.
    Miss,
    /// The span settled nothing, so no frame is sent.
    Nothing,
    /// The serialised `SettledTurns` frame, in each wire form it has been
    /// encoded for.
    Frame(Arc<SettledFrames>),
}

/// One settled-turn delta build in flight, so a second connection asking for
/// the same key waits for the first build's result rather than building the
/// same frame again.
pub(crate) struct SettledFlight {
    done: tokio::sync::watch::Sender<bool>,
    /// How many callers are parked on this flight; test-only observation of
    /// the single-flight path.
    #[cfg(any(test, feature = "testing"))]
    waiters: std::sync::atomic::AtomicUsize,
}

impl SettledFlight {
    fn new() -> Self {
        let (done, _) = tokio::sync::watch::channel(false);
        Self {
            done,
            #[cfg(any(test, feature = "testing"))]
            waiters: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Wait, up to `within`, for the owning build to release its claim.
    pub(crate) async fn wait(&self, within: std::time::Duration) {
        #[cfg(any(test, feature = "testing"))]
        self.waiters.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let mut done = self.done.subscribe();
        if !*done.borrow() {
            let _ = tokio::time::timeout(within, done.changed()).await;
        }
        #[cfg(any(test, feature = "testing"))]
        self.waiters.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }

    #[cfg(any(test, feature = "testing"))]
    fn waiting(&self) -> usize {
        self.waiters.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// The claim one caller took on a settled delta's build.
pub(crate) enum SettledDeltaClaim {
    /// The key was already cached; nothing to build.
    Cached(SettledDeltaLookup),
    /// The caller owns the build. Hold the guard until the outcome is cached
    /// (or the build gives up), so the claim is released however it ends.
    Owner(SettledFlightGuard),
    /// Another connection is building this key; wait on the flight and look
    /// the cache up again.
    Wait(Arc<SettledFlight>),
}

/// The guard that releases an owned build claim however the build ended,
/// including a panic.
pub(crate) struct SettledFlightGuard {
    cache: Arc<Mutex<SettledDeltaCache>>,
    key: SettledDeltaKey,
    flight: Arc<SettledFlight>,
}

impl Drop for SettledFlightGuard {
    fn drop(&mut self) {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.flights.get(&self.key).is_some_and(|held| Arc::ptr_eq(held, &self.flight)) {
            cache.flights.remove(&self.key);
        }
        self.flight.done.send_replace(true);
    }
}

/// The bounded cross-connection cache of built settled-turn deltas and the
/// copy metadata that guards it.
#[derive(Default)]
struct SettledDeltaCache {
    entries: std::collections::VecDeque<SettledDeltaEntry>,
    /// Each seat's current copy generation: bumped whenever its copy is
    /// reseeded, freshly inserted, replaced or evicted. A build captures the
    /// generation with its snapshot and only writes while it still stands.
    generations: HashMap<SessionSlot, u64>,
    /// Each seat's stream epoch: bumped each time a `Connected` or
    /// `SessionReplaced` seal is applied to the seat, and stamped onto the
    /// copies built for it. A settled build refuses a frame whose epoch does
    /// not match the copy it is about to read.
    epochs: HashMap<SessionSlot, u64>,
    /// One build in flight per key, so concurrent subscribers share one build.
    flights: HashMap<SettledDeltaKey, Arc<SettledFlight>>,
}

/// One seat's retained dispatch frames, keyed by the dispatch id a parented
/// frame names.
///
/// **The chat copy holds main frames only.** A parented frame feeds this
/// store instead, and an expanded agent row reads it on demand. The store is
/// charged in the same denomination as the copy, counted in the transport's
/// total, and cleared and evicted with the seat's copy.
#[derive(Default)]
pub(crate) struct DispatchStore {
    by_dispatch: HashMap<String, DispatchEntry>,
    /// Charged bytes across every dispatch of this seat.
    charged: usize,
    /// **A fill's rebuild is in flight for this seat.** The store is cleared
    /// and refilled frame by frame under the fill lock; until the rebuilt
    /// copy replaces it, `dispatch_snapshot` answers `None` so no reader can
    /// observe the half-rebuilt store and answer from it.
    rebuilding: bool,
}

/// One retained parented frame and the bytes it was charged when it entered,
/// so dropping the oldest needs no re-serialisation.
type ChargedFrame = (Arc<Message>, usize);

/// How many own frames one dispatch keeps: its call-frame witness plus at
/// most the newest own task lifecycle frame of each kind, so repeated
/// `task_progress` updates coalesce to the newest and the store's own charge
/// stays bounded through the dispatch's life. **The witness keeps its entry
/// alive through trim, but not the seat's byte cap**: a seat store still
/// over its byte cap with only witness-only entries left evicts those
/// entries whole, heaviest first, so the per-seat cap bounds the store
/// on a long-lived seat too.
const DISPATCH_OWN_CAP: usize = 4;

/// What an own frame is: the Task/Agent call frame that witnesses the
/// dispatch's start, or one of its own task lifecycle frames.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OwnKind {
    Witness,
    TaskStarted,
    TaskProgress,
    TaskNotification,
}

/// One own frame with the bytes it was charged when it entered, so a
/// coalesce or trim needs no re-serialisation.
struct OwnFrame {
    message: Arc<Message>,
    charge: usize,
    kind: OwnKind,
}

/// The kind of a dispatch-own frame: its task lifecycle subtype, or the
/// call-frame witness for anything else that opens a dispatch.
fn own_frame_kind(message: &Message) -> OwnKind {
    match message {
        Message::TaskStarted { .. } => OwnKind::TaskStarted,
        Message::TaskProgress { .. } => OwnKind::TaskProgress,
        Message::TaskNotification { .. } => OwnKind::TaskNotification,
        _ => OwnKind::Witness,
    }
}

/// Whether `message` is a dispatch's call-frame witness rather than one of
/// its task lifecycle frames. A page fit drops task frames explicitly and
/// never the witness.
pub(crate) fn own_frame_is_witness(message: &Message) -> bool {
    own_frame_kind(message) == OwnKind::Witness
}

/// One dispatch's retained frames, newest kept.
pub(crate) struct DispatchEntry {
    /// The newest parented frames, oldest first, within the per-dispatch
    /// caps. Cursor and page-cut arithmetic count these and never `own`.
    /// **A deque of shared pointers with their charge**: dropping the oldest
    /// is `pop_front` and a snapshot clones pointers only.
    messages: VecDeque<ChargedFrame>,
    /// The frames the dispatch itself owns as they crossed the main stream:
    /// its Task/Agent call frame (the brief and model it launched with) and
    /// its own task lifecycle frames, bounded to [`DISPATCH_OWN_CAP`] by kind
    /// coalescing. **Prepend to every page, ahead of the parented slice, and
    /// keep out of cursor and cut arithmetic.**
    own: Vec<OwnFrame>,
    /// Charged bytes of `messages` and `own`.
    charged: usize,
    /// Whether any older parented frame was dropped by a cap, so a read past
    /// the store's oldest frame falls to the sidecar instead of ending.
    trimmed_older: bool,
    /// Whether the dispatch's own Task/Agent call frame was seen in the fold
    /// seam. **What makes the store complete**: a store born mid-stream, or
    /// rebuilt from a ring tail that starts after that call, never saw it and
    /// cannot claim no older frames exist outside.
    witnessed_start: bool,
}

impl DispatchEntry {
    /// How many frames the entry's count ceiling counts: parented frames and
    /// own frames together.
    fn frame_count(&self) -> usize {
        self.messages.len().saturating_add(self.own.len())
    }

    /// Whether a ceiling trim has any frame it may drop: an oldest parented
    /// frame, or a non-witness own frame (the call-frame witness is never
    /// dropped).
    fn has_droppable(&self) -> bool {
        !self.messages.is_empty() || self.own.iter().any(|frame| frame.kind != OwnKind::Witness)
    }

    /// Drop the oldest frame this entry may lose - its oldest parented frame
    /// first (marking coverage trimmed), else its oldest non-witness own
    /// frame (oldest dropped, newest kept) - answering the bytes it was
    /// charged.
    fn pop_droppable(&mut self) -> Option<usize> {
        if let Some((_, charge)) = self.messages.pop_front() {
            self.trimmed_older = true;
            return Some(charge);
        }
        let at = self.own.iter().position(|frame| frame.kind != OwnKind::Witness)?;
        Some(self.own.remove(at).charge)
    }

    /// Whether the entry's only frames are its call-frame witness: nothing
    /// inside it is droppable, so an eviction takes the whole entry. An entry
    /// with no frames at all is not witness-only.
    fn is_witness_only(&self) -> bool {
        self.messages.is_empty()
            && !self.own.is_empty()
            && self.own.iter().all(|frame| frame.kind == OwnKind::Witness)
    }
}

/// The retained frames of one dispatch, shared pointers copied out from under
/// the store's lock for the read handler's page cut.
pub(crate) struct DispatchSnapshot {
    pub(crate) messages: Vec<Arc<Message>>,
    pub(crate) own: Vec<Arc<Message>>,
    /// The stored charge of each own frame, parallel to `own`, so a read can
    /// size its parented cut before serialising the own values.
    pub(crate) own_charges: Vec<usize>,
    pub(crate) trimmed_older: bool,
    pub(crate) witnessed_start: bool,
}

/// The dispatch ids an assistant frame opens: the `Task`/`Agent` tool_use
/// blocks it carries. An unparented frame opens a dispatch of its own, and a
/// parented frame's call opens a nested dispatch under the one it ran in.
pub(crate) fn dispatch_calls(message: &Message) -> impl Iterator<Item = &str> {
    let content: &[forge_primitives::ContentBlock] = match message {
        Message::Assistant { message: envelope, .. } => &envelope.content,
        _ => &[],
    };
    content.iter().filter_map(|block| match block {
        forge_primitives::ContentBlock::ToolUse { id, name, .. }
        | forge_primitives::ContentBlock::ServerToolUse { id, name, .. }
            if name == "Task" || name == "Agent" =>
        {
            Some(id.as_str())
        }
        _ => None,
    })
}

/// A copy of a call frame fit to stand as a dispatch's own frame: an own frame
/// is unparented, even when the call was made inside another dispatch, so the
/// client reads its brief and model as the row's own launch facts rather than
/// skipping it as a parented child row.
fn own_call_frame(message: &Message) -> Message {
    let mut frame = message.clone();
    if let Message::Assistant { parent_tool_use_id, .. } = &mut frame {
        *parent_tool_use_id = None;
    }
    frame
}

/// The dispatch a main-thread task lifecycle frame names as its own call,
/// when it names one. A backgrounded command's task names its Bash call and
/// no dispatch, so only an entry already opened by a Task/Agent call takes
/// these frames.
pub(crate) fn own_task_call(message: &Message) -> Option<&str> {
    if forge_primitives::messages::dispatch_parent(message).is_some() {
        return None;
    }
    let tool_use_id = match message {
        Message::TaskStarted { tool_use_id, .. }
        | Message::TaskProgress { tool_use_id, .. }
        | Message::TaskNotification { tool_use_id, .. } => tool_use_id.as_deref(),
        _ => None,
    };
    tool_use_id.filter(|id| !id.trim().is_empty())
}

/// Drop the frames a dispatch's ceilings no longer admit: the oldest parented
/// frames of `dispatch` first, then non-witness own frames oldest-first once
/// no parented frame is left (the call-frame witness is never dropped).
/// Over the per-seat ceiling the oldest frames go from whichever dispatch
/// holds the most charged bytes until the seat fits; the per-seat loop skips
/// an entry whose only frame is the witness. Once no entry holds a droppable
/// frame and the store is still over its byte cap, witness-only entries evict
/// whole, heaviest first. Answers the charged bytes dropped.
fn trim_dispatch_store(
    store: &mut DispatchStore,
    dispatch: &str,
    cap_count: usize,
    dispatch_cap_bytes: usize,
    seat_cap_bytes: usize,
) -> usize {
    let mut dropped = 0usize;
    if let Some(entry) = store.by_dispatch.get_mut(dispatch) {
        // The per-dispatch ceilings: drop the oldest frames until the
        // dispatch fits both its count and its byte cap. The count spans
        // parented and own frames; a non-witness own frame may be dropped
        // once no parented frame is left, and the witness is never dropped.
        while entry.frame_count() > cap_count || entry.charged > dispatch_cap_bytes {
            let Some(charge) = entry.pop_droppable() else {
                break;
            };
            let removed = charge.min(entry.charged);
            entry.charged = entry.charged.saturating_sub(removed);
            store.charged = store.charged.saturating_sub(removed);
            dropped = dropped.saturating_add(removed);
        }
    }
    // The per-seat ceiling: drop oldest frames from the dispatch holding the
    // most charged bytes until the seat is under it. **A max-heap of the
    // droppable entries keeps the heaviest at hand**, updated as charges move,
    // so each pop mutates by borrowed key without rescanning the map or
    // cloning an id per frame. An entry whose only frames are its witness is
    // not a victim here: nothing in it may be dropped.
    if store.charged > seat_cap_bytes {
        let mut droppable: std::collections::BinaryHeap<(usize, String)> = store
            .by_dispatch
            .iter()
            .filter(|(_, entry)| entry.has_droppable())
            .map(|(id, entry)| (entry.charged, id.clone()))
            .collect();
        while store.charged > seat_cap_bytes {
            let Some((_, id)) = droppable.pop() else {
                break;
            };
            let Some(entry) = store.by_dispatch.get_mut(&id) else {
                continue;
            };
            let Some(charge) = entry.pop_droppable() else {
                continue;
            };
            let removed = charge.min(entry.charged);
            entry.charged = entry.charged.saturating_sub(removed);
            store.charged = store.charged.saturating_sub(removed);
            dropped = dropped.saturating_add(removed);
            let still_droppable = entry.has_droppable();
            let charged = entry.charged;
            if still_droppable {
                droppable.push((charged, id));
            }
        }
    }
    // **Witness-only entries evict whole once nothing is droppable.**
    // When the droppable heap is empty and the seat is still over its byte
    // cap, every remaining charged entry is call-frame-only; evicting the
    // heaviest whole subtracts its charge from the store and the total
    // budget, and a read for it falls through to the sidecar until a later
    // parented frame recreates the entry unwitnessed.
    if store.charged > seat_cap_bytes {
        let mut witness_only: std::collections::BinaryHeap<(usize, String)> = store
            .by_dispatch
            .iter()
            .filter(|(_, entry)| entry.is_witness_only())
            .map(|(id, entry)| (entry.charged, id.clone()))
            .collect();
        while store.charged > seat_cap_bytes {
            let Some((_, id)) = witness_only.pop() else {
                break;
            };
            let Some(entry) = store.by_dispatch.remove(&id) else {
                continue;
            };
            let removed = entry.charged.min(store.charged);
            store.charged = store.charged.saturating_sub(removed);
            dropped = dropped.saturating_add(removed);
        }
    }
    if dropped > 0 {
        // **A trimmed-to-empty entry leaves the map.** An entry with no frames
        // and no witness holds no charge or coverage, so this trim's sweep
        // removes it rather than letting it live for the store's lifetime.
        store.by_dispatch.retain(|_, entry| !entry.messages.is_empty() || !entry.own.is_empty());
    }
    dropped
}

/// Coalesce one own frame into `entry`'s own list and charge it, answering
/// the bytes added and the bytes removed by coalescing.
///
/// **The call-frame witness is kept at the front** and a repeated witness
/// replaces the held one; every other kind keeps only its newest frame, so
/// repeated `task_progress` ticks coalesce and the own list is bounded by
/// [`DISPATCH_OWN_CAP`]. The caller mirrors the byte totals on the store.
fn store_own_frame(
    entry: &mut DispatchEntry,
    kind: OwnKind,
    frame: Arc<Message>,
    charge: usize,
) -> (usize, usize) {
    let mut removed = 0usize;
    if kind == OwnKind::Witness {
        if let Some(at) = entry.own.iter().position(|held| held.kind == OwnKind::Witness) {
            removed = entry.own.remove(at).charge;
        }
        entry.own.insert(0, OwnFrame { message: frame, charge, kind });
    } else {
        if let Some(at) = entry.own.iter().position(|held| held.kind == kind) {
            removed = entry.own.remove(at).charge;
        }
        entry.own.push(OwnFrame { message: frame, charge, kind });
    }
    while entry.own.len() > DISPATCH_OWN_CAP {
        let Some(at) = entry.own.iter().position(|held| held.kind != OwnKind::Witness) else {
            break;
        };
        removed = removed.saturating_add(entry.own.remove(at).charge);
    }
    let removed = removed.min(entry.charged);
    entry.charged = entry.charged.saturating_sub(removed).saturating_add(charge);
    (charge, removed)
}

/// What one retained dispatch frame is charged: its wire bytes plus the
/// fixed per-message overhead the conversation copy charges.
pub(crate) fn dispatch_frame_charge(message: &Message) -> usize {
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
    let wire = serde_json::to_writer(&mut counter, message).map_or(counter.0, |()| counter.0);
    wire.saturating_add(forge_workspace::conversation_window::MESSAGE_OVERHEAD_BYTES)
}

/// The conversations the transport is holding, one per seat it has heard of.
///
/// **Every live seat, not only the watched ones, and a seat is let go only
/// when the total budget forces it.** A conversation's window is bounded,
/// but nothing bounds the SUM across seats: every seat that opens a
/// conversation keeps its copy for the process's life, so a server with
/// hundreds of seats holds hundreds of windows. A total budget evicts the
/// least recently touched seat when the sum passes it. An evicted seat
/// reopens through the cold read path - its transcript seed - so the only
/// visible difference is that one read.
///
/// What it holds is proportional to what is RUNNING plus the sleeping seats
/// someone has opened: a sleeping seat's copy is seeded from its transcript
/// and kept, which is what makes the read land before any spawn. What one
/// seat costs is the window the ceilings keep rather than its transcript,
/// and the window is the per-seat bound. The total budget is the cross-seat
/// bound, and each seat's dispatch store is charged in the same total and
/// evicted with its copy and ring.
#[derive(Default)]
pub struct Conversations {
    held: Mutex<HashMap<SessionSlot, Arc<Held>>>,
    /// Per-seat dispatch stores, beside the held copies: a parented frame
    /// lives here instead of in the copy, charged in the same total and
    /// dropped with the copy and ring.
    dispatches: Mutex<HashMap<SessionSlot, DispatchStore>>,
    /// How many bytes of conversation the held copies may total, or `0` for
    /// no total budget.
    ///
    /// **The per-seat window is bounded; the total across seats is not.** A
    /// seat's copy is capped at its window, but every seat that opens a
    /// conversation keeps its copy for the process's life. This budget bounds
    /// the sum: when the total passes it, the least recently touched seat is
    /// evicted. [`forge_primitives::ServerConfig::conversation_memory_budget_bytes`]
    /// carries the why.
    budget_bytes: usize,
    /// The running total of what the held copies and their dispatch stores
    /// weigh.
    total_bytes: std::sync::atomic::AtomicUsize,
    /// A monotonic touch counter, so two seats touched in one instant still
    /// order for the LRU.
    touch_seq: std::sync::atomic::AtomicU64,
    /// Drops a seat's ring when its held copy is evicted, so the two go
    /// together, and the handle a fold-panic recovery asks whether the ring
    /// can carry the epoch's rows. **The ring handle, not the budget switch**:
    /// a zero budget disables over-budget eviction and still attaches the
    /// handle. `None` in tests and wherever the ring lives elsewhere.
    ring_evictor: Option<Arc<dyn forge_workspace::ConversationEvictor>>,
    /// Fires when a seat's copy is first held or reseeded, so a read waiting
    /// for it to become current knows it moved.
    seeded: tokio::sync::Notify,
    /// The newest number the fold loop has consumed for each seat, in a watch
    /// so an encode can wait on it.
    ///
    /// **What an answer's copy is measured against.** A subscribe's answer
    /// carries the number its seat's stream will continue from, and every
    /// frame numbered below that must be inside the copy it carries - because
    /// the client adopts `seq - 1` and treats a later delivery of anything at
    /// or below it as already drawn. The copy is filled by the fold loop,
    /// which consumes the fanout in a task of its own, so "the frame was
    /// emitted before the counter was read" does not yet mean "the copy has
    /// it": this is where that is known.
    consumed: Mutex<HashMap<SessionSlot, tokio::sync::watch::Sender<u64>>>,
    /// The lock a seat's fill runs under.
    ///
    /// **What makes "applied once" a fact rather than a hope.** The fold loop
    /// and an encode's catch-up can both apply the same frames, and the
    /// watermark between them is read and written by both; the lock spans each
    /// side's check, applies and mark, so a frame crosses exactly once
    /// whichever path got there first.
    fills: Mutex<HashMap<SessionSlot, Arc<std::sync::Mutex<()>>>>,
    /// Seats a read is building a record from right now.
    ///
    /// **A copy is only safe from the budget while a read is using it.** A
    /// read catches its seat up and then asks for the copy; an eviction
    /// landing between the two would drop the copy the read just rebuilt and
    /// the read would seed from a transcript that may lag the frames it just
    /// folded. The guard spans the catch-up and the copy's lookup, so the
    /// budget skips a seat while a reader walks to it.
    readers: Mutex<HashMap<SessionSlot, usize>>,
    /// The ordinal each seat without a held copy was last seen at.
    ///
    /// **What lets a seat with no copy be a victim.** The held map carries a
    /// touch per seat, but a ring-only seat has no entry there, and the
    /// budget's total includes its ring. The ordinal comes from the same
    /// counter as a held seat's touch, so the two compare.
    last_seen: Mutex<HashMap<SessionSlot, u64>>,
    /// The seats whose retained memory the budget dropped.
    ///
    /// **What tells an eviction from a seat that never had a copy.** A dropped
    /// seat's rows below its window are old and the transcript answers for
    /// them, so its next read may rebuild from the window's own front. A seat
    /// nothing ever folded has no such backing: a window that no longer
    /// reaches its first frame is a hole, and the read must refuse it. The
    /// mark is cleared the moment a copy is held again. A seat never held
    /// again keeps its slot here for the process's life: one slot and one
    /// counter per seat the process has seen, bounded by the roster rather
    /// than by activity.
    evicted: Mutex<std::collections::HashSet<SessionSlot>>,
    /// A test's hold on the fold loop, so the window above can be driven
    /// rather than raced: while it is set, the loop does not consume.
    #[cfg(any(test, feature = "testing"))]
    fold_held: std::sync::atomic::AtomicBool,
    /// A test's hold on the next transcript seed, so a stream copy that lands
    /// inside the seed's window is driven rather than raced.
    #[cfg(any(test, feature = "testing"))]
    seed_hold: Mutex<Option<Arc<SeedHold>>>,
    /// A test's hold on the next page read of one seat, so the window between
    /// its clock and its blocking task is driven rather than raced. One-shot,
    /// and keyed by the seat it was armed for: another seat's read passes
    /// through it.
    #[cfg(any(test, feature = "testing"))]
    page_hold: Mutex<Option<(SessionSlot, Arc<PageHold>)>>,
    /// A test's hold after one rebuilt frame of a fill's dispatch replay, so a
    /// snapshot can be taken against a half-rebuilt store. One-shot, keyed by
    /// the seat.
    #[cfg(any(test, feature = "testing"))]
    rebuild_hold: Mutex<Option<(SessionSlot, RebuildHold)>>,
    /// A test's hold on the next id-less read's work, so a driven connection
    /// can be caught with one read in flight and its loop proved still
    /// answering. One-shot: the read that finds it takes it.
    #[cfg(any(test, feature = "testing"))]
    read_hold: Mutex<Option<Arc<PageHold>>>,
    /// A test's hold on the next dispatch page read after its boundary wait
    /// and before its store snapshot, so a test can let a no-copy fill
    /// complete in that window on purpose. One-shot.
    #[cfg(any(test, feature = "testing"))]
    dispatch_snapshot_hold: Mutex<Option<Arc<PageHold>>>,
    /// A test's hold on the next dispatch store page read between its first
    /// boundary check and its snapshot, so a test can drop the consumed
    /// watermark below the boundary in that window on purpose. One-shot.
    #[cfg(any(test, feature = "testing"))]
    dispatch_store_hold: Mutex<Option<DispatchStoreHold>>,
    /// A test's hold on the next sessionless subscribe's failure before its
    /// answer, so a session can be made to start while the read is in flight.
    /// One-shot: the read that finds it takes it.
    #[cfg(any(test, feature = "testing"))]
    sessionless_hold: Mutex<Option<Arc<PageHold>>>,
    /// A test's hold on the next record encode, so a patch cycle's encode can
    /// be parked after its record is read. One-shot, keyed by the subject it
    /// was armed for: another subject's encode passes through it.
    #[cfg(any(test, feature = "testing"))]
    encode_hold: Mutex<Option<(Subject, Arc<PageHold>)>>,
    /// A test's hold on the next `seat_frames` answer's off-loop encode, so a
    /// test can prove the connection loop keeps answering while a large
    /// answer serialises and compresses. One-shot.
    #[cfg(any(test, feature = "testing"))]
    seat_frames_hold: Mutex<Option<Arc<PageHold>>>,
    /// A test's armed panic for the next record encode of one subject:
    /// one-shot, taken when it matches. Drives the patch cycle's panic guard
    /// without a production fault.
    #[cfg(any(test, feature = "testing"))]
    panic_encode: Mutex<Option<Subject>>,
    /// A test's hold on the next settled-turn build, so a connection can be
    /// caught with one delta in flight and its loop proved still answering.
    /// One-shot: the build that finds it takes it.
    #[cfg(any(test, feature = "testing"))]
    settled_hold: Mutex<Option<Arc<PageHold>>>,
    /// A test's hold on the next settled-turn write, after its snapshot and
    /// fold and before its cache write, so a reseed can be put into that
    /// window on purpose. One-shot: the build that finds it takes it.
    #[cfg(any(test, feature = "testing"))]
    settled_write_hold: Mutex<Option<Arc<PageHold>>>,
    /// A test switch that makes the next settled-turn build panic, so the
    /// panic guard that must still release the seat can be driven.
    #[cfg(any(test, feature = "testing"))]
    settled_panic: std::sync::atomic::AtomicBool,
    /// A test switch that makes the next settled-turn build's blocking fold
    /// panic, so the `spawn_blocking` join-error path can be driven.
    #[cfg(any(test, feature = "testing"))]
    settled_fold_panic: std::sync::atomic::AtomicBool,
    /// A test switch that makes the next settled-turn build's compression
    /// panic, so the uncompressed fallback can be driven.
    #[cfg(any(test, feature = "testing"))]
    settled_compress_panic: std::sync::atomic::AtomicBool,
    /// A test switch that parks the settled-turn build's blocking fold just
    /// before it reads the copy, so a reseed can be put into that window.
    #[cfg(any(test, feature = "testing"))]
    settled_snapshot_hold: std::sync::atomic::AtomicBool,
    /// Whether the held blocking fold has reached that park, for the test to
    /// observe.
    #[cfg(any(test, feature = "testing"))]
    settled_snapshot_entered: std::sync::atomic::AtomicBool,
    /// A test switch that makes the next settled-turn build's encode report
    /// an encoding failure, so the encode-failed path can be driven.
    #[cfg(any(test, feature = "testing"))]
    settled_encode_fail: std::sync::atomic::AtomicBool,
    /// How many settled-turn builds actually ran the snapshot and fold, so a
    /// test can prove a cache hit or a joined single flight built once.
    #[cfg(any(test, feature = "testing"))]
    settled_builds: std::sync::atomic::AtomicU64,
    /// The bounded cross-connection cache of built settled-turn deltas, their
    /// copy generations and stream epochs, and the builds in flight. An entry
    /// is keyed by the seat, seq, epoch, occupant, budget and cap, and a
    /// reseed, fresh insert, replace or eviction bumps the seat's generation
    /// and clears its entries.
    settled_deltas: Arc<Mutex<SettledDeltaCache>>,
}

/// Where a held transcript seed parks.
///
/// The seed announces it has arrived and waits to be let go, so a test can
/// put the seat's own `Connected` into that window on purpose.
#[cfg(any(test, feature = "testing"))]
pub struct SeedHold {
    /// Signalled once the seed has parked. A notify with nobody waiting keeps
    /// its permit, so the test may start waiting after the seed arrives.
    pub entered: tokio::sync::Notify,
    /// Taken by the seed once the test lets it go.
    pub release: tokio::sync::Semaphore,
}

#[cfg(any(test, feature = "testing"))]
impl Default for SeedHold {
    fn default() -> Self {
        Self { entered: tokio::sync::Notify::new(), release: tokio::sync::Semaphore::new(0) }
    }
}

/// Where a held page read parks.
///
/// The read announces it has arrived and waits to be let go, so a test can
/// put real time in the window `page_wait_ms` measures - the spawn's wait and
/// the join back - which a healthy blocking pool makes too fast to see.
#[cfg(any(test, feature = "testing"))]
pub struct PageHold {
    /// Signalled once the read has parked. A notify with nobody waiting keeps
    /// its permit, so the test may start waiting after the read arrives.
    pub entered: tokio::sync::Notify,
    /// Taken by the read once the test lets it go.
    pub release: tokio::sync::Semaphore,
}

#[cfg(any(test, feature = "testing"))]
impl Default for PageHold {
    fn default() -> Self {
        Self { entered: tokio::sync::Notify::new(), release: tokio::sync::Semaphore::new(0) }
    }
}

/// A test's hold partway through a fill's dispatch-store rebuild: the fill's
/// blocking thread announces it replayed a frame and parks until the test
/// releases it, so a snapshot can race the half-rebuilt store.
#[cfg(any(test, feature = "testing"))]
pub struct RebuildHold {
    /// Signalled once the rebuild has replayed one frame.
    pub entered: Arc<tokio::sync::Notify>,
    /// Sends the release that lets the rebuild continue.
    pub release: std::sync::mpsc::Receiver<()>,
}

/// A test's hold partway through a dispatch store page read: the blocking
/// thread announces it has passed the first boundary check and parks until the
/// test releases it, so the test can drop the consumed watermark before the
/// snapshot re-check.
#[cfg(any(test, feature = "testing"))]
pub struct DispatchStoreHold {
    /// Signalled once the store page parked after its first boundary check.
    pub entered: Arc<tokio::sync::Notify>,
    /// Sends the release that lets the store page continue.
    pub release: std::sync::mpsc::Receiver<()>,
}

/// One read's hold on a seat's copy, released when the read finishes.
pub struct ReadGuard<'a> {
    conversations: &'a Conversations,
    slot: SessionSlot,
}

impl Drop for ReadGuard<'_> {
    fn drop(&mut self) {
        let mut readers = self.conversations.readers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = readers.get_mut(&self.slot) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                readers.remove(&self.slot);
            }
        }
    }
}

/// A test's armed panic for the next apply matching `(slot, seq)`: one-shot,
/// taken when it matches. Drives the fill's replay-panic recovery without a
/// production fault.
#[cfg(any(test, feature = "testing"))]
static PANIC_APPLY: std::sync::Mutex<Option<(SessionSlot, Option<u64>)>> =
    std::sync::Mutex::new(None);

/// Arm `PANIC_APPLY` for the next apply of `(slot, Some(seq))`. Test-only.
#[cfg(any(test, feature = "testing"))]
pub fn arm_panic_apply(slot: &SessionSlot, seq: u64) {
    *PANIC_APPLY.lock().unwrap_or_else(PoisonError::into_inner) = Some((slot.clone(), Some(seq)));
}

/// Panic on an apply when a test armed [`PANIC_APPLY`] for it. Test-only.
// The injected unwind is the recovery path under test, so the production ban
// on `panic!` does not apply here.
#[cfg(any(test, feature = "testing"))]
#[allow(clippy::panic)]
fn panic_apply_if_armed(slot: &SessionSlot, seq: Option<u64>) {
    let mut armed = PANIC_APPLY.lock().unwrap_or_else(PoisonError::into_inner);
    let inject = armed
        .as_ref()
        .is_some_and(|(armed_slot, armed_seq)| armed_slot == slot && *armed_seq == seq);
    if inject {
        *armed = None;
        drop(armed);
        panic!("injected apply panic");
    }
}

/// The delivery-failure row a slotted update forges for `slot`, if it forges
/// one. `Notice` and `ChatAppended` carry their own rows and forge nothing.
///
/// Computed before the seat's lock is taken, so the parse and its failure log
/// never run inside the fold lock.
fn forged_row(update: &SessionUpdate, slot: &SessionSlot) -> Option<Message> {
    match update {
        SessionUpdate::Notice { .. } | SessionUpdate::ChatAppended { .. } => None,
        _ => crate::delivery::delivery_turn(update, slot).map(|(msg, _)| msg),
    }
}

/// Fold one frame into `conversation` with the delivery row `forged` computed
/// by the caller, marking the number it was minted under.
fn apply_frame_with(
    conversation: &mut Conversation,
    update: &SessionUpdate,
    seq: Option<u64>,
    slot: &SessionSlot,
    forged: Option<Message>,
) {
    #[cfg(any(test, feature = "testing"))]
    panic_apply_if_armed(slot, seq);
    // The slot is only read by the test-only panic hook; name it so a
    // production build carries no unused-parameter warning.
    #[cfg(not(any(test, feature = "testing")))]
    let _ = slot;
    match update {
        // **A notice becomes a message of the conversation it is about.**
        // It is still a statement about the moment a command ran - a new
        // occupant seeds a new conversation and does not inherit it - but
        // a page attaching after the frame now reads the line instead of
        // drawing an answer to nothing. The id travels in the row so the
        // live frame and this held copy are one item.
        SessionUpdate::Notice { id, severity, text, .. } => {
            conversation.append_forged(Message::System {
                subtype: "forge_notice".to_owned(),
                session_id: None,
                data: serde_json::json!({
                    "severity": severity,
                    "text": text,
                    "uuid": id,
                }),
            });
            if let Some(seq) = seq {
                conversation.set_watermark(seq);
            }
        }
        SessionUpdate::ChatAppended { msg, .. } => {
            // **A copy never holds a parented frame.** The fold seam routes a
            // dispatched frame to the seat's dispatch store before it reaches
            // here; this is the defensive half for any other caller, which
            // keeps the copy main-thread only while still covering the
            // frame's number.
            if forge_primitives::messages::dispatch_parent(msg).is_none() {
                // **A compaction boundary is a frame like any other.** It
                // once dropped the seat so the next ask would reseed it, and
                // that is the door this change closed everywhere else:
                // replacing a copy the task did not produce is how a frame it
                // never sees gets lost. The boundary is appended, the task
                // counts it, and a reader keeps the history a compaction did
                // not take away.
                conversation.append(msg.clone());
            }
            if let Some(seq) = seq {
                conversation.set_watermark(seq);
            }
        }
        // The delivery-failure notice is a row a CONNECTION forges per
        // client at send time, so it never arrives here as a
        // `ChatAppended` - and a held copy that ignored it would lose the
        // row while its ANSWER stayed, which is a reply to nothing.
        // Forged once here, where the update arrives, rather than in each
        // connection that sends it. Every other delivery's row is the
        // session task's, drawn at the CLI's `started` and applied as the
        // `ChatAppended` it is.
        //
        // **Every slotted update also moves the copy's watermark**, not
        // only the ones that forge a row: a frame that draws nothing still
        // covers its number, and an answer that left it out would
        // under-claim.
        _ => {
            if let Some(msg) = forged {
                // Forged for display, and in no transcript: the seat has
                // to know, so a walk below the floor never names one to
                // the file as the row it stopped at.
                conversation.append_forged(msg);
            }
            if let Some(seq) = seq {
                conversation.set_watermark(seq);
            }
        }
    }
    // **The span is recorded in `apply_frame_with`, not in the fold's own
    // apply**, so a copy rebuilt from the window (which folds ring frames
    // through `fold_rebuilt_frame`) records the turn-end spans it replays
    // exactly as the fold path does.
    if let Some(seq) = seq
        && matches!(
            update,
            SessionUpdate::TurnComplete { .. } | SessionUpdate::TurnCancelled { .. }
        )
    {
        conversation.note_turn_end(seq);
    }
}

impl Conversations {
    pub fn new() -> Self {
        Self::default()
    }

    /// A set of conversations bounded by a total byte budget, whose evicted
    /// seats also drop their ring through `evictor`.
    ///
    /// **`0` means no total budget**, the same as the shipped key's opt-out;
    /// the evictor is the ring handle (also used by fold-panic recovery), not
    /// the budget switch.
    pub fn with_budget(
        budget_bytes: usize,
        evictor: Option<Arc<dyn forge_workspace::ConversationEvictor>>,
    ) -> Self {
        Self { budget_bytes, ring_evictor: evictor, ..Self::default() }
    }

    /// What the held copies and their dispatch stores weigh in total.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// What the held copies, their dispatch stores and the rings weigh
    /// together.
    ///
    /// **The budget's actual subject.** The eviction checks this, and a test
    /// reads it to see the sum the budget bounds.
    pub fn total_retained_bytes(&self) -> usize {
        let held = self.total_bytes.load(std::sync::atomic::Ordering::Relaxed);
        let rings = self.ring_evictor.as_ref().map_or(0, |evictor| evictor.total_ring_bytes());
        held.saturating_add(rings)
    }

    /// The budget the held copies and their dispatch stores are held to, or
    /// `0` for none.
    pub fn budget_bytes(&self) -> usize {
        self.budget_bytes
    }

    /// One frame's fold seam: a parented `ChatAppended` feeds the seat's
    /// dispatch store and moves the copy's watermark; every other frame's
    /// dispatch-owning frames are captured before it folds through
    /// [`apply_frame_with`].
    ///
    /// **The copy never holds a parented frame**, so the chat pages,
    /// snapshots and settled deltas built from it stay main-thread only while
    /// the frame's sequence number remains covered.
    fn fold_frame(
        &self,
        slot: &SessionSlot,
        conversation: &mut Conversation,
        update: &SessionUpdate,
        seq: Option<u64>,
        forged: Option<Message>,
    ) {
        if let SessionUpdate::ChatAppended { msg, .. } = update {
            if let Some(dispatch) = forge_primitives::messages::dispatch_parent(msg) {
                self.dispatch_append(slot, dispatch, msg);
                // **A nested dispatch's call frame is also its own witness.**
                // The parented assistant frame carrying the call is captured
                // for the nested dispatch beside feeding the parent's store.
                self.capture_own_frames(slot, msg);
                if let Some(seq) = seq {
                    conversation.set_watermark(seq);
                }
                return;
            }
            self.capture_own_frames(slot, msg);
        }
        apply_frame_with(conversation, update, seq, slot, forged);
    }

    /// Capture the frames a dispatch owns as they cross the main stream.
    ///
    /// **Own frames are the brief and task facts an expanded row draws**: the
    /// Task/Agent call frame names the model, isolation and prompt it launched
    /// with, and its own task lifecycle frames name its handle, depth and
    /// output file. They are kept apart from the parented frames so the page
    /// cut and cursor arithmetic never count them, and every page carries them
    /// ahead of the parented slice. The call frame is also the store's start
    /// witness: an entry opened without it has unknown coverage.
    fn capture_own_frames(&self, slot: &SessionSlot, message: &Message) {
        // **A once-per-dispatch event**: only a Task/Agent call frame or one
        // of its own task frames is captured here; a plain parented row
        // returns below.
        let starts: Vec<&str> = dispatch_calls(message).collect();
        let task_call = own_task_call(message);
        if starts.is_empty() && task_call.is_none() {
            return;
        }
        // **Membership before charge or clone.** A task frame attaches only
        // to an entry its Task/Agent call already opened - a backgrounded
        // command's task names its Bash call and opens no dispatch - so its
        // serialization and clone are paid only when it will be stored.
        let task_member = task_call.is_some_and(|call| {
            self.dispatches
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(slot)
                .is_some_and(|store| store.by_dispatch.contains_key(call))
        });
        if starts.is_empty() && !task_member {
            return;
        }
        let own_call = (!starts.is_empty()).then(|| Arc::new(own_call_frame(message)));
        let call_size = own_call.as_ref().map_or(0usize, |frame| dispatch_frame_charge(frame));
        // **Cloned before the store's lock**: the lock is process-wide, and
        // a frame clone is not work to hold it across.
        let task_frame = task_member.then(|| Arc::new(message.clone()));
        let task_size = task_frame.as_ref().map_or(0usize, |frame| dispatch_frame_charge(frame));
        let mut delta = 0isize;
        {
            let mut dispatches = self.dispatches.lock().unwrap_or_else(PoisonError::into_inner);
            let store = dispatches.entry(slot.clone()).or_default();
            if let Some(own_call) = &own_call {
                for dispatch in starts {
                    let entry = store.by_dispatch.entry(dispatch.to_owned()).or_insert_with(|| {
                        DispatchEntry {
                            messages: VecDeque::new(),
                            own: Vec::new(),
                            charged: 0,
                            trimmed_older: false,
                            witnessed_start: false,
                        }
                    });
                    let (added, removed) =
                        store_own_frame(entry, OwnKind::Witness, Arc::clone(own_call), call_size);
                    store.charged = store.charged.saturating_sub(removed).saturating_add(added);
                    entry.witnessed_start = true;
                    let dropped = trim_dispatch_store(
                        store,
                        dispatch,
                        CONVERSATION_CAP,
                        CONVERSATION_CAP_BYTES,
                        CONVERSATION_CAP_BYTES,
                    );
                    delta += added.cast_signed() - removed.cast_signed() - dropped.cast_signed();
                }
            }
            if let (Some(call), Some(frame)) = (task_call, &task_frame)
                && store.by_dispatch.contains_key(call)
            {
                let kind = own_frame_kind(message);
                let mut task_delta = 0isize;
                if let Some(entry) = store.by_dispatch.get_mut(call) {
                    let (added, removed) =
                        store_own_frame(entry, kind, Arc::clone(frame), task_size);
                    store.charged = store.charged.saturating_sub(removed).saturating_add(added);
                    task_delta = added.cast_signed() - removed.cast_signed();
                }
                let dropped = trim_dispatch_store(
                    store,
                    call,
                    CONVERSATION_CAP,
                    CONVERSATION_CAP_BYTES,
                    CONVERSATION_CAP_BYTES,
                );
                delta += task_delta - dropped.cast_signed();
            }
        }
        self.adjust_total(delta);
    }

    /// Mark that `dispatch`'s own Task/Agent call frame was seen, so a test
    /// can model a live store's coverage without a full fold.
    #[cfg(test)]
    pub(crate) fn dispatch_witness_start(&self, slot: &SessionSlot, dispatch: &str) {
        let mut dispatches = self.dispatches.lock().unwrap_or_else(PoisonError::into_inner);
        let store = dispatches.entry(slot.clone()).or_default();
        let entry = store.by_dispatch.entry(dispatch.to_owned()).or_insert_with(|| DispatchEntry {
            messages: VecDeque::new(),
            own: Vec::new(),
            charged: 0,
            trimmed_older: false,
            witnessed_start: false,
        });
        entry.witnessed_start = true;
    }

    /// Fold one ring frame into a copy being rebuilt from the seat's window
    /// (`wire.rs`), through the same seam the live fold takes.
    ///
    /// **The caller computes the frame's forged row, as the live fold does**,
    /// so a rebuilt copy and a live-applied one agree on every row a page
    /// serves; a parented frame lands in the dispatch store either way.
    pub(crate) fn fold_rebuilt_frame(
        &self,
        slot: &SessionSlot,
        conversation: &mut Conversation,
        frame: &forge_workspace::SeatUpdate,
    ) {
        let forged = forged_row(&frame.update, slot);
        self.fold_frame(slot, conversation, &frame.update, frame.seq, forged);
    }

    /// Charge `slot`'s dispatch store for one frame of `dispatch`.
    ///
    /// **The store's own accounting.** Charges are wire bytes plus
    /// [`forge_workspace::conversation_window::MESSAGE_OVERHEAD_BYTES`], the
    /// copy's own denomination, and the delta lands in `total_bytes` through
    /// [`Self::adjust_total`] so the over-budget eviction sees the store
    /// beside the copies and rings. The per-dispatch ceilings keep the newest
    /// frames; over the per-seat ceiling the oldest frames go from the
    /// dispatch holding the most charged bytes.
    pub(crate) fn dispatch_append(&self, slot: &SessionSlot, dispatch: &str, message: &Message) {
        self.dispatch_append_with(
            slot,
            dispatch,
            message,
            CONVERSATION_CAP,
            CONVERSATION_CAP_BYTES,
            CONVERSATION_CAP_BYTES,
        );
    }

    /// [`Self::dispatch_append`] at ceilings a test can drive, the way the
    /// conversation window's cut takes a budget a test can reach.
    pub(crate) fn dispatch_append_with(
        &self,
        slot: &SessionSlot,
        dispatch: &str,
        message: &Message,
        cap_count: usize,
        dispatch_cap_bytes: usize,
        seat_cap_bytes: usize,
    ) {
        // **The frame is charged and cloned before the store's lock**; the
        // lock only moves the shared pointer into the entry.
        let frame = Arc::new(message.clone());
        let size = dispatch_frame_charge(message);
        let mut delta = size.cast_signed();
        {
            let mut dispatches = self.dispatches.lock().unwrap_or_else(PoisonError::into_inner);
            // **Borrow the keys on the hot path**: the slot and dispatch id
            // are cloned only when their map entry is absent, never per frame.
            if !dispatches.contains_key(slot) {
                dispatches.insert(slot.clone(), DispatchStore::default());
            }
            if let Some(store) = dispatches.get_mut(slot) {
                if !store.by_dispatch.contains_key(dispatch) {
                    store.by_dispatch.insert(
                        dispatch.to_owned(),
                        DispatchEntry {
                            messages: VecDeque::new(),
                            own: Vec::new(),
                            charged: 0,
                            trimmed_older: false,
                            witnessed_start: false,
                        },
                    );
                }
                if let Some(entry) = store.by_dispatch.get_mut(dispatch) {
                    entry.messages.push_back((Arc::clone(&frame), size));
                    entry.charged = entry.charged.saturating_add(size);
                }
                store.charged = store.charged.saturating_add(size);
                let dropped = trim_dispatch_store(
                    store,
                    dispatch,
                    cap_count,
                    dispatch_cap_bytes,
                    seat_cap_bytes,
                );
                delta -= dropped.cast_signed();
            }
        }
        self.adjust_total(delta);
    }

    /// Drop one seat's dispatch store, taking its charged bytes off the
    /// running total. Called when the seat's copy is reseeded, discarded or
    /// evicted, so the store never outlives the copy it belongs to.
    pub(crate) fn dispatch_clear(&self, slot: &SessionSlot) {
        let removed = self.dispatches.lock().unwrap_or_else(PoisonError::into_inner).remove(slot);
        if let Some(store) = removed
            && store.charged > 0
        {
            self.subtract_total(store.charged);
        }
    }

    /// One dispatch's retained frames, copied out from under the store's lock
    /// for a read's page cut. `None` when the seat holds no store, the
    /// dispatch has no entry, the fill is rebuilding the store, or the entry
    /// was trimmed to nothing without ever witnessing its start - the cases a
    /// read treats as absent and answers from the sidecar instead.
    pub(crate) fn dispatch_snapshot(
        &self,
        slot: &SessionSlot,
        dispatch: &str,
    ) -> Option<DispatchSnapshot> {
        let dispatches = self.dispatches.lock().unwrap_or_else(PoisonError::into_inner);
        let store = dispatches.get(slot)?;
        if store.rebuilding {
            return None;
        }
        let entry = store.by_dispatch.get(dispatch)?;
        if entry.messages.is_empty() && !entry.witnessed_start {
            return None;
        }
        Some(DispatchSnapshot {
            messages: entry.messages.iter().map(|(message, _)| Arc::clone(message)).collect(),
            own: entry.own.iter().map(|frame| Arc::clone(&frame.message)).collect(),
            own_charges: entry.own.iter().map(|frame| frame.charge).collect(),
            trimmed_older: entry.trimmed_older,
            witnessed_start: entry.witnessed_start,
        })
    }

    /// Mark that `slot`'s dispatch store is being rebuilt by a fill: readers
    /// answer `None` (and fall through to the sidecar) until
    /// [`Self::finish_dispatch_rebuild`]. The caller holds the seat's fill
    /// lock.
    pub(crate) fn begin_dispatch_rebuild(&self, slot: &SessionSlot) {
        let mut dispatches = self.dispatches.lock().unwrap_or_else(PoisonError::into_inner);
        dispatches.entry(slot.clone()).or_default().rebuilding = true;
    }

    /// Mark `slot`'s dispatch rebuild finished, once its rebuilt copy has
    /// replaced the seat's. The caller holds the seat's fill lock.
    pub(crate) fn finish_dispatch_rebuild(&self, slot: &SessionSlot) {
        let mut dispatches = self.dispatches.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(store) = dispatches.get_mut(slot) {
            store.rebuilding = false;
        }
    }

    /// Move the running total by `delta`, saturating at zero.
    ///
    /// **A negative delta larger than the total would wrap**, and a wrapped
    /// total reads as a budget already blown, so every seat gets evicted on
    /// the next apply. Saturating keeps the accounting honest when a copy
    /// shrinks more than it grew.
    fn adjust_total(&self, delta: isize) {
        if delta > 0 {
            self.total_bytes.fetch_add(delta.unsigned_abs(), std::sync::atomic::Ordering::Relaxed);
        } else if delta < 0 {
            self.subtract_total(delta.unsigned_abs());
        }
    }

    /// Take `bytes` off the running total, saturating at zero.
    ///
    /// **A compare-and-swap loop rather than `fetch_update`**, which is
    /// deprecated in favour of `try_update`, while `try_update` is newer than
    /// the workspace's MSRV. The loop saturates so a copy that shrank more
    /// than the total claims cannot wrap the total around.
    fn subtract_total(&self, bytes: usize) {
        let mut current = self.total_bytes.load(std::sync::atomic::Ordering::Relaxed);
        loop {
            let next = current.saturating_sub(bytes);
            match self.total_bytes.compare_exchange_weak(
                current,
                next,
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
    }

    /// Evict least-recently-touched seats until the total is under budget,
    /// never touching `protect`.
    ///
    /// **The seat being served stays**, however old its touch: a read or an
    /// apply is actively using it, and evicting it would answer the caller
    /// with a copy that is already gone. A seat a read is walking to, or one
    /// whose fill is running, stays for the same reason.
    ///
    /// **The victim set spans both maps.** The total counts a seat's held copy
    /// and its ring together, so a seat with no copy is a victim too: without
    /// that, its bytes could hold the total over budget while every held seat
    /// was evicted to pay for them.
    fn evict_over_budget(&self, protect: &SessionSlot) {
        if self.budget_bytes == 0 {
            return;
        }
        if self.total_retained_bytes() <= self.budget_bytes {
            return;
        }
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let mut skipped: std::collections::HashSet<SessionSlot> = std::collections::HashSet::new();
        loop {
            if self.total_retained_bytes() <= self.budget_bytes {
                break;
            }
            let Some((victim, holds_a_copy)) = self.oldest_victim(protect, &held, &skipped) else {
                let total = self.total_retained_bytes();
                tracing::debug!(
                    event_name = "conversation_budget_unmet",
                    total,
                    budget = self.budget_bytes,
                    "the retained conversation total is over budget and no seat can be evicted; \
                     every one is being served, being read, or filling"
                );
                break;
            };
            if !self.evict_one(&victim, holds_a_copy, &mut held) {
                // The seat began a fill between the pick and the lock. Skip it
                // for this pass rather than block the folder behind it.
                skipped.insert(victim);
            }
        }
    }

    /// The oldest evictable seat, and whether it holds a copy.
    ///
    /// **One ordinal spaces both maps**, so a ring-only seat and a held one
    /// compare: the held copy's touch and the ring-only seat's last sighting
    /// come from the same counter.
    fn oldest_victim(
        &self,
        protect: &SessionSlot,
        held: &HashMap<SessionSlot, Arc<Held>>,
        skipped: &std::collections::HashSet<SessionSlot>,
    ) -> Option<(SessionSlot, bool)> {
        let readers = self.readers.lock().unwrap_or_else(PoisonError::into_inner);
        let reading = |slot: &SessionSlot| readers.get(slot).is_some_and(|count| *count > 0);
        let mut best: Option<(u64, SessionSlot, bool)> = None;
        for (slot, copy) in held {
            if slot == protect || skipped.contains(slot) || reading(slot) {
                continue;
            }
            let ordinal = copy.last_touch();
            if best.as_ref().is_none_or(|(oldest, _, _)| ordinal < *oldest) {
                best = Some((ordinal, slot.clone(), true));
            }
        }
        if let Some(evictor) = &self.ring_evictor {
            let last_seen = self.last_seen.lock().unwrap_or_else(PoisonError::into_inner);
            for (slot, ordinal) in last_seen.iter() {
                if slot == protect
                    || skipped.contains(slot)
                    || held.contains_key(slot)
                    || reading(slot)
                    || evictor.ring_bytes(slot) == 0
                {
                    continue;
                }
                if best.as_ref().is_none_or(|(oldest, _, _)| *ordinal < *oldest) {
                    best = Some((*ordinal, slot.clone(), false));
                }
            }
        }
        best.map(|(_, slot, holds_a_copy)| (slot, holds_a_copy))
    }

    /// Drop one seat's retained memory, holding its fill lock so a fill
    /// cannot start under the drop.
    ///
    /// **Try-lock, never block.** The fold loop holds a seat's fill lock while
    /// it applies that seat's frame, and the eviction runs from inside that
    /// apply. Blocking here would deadlock the folder against itself. A
    /// poisoned lock still evicts: the seat is not busy, only its previous
    /// holder panicked, and treating poison as busy would make it permanently
    /// unevictable.
    fn evict_one(
        &self,
        slot: &SessionSlot,
        holds_a_copy: bool,
        held: &mut HashMap<SessionSlot, Arc<Held>>,
    ) -> bool {
        let fill = self.fill_lock(slot);
        let _filling = match fill.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return false,
        };
        if holds_a_copy {
            let Some(evicted) = held.remove(slot) else {
                return false;
            };
            let bytes = evicted.bytes();
            self.subtract_total(bytes);
            tracing::debug!(
                event_name = "conversation_evicted",
                victim = ?slot,
                bytes,
                ring = true,
                "evicted a seat's held conversation over the total budget"
            );
            if let Some(evictor) = &self.ring_evictor {
                evictor.evict_ring(slot);
            }
        } else {
            let Some(evictor) = &self.ring_evictor else {
                return false;
            };
            let bytes = evictor.ring_bytes(slot);
            if bytes == 0 {
                return false;
            }
            evictor.evict_ring(slot);
            tracing::debug!(
                event_name = "conversation_evicted",
                victim = ?slot,
                bytes,
                ring = true,
                "evicted a ring-only seat's window over the total budget"
            );
        }
        // **The next read knows the seat was dropped, not merely empty.** See
        // the `evicted` field: a dropped seat may rebuild from its window's
        // front, a seat nothing ever folded may not.
        self.evicted.lock().unwrap_or_else(PoisonError::into_inner).insert(slot.clone());
        // **The dispatch store goes with the copy and ring.** The three are
        // one seat's retained memory; a store left standing would answer
        // reads for a seat whose copy the budget already dropped.
        self.dispatch_clear(slot);
        // **The consumed watermark belongs to the copy that was dropped.** It
        // goes with the copy so no stale mark can outlive what it described;
        // catch_up also refuses a stale mark beside a missing copy.
        self.consumed.lock().unwrap_or_else(PoisonError::into_inner).remove(slot);
        self.bump_copy_generation(slot);
        true
    }

    /// The newest number the fold loop has consumed for `slot`.
    pub fn consumed_for(&self, slot: &SessionSlot) -> u64 {
        self.consumed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(slot)
            .map_or(0, |watch| *watch.borrow())
    }

    /// Say the fold loop has consumed `seq` for `slot`.
    ///
    /// **`send_replace`, not `send`.** The watch is created with its receiver
    /// dropped, so `consumed_for` can read the watermark with nobody waiting -
    /// and `send` is a no-op when a channel has no receivers, which would leave
    /// the watermark at 0 forever and make every read of it wrong.
    pub fn consumed(&self, slot: &SessionSlot, seq: u64) {
        let mut watches = self.consumed.lock().unwrap_or_else(PoisonError::into_inner);
        let watch = watches.entry(slot.clone()).or_insert_with(|| {
            let (tx, _rx) = tokio::sync::watch::channel(0);
            tx
        });
        watch.send_replace(seq);
    }

    /// A watch of the fold's consumed watermark for `slot`, for a waiter that
    /// races it against the seed notice. **Create it before the look**, so a
    /// frame consumed during the look is still seen.
    pub(crate) fn consumed_watch(&self, slot: &SessionSlot) -> tokio::sync::watch::Receiver<u64> {
        let mut watches = self.consumed.lock().unwrap_or_else(PoisonError::into_inner);
        watches
            .entry(slot.clone())
            .or_insert_with(|| {
                let (tx, _rx) = tokio::sync::watch::channel(0);
                tx
            })
            .subscribe()
    }

    /// Wait, up to `within`, for the fold to have consumed `want` for `slot`,
    /// answering whether it did.
    ///
    /// **Bounded, because the caller has a fallback and a stuck fold must not
    /// become a stall**: the caller fills the gap from the seat's own window
    /// and refuses only if that cannot reach either.
    pub async fn await_consumed(
        &self,
        slot: &SessionSlot,
        want: u64,
        within: std::time::Duration,
    ) -> bool {
        let mut watch = self.consumed_watch(slot);
        if *watch.borrow() >= want {
            return true;
        }
        tokio::time::timeout(within, watch.wait_for(|seen| *seen >= want))
            .await
            .is_ok_and(|seen| seen.is_ok())
    }

    /// The lock one seat's fill runs under: taken by the fold loop and by an
    /// encode's catch-up, so their watermark checks and applies cannot
    /// interleave.
    pub fn fill_lock(&self, slot: &SessionSlot) -> Arc<std::sync::Mutex<()>> {
        let mut fills = self.fills.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(fills.entry(slot.clone()).or_default())
    }

    /// Hold the fold loop, or let it go. Test-only: it is the seam that makes
    /// the copy's lag deterministic instead of a race.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_the_fold(&self, held: bool) {
        self.fold_held.store(held, std::sync::atomic::Ordering::Release);
    }

    /// Whether a test is holding the fold loop.
    #[cfg(any(test, feature = "testing"))]
    pub fn fold_is_held(&self) -> bool {
        self.fold_held.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Hold the next transcript seed before its read, so a test can land the
    /// seat's own copy inside that window. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_the_seed(&self, hold: Arc<SeedHold>) {
        *self.seed_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(hold);
    }

    /// Park at a test's seed hold, when one is set: say it has arrived, then
    /// wait to be let go.
    #[cfg(any(test, feature = "testing"))]
    pub async fn pass_the_seed_hold(&self) {
        let hold = self.seed_hold.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(hold) = hold {
            hold.entered.notify_one();
            let _release = hold.release.acquire().await;
        }
    }

    /// Hold the next page read of `slot` before its blocking task, so a test
    /// can put time where `page_wait_ms` measures it.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_the_page(&self, slot: &SessionSlot, hold: Arc<PageHold>) {
        *self.page_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some((slot.clone(), hold));
    }

    /// Park at a test's page hold when it was armed for `slot`: say it has
    /// arrived, then wait to be let go. One-shot - the hold is cleared here,
    /// so a later read does not park behind it - and another seat's read
    /// passes through without touching it.
    #[cfg(any(test, feature = "testing"))]
    pub async fn pass_the_page_hold(&self, slot: &SessionSlot) {
        let hold = {
            let mut held = self.page_hold.lock().unwrap_or_else(PoisonError::into_inner);
            match held.as_ref() {
                Some((armed, _)) if armed == slot => held.take().map(|(_, hold)| hold),
                _ => None,
            }
        };
        if let Some(hold) = hold {
            hold.entered.notify_one();
            let _release = hold.release.acquire().await;
        }
    }

    /// Hold the next fill rebuild of `slot` after its first replayed frame,
    /// so a snapshot can be taken against the half-rebuilt store. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_the_rebuild(&self, slot: &SessionSlot, hold: RebuildHold) {
        *self.rebuild_hold.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((slot.clone(), hold));
    }

    /// Park at a test's rebuild hold when it was armed for `slot`: announce
    /// the first replayed frame, then wait for release. One-shot and
    /// synchronous, because the fill replay runs on a blocking thread.
    #[cfg(any(test, feature = "testing"))]
    pub fn pass_the_rebuild_hold(&self, slot: &SessionSlot) {
        let hold = {
            let mut held = self.rebuild_hold.lock().unwrap_or_else(PoisonError::into_inner);
            match held.as_ref() {
                Some((armed, _)) if armed == slot => held.take().map(|(_, hold)| hold),
                _ => None,
            }
        };
        if let Some(hold) = hold {
            hold.entered.notify_one();
            let _ = hold.release.recv();
        }
    }

    /// Hold the next record read's work - every family that calls
    /// [`Conversations::pass_the_read_hold`], which is every id-less read but
    /// a call-output poll (that one has its own lock-driven liveness test) -
    /// so a test can catch a connection with one read in flight.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_reads(&self, hold: Arc<PageHold>) {
        *self.read_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(hold);
    }

    /// Park at a test's read hold when one is armed: say it has arrived, then
    /// wait to be let go. One-shot - the hold is cleared here, so a later read
    /// does not park behind it.
    #[cfg(any(test, feature = "testing"))]
    pub async fn pass_the_read_hold(&self) {
        let hold = self.read_hold.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(hold) = hold {
            hold.entered.notify_one();
            let _release = hold.release.acquire().await;
        }
    }

    /// Hold the next dispatch page read after its boundary wait and before
    /// its store snapshot, so a test can complete a no-copy fill in that
    /// window. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_the_dispatch_snapshot(&self, hold: Arc<PageHold>) {
        *self.dispatch_snapshot_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(hold);
    }

    /// Park at a test's dispatch snapshot hold when one is armed: say it has
    /// arrived, then wait to be let go. One-shot.
    #[cfg(any(test, feature = "testing"))]
    pub async fn pass_the_dispatch_snapshot_hold(&self) {
        let hold =
            self.dispatch_snapshot_hold.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(hold) = hold {
            hold.entered.notify_one();
            let _release = hold.release.acquire().await;
        }
    }

    /// Hold the next dispatch store page read between its first boundary check
    /// and its snapshot, so a test can drop the consumed watermark below the
    /// boundary in that window. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_the_dispatch_store(&self, hold: DispatchStoreHold) {
        *self.dispatch_store_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(hold);
    }

    /// Park at a test's dispatch store hold when one is armed: announce it has
    /// arrived, then wait for release. One-shot and synchronous, because the
    /// store page runs on a blocking thread.
    #[cfg(any(test, feature = "testing"))]
    pub fn pass_the_dispatch_store_hold(&self) {
        let hold = self.dispatch_store_hold.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(hold) = hold {
            hold.entered.notify_one();
            let _ = hold.release.recv();
        }
    }

    /// Hold the next sessionless subscribe's failure before its answer, so a
    /// test can let the session appear while the read is still in flight.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_sessionless(&self, hold: Arc<PageHold>) {
        *self.sessionless_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(hold);
    }

    /// Park at the sessionless hold when one is armed; one-shot, like
    /// [`Self::pass_the_read_hold`].
    #[cfg(any(test, feature = "testing"))]
    pub async fn pass_the_sessionless_hold(&self) {
        let hold = self.sessionless_hold.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(hold) = hold {
            hold.entered.notify_one();
            let _release = hold.release.acquire().await;
        }
    }

    /// Hold the next encode of `subject` at its completion point: say it has
    /// arrived, then wait to be let go. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_the_encode(&self, subject: &Subject, hold: Arc<PageHold>) {
        *self.encode_hold.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((subject.clone(), hold));
    }

    /// Hold the next `seat_frames` answer's off-loop encode at its start, so a
    /// test can prove the connection loop keeps answering while it encodes.
    /// One-shot.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_seat_frames_encode(&self, hold: Arc<PageHold>) {
        *self.seat_frames_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(hold);
    }

    /// Park at the seat-frames encode hold when one is armed: say it arrived,
    /// then wait to be let go. One-shot.
    #[cfg(any(test, feature = "testing"))]
    pub async fn pass_the_seat_frames_hold(&self) {
        let hold = self.seat_frames_hold.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(hold) = hold {
            hold.entered.notify_one();
            let _release = hold.release.acquire().await;
        }
    }

    /// Park at a test's encode hold when one was armed for `subject`: one-shot,
    /// so a later encode of the same subject passes through.
    #[cfg(any(test, feature = "testing"))]
    pub async fn pass_the_encode_hold(&self, subject: &Subject) {
        let hold = {
            let mut held = self.encode_hold.lock().unwrap_or_else(PoisonError::into_inner);
            match held.as_ref() {
                Some((armed, _)) if armed == subject => held.take().map(|(_, hold)| hold),
                _ => None,
            }
        };
        if let Some(hold) = hold {
            hold.entered.notify_one();
            let _release = hold.release.acquire().await;
        }
    }

    /// Hold the next settled-turn delta build before its catch-up and fold,
    /// so a test can catch a connection with one delta in flight.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_the_settled_delta(&self, hold: Arc<PageHold>) {
        *self.settled_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(hold);
    }

    /// Park at a test's settled-delta hold when one is armed: say it has
    /// arrived, then wait to be let go. One-shot.
    #[cfg(any(test, feature = "testing"))]
    pub async fn pass_the_settled_hold(&self) {
        let hold = self.settled_hold.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(hold) = hold {
            hold.entered.notify_one();
            let _release = hold.release.acquire().await;
        }
    }

    /// Arm a one-shot panic in the next encode of `subject`. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn arm_panicking_encode(&self, subject: &Subject) {
        *self.panic_encode.lock().unwrap_or_else(PoisonError::into_inner) = Some(subject.clone());
    }

    /// Panic when a test armed it for `subject`. Test-only; the injected unwind
    /// is the recovery path under test, so the production ban on `panic!` does
    /// not apply here.
    #[cfg(any(test, feature = "testing"))]
    #[allow(clippy::panic)]
    pub fn panic_encode_if_armed(&self, subject: &Subject) {
        let mut armed = self.panic_encode.lock().unwrap_or_else(PoisonError::into_inner);
        if armed.as_ref() == Some(subject) {
            *armed = None;
            drop(armed);
            panic!("injected encode panic");
        }
    }

    /// Hold the next settled-turn write after its snapshot and before its
    /// cache write, so a test can put a reseed into that window.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_the_settled_write(&self, hold: Arc<PageHold>) {
        *self.settled_write_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(hold);
    }

    /// Park at a test's settled-write hold when one is armed. One-shot.
    #[cfg(any(test, feature = "testing"))]
    pub async fn pass_the_settled_write_hold(&self) {
        let hold = self.settled_write_hold.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(hold) = hold {
            hold.entered.notify_one();
            let _release = hold.release.acquire().await;
        }
    }

    /// Make the next settled-turn build panic on purpose.
    #[cfg(any(test, feature = "testing"))]
    pub fn panic_the_next_settled_delta(&self) {
        self.settled_panic.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Panic when the test armed it.
    #[cfg(any(test, feature = "testing"))]
    pub fn maybe_panic_settled(&self) {
        assert!(
            !self.settled_panic.swap(false, std::sync::atomic::Ordering::AcqRel),
            "test: the settled-turn build panicked on purpose",
        );
    }

    /// Make the next settled-turn build's blocking fold panic on purpose.
    #[cfg(any(test, feature = "testing"))]
    pub fn panic_the_next_settled_fold(&self) {
        self.settled_fold_panic.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Panic the blocking fold when the test armed it.
    #[cfg(any(test, feature = "testing"))]
    pub fn maybe_panic_settled_fold(&self) {
        assert!(
            !self.settled_fold_panic.swap(false, std::sync::atomic::Ordering::AcqRel),
            "test: the settled-turn fold panicked on purpose",
        );
    }

    /// Make the next settled-turn build's compression panic on purpose.
    #[cfg(any(test, feature = "testing"))]
    pub fn panic_the_next_settled_compress(&self) {
        self.settled_compress_panic.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Panic the compression when the test armed it.
    #[cfg(any(test, feature = "testing"))]
    pub fn maybe_panic_settled_compress(&self) {
        assert!(
            !self.settled_compress_panic.swap(false, std::sync::atomic::Ordering::AcqRel),
            "test: the settled-turn compression panicked on purpose",
        );
    }

    /// Park the next settled-turn build's blocking fold just before it reads
    /// the copy, so a reseed can be put into that window. One-shot.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_the_settled_snapshot(&self) {
        self.settled_snapshot_entered.store(false, std::sync::atomic::Ordering::Release);
        self.settled_snapshot_hold.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Whether the held blocking fold has reached the snapshot hold.
    #[cfg(any(test, feature = "testing"))]
    pub fn settled_snapshot_hold_reached(&self) -> bool {
        self.settled_snapshot_entered.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Let the held blocking fold go on to read the copy.
    #[cfg(any(test, feature = "testing"))]
    pub fn release_the_settled_snapshot(&self) {
        self.settled_snapshot_hold.store(false, std::sync::atomic::Ordering::Release);
    }

    /// Park at the snapshot hold when the test armed it: say it has arrived,
    /// then wait to be let go. One-shot.
    #[cfg(any(test, feature = "testing"))]
    pub fn pass_the_settled_snapshot_hold(&self) {
        if self.settled_snapshot_hold.load(std::sync::atomic::Ordering::Acquire) {
            self.settled_snapshot_entered.store(true, std::sync::atomic::Ordering::Release);
            while self.settled_snapshot_hold.load(std::sync::atomic::Ordering::Acquire) {
                std::thread::yield_now();
            }
            self.settled_snapshot_entered.store(false, std::sync::atomic::Ordering::Release);
        }
    }

    /// Make the next settled-turn build's encode fail on purpose.
    #[cfg(any(test, feature = "testing"))]
    pub fn fail_the_next_settled_encode(&self) {
        self.settled_encode_fail.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Whether the test armed an encode failure for this build.
    #[cfg(any(test, feature = "testing"))]
    pub fn maybe_fail_settled_encode(&self) -> bool {
        self.settled_encode_fail.swap(false, std::sync::atomic::Ordering::AcqRel)
    }

    /// Record that one settled-turn build ran its snapshot and fold.
    #[cfg(any(test, feature = "testing"))]
    pub fn note_settled_build(&self) {
        self.settled_builds.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    /// How many settled-turn builds ran, cache hits and joined flights aside.
    #[cfg(any(test, feature = "testing"))]
    pub fn settled_builds(&self) -> u64 {
        self.settled_builds.load(std::sync::atomic::Ordering::Acquire)
    }

    /// How many callers are parked on single-flight builds right now.
    #[cfg(any(test, feature = "testing"))]
    pub fn settled_waiters(&self) -> usize {
        let cache = self.settled_deltas.lock().unwrap_or_else(PoisonError::into_inner);
        cache.flights.values().map(|flight| flight.waiting()).sum()
    }

    /// How many settled-turn builds are claimed right now.
    #[cfg(any(test, feature = "testing"))]
    pub fn settled_flights(&self) -> usize {
        self.settled_deltas.lock().unwrap_or_else(PoisonError::into_inner).flights.len()
    }

    pub fn get(&self, slot: &SessionSlot) -> Option<Arc<Held>> {
        let held =
            self.held.lock().unwrap_or_else(PoisonError::into_inner).get(slot).map(Arc::clone);
        let seq = self.touch_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(held) = &held {
            held.touch(seq);
        } else {
            self.note_seen(slot, seq);
        }
        held
    }

    /// The stream epoch `slot`'s copy reflects: the epoch of the last seal
    /// applied for the seat.
    pub(crate) fn stream_epoch(&self, slot: &SessionSlot) -> u64 {
        self.settled_deltas
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .epochs
            .get(slot)
            .copied()
            .unwrap_or(0)
    }

    /// The stream epoch the held copy for `slot` reflects, read without the
    /// fold lock; `None` when the seat holds no copy.
    pub(crate) fn copy_stream_epoch(&self, slot: &SessionSlot) -> Option<u64> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(slot)
            .map(|held| held.stream_epoch())
    }

    /// Wait, up to `within`, for `slot`'s held copy to reach `want` (or a
    /// later epoch), answering whether it did.
    ///
    /// **Enabled before the look**, so a reseed landing between the state
    /// check and the wait is still seen rather than leaving the caller waiting
    /// out the bound.
    pub(crate) async fn await_copy_epoch(
        &self,
        slot: &SessionSlot,
        want: u64,
        within: std::time::Duration,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            let seeded = self.seeded_notice();
            tokio::pin!(seeded);
            seeded.as_mut().enable();
            if self.copy_stream_epoch(slot).is_some_and(|epoch| epoch >= want) {
                return true;
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            if tokio::time::timeout(left, seeded.as_mut()).await.is_err() {
                return self.copy_stream_epoch(slot).is_some_and(|epoch| epoch >= want);
            }
        }
    }

    /// The current copy generation for `slot`.
    #[cfg(test)]
    pub(crate) fn copy_generation(&self, slot: &SessionSlot) -> u64 {
        self.settled_deltas
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .generations
            .get(slot)
            .copied()
            .unwrap_or(0)
    }

    /// Note the stream epoch a frame carried, bumping the seat's epoch when the
    /// frame is a seal and no stamp was handed in; answers the epoch in force.
    fn record_stream_epoch(&self, slot: &SessionSlot, stamped: Option<u64>, seal: bool) -> u64 {
        let mut cache = self.settled_deltas.lock().unwrap_or_else(PoisonError::into_inner);
        let epoch = match cache.epochs.get_mut(slot) {
            Some(epoch) => epoch,
            None => cache.epochs.entry(slot.clone()).or_insert(0),
        };
        if let Some(stamped) = stamped {
            if stamped > *epoch {
                *epoch = stamped;
            }
        } else if seal {
            *epoch = epoch.saturating_add(1);
        }
        *epoch
    }

    /// Note the stream epoch a replayed ring frame carried, answering the
    /// seat's epoch in force.
    ///
    /// **A fill replays ring frames outside the fold**, so the copy it builds
    /// must name the epoch those frames were minted in even when the fold
    /// thread has not applied one of them yet.
    pub(crate) fn note_frame_epoch(&self, slot: &SessionSlot, epoch: u64) -> u64 {
        self.record_stream_epoch(slot, Some(epoch), false)
    }

    /// Assign `slot`'s next copy generation, clearing its cached deltas, and
    /// answer it with the stream epoch the copy reflects.
    fn fresh_copy_state(&self, slot: &SessionSlot) -> (u64, u64) {
        let mut cache = self.settled_deltas.lock().unwrap_or_else(PoisonError::into_inner);
        let generation = {
            let entry = cache.generations.entry(slot.clone()).or_insert(0);
            *entry = entry.saturating_add(1);
            *entry
        };
        let epoch = cache.epochs.get(slot).copied().unwrap_or(0);
        cache.entries.retain(|entry| entry.key.slot != *slot);
        (epoch, generation)
    }

    /// Bump only `slot`'s copy generation and drop its cached deltas, for a
    /// copy replaced or evicted while the stream epoch stays.
    fn bump_copy_generation(&self, slot: &SessionSlot) -> u64 {
        self.fresh_copy_state(slot).1
    }

    fn lookup_cached(cache: &SettledDeltaCache, key: &SettledDeltaKey) -> SettledDeltaLookup {
        let current_generation = cache.generations.get(&key.slot).copied().unwrap_or(0);
        let current_epoch = cache.epochs.get(&key.slot).copied().unwrap_or(0);
        if current_epoch != key.epoch {
            return SettledDeltaLookup::Miss;
        }
        match cache
            .entries
            .iter()
            .rev()
            .find(|entry| entry.matches(key) && entry.generation == current_generation)
        {
            None => SettledDeltaLookup::Miss,
            Some(entry) => match entry.frames.clone() {
                Some(frames) => SettledDeltaLookup::Frame(frames),
                None => SettledDeltaLookup::Nothing,
            },
        }
    }

    /// The built delta another connection cached for this turn end, if any.
    #[cfg(test)]
    pub(crate) fn cached_settled_delta(&self, key: &SettledDeltaKey) -> SettledDeltaLookup {
        let cache = self.settled_deltas.lock().unwrap_or_else(PoisonError::into_inner);
        Self::lookup_cached(&cache, key)
    }

    /// Look up the cache for one turn end and claim its build when it misses:
    /// one connection owns the build and any second asking for the same key
    /// waits for it rather than building the same frame again.
    pub(crate) fn begin_settled_delta(&self, key: &SettledDeltaKey) -> SettledDeltaClaim {
        let mut cache = self.settled_deltas.lock().unwrap_or_else(PoisonError::into_inner);
        let cached = Self::lookup_cached(&cache, key);
        if !matches!(cached, SettledDeltaLookup::Miss) {
            return SettledDeltaClaim::Cached(cached);
        }
        if let Some(flight) = cache.flights.get(key) {
            return SettledDeltaClaim::Wait(Arc::clone(flight));
        }
        let flight = Arc::new(SettledFlight::new());
        cache.flights.insert(key.clone(), Arc::clone(&flight));
        SettledDeltaClaim::Owner(SettledFlightGuard {
            cache: Arc::clone(&self.settled_deltas),
            key: key.clone(),
            flight,
        })
    }

    /// Share one built `SettledTurns` frame with the next subscriber to this
    /// turn end, bounded to the newest [`SETTLED_DELTA_CACHE`] entries.
    ///
    /// Answers whether the write was accepted: a write whose copy generation
    /// or stream epoch has moved since the snapshot was taken is refused, so a
    /// reseed cannot be followed by an older build's frame landing after the
    /// clear.
    pub(crate) fn cache_settled_delta(
        &self,
        key: &SettledDeltaKey,
        generation: u64,
        frames: Option<Arc<SettledFrames>>,
    ) -> bool {
        let mut cache = self.settled_deltas.lock().unwrap_or_else(PoisonError::into_inner);
        let current_generation = cache.generations.get(&key.slot).copied().unwrap_or(0);
        let current_epoch = cache.epochs.get(&key.slot).copied().unwrap_or(0);
        if current_generation != generation || current_epoch != key.epoch {
            return false;
        }
        if let Some(existing) = cache.entries.iter_mut().find(|entry| entry.matches(key)) {
            existing.frames = frames;
            existing.generation = generation;
            return true;
        }
        cache.entries.push_back(SettledDeltaEntry { key: key.clone(), generation, frames });
        while cache.entries.len() > SETTLED_DELTA_CACHE {
            cache.entries.pop_front();
        }
        true
    }

    /// Drop a seat's cached deltas from earlier epochs when an outcome for it
    /// is rejected as stale, leaving entries built for the current epoch
    /// alone: another connection may have just cached a valid delta for it.
    pub(crate) fn drop_stale_settled_deltas(&self, slot: &SessionSlot) {
        let mut cache = self.settled_deltas.lock().unwrap_or_else(PoisonError::into_inner);
        let current_epoch = cache.epochs.get(slot).copied().unwrap_or(0);
        cache.entries.retain(|entry| entry.key.slot != *slot || entry.key.epoch == current_epoch);
    }

    /// Whether the budget dropped this seat's retained memory, with no copy
    /// held since.
    pub fn was_evicted(&self, slot: &SessionSlot) -> bool {
        self.evicted.lock().unwrap_or_else(PoisonError::into_inner).contains(slot)
    }

    /// Whether this set holds a ring evictor handle.
    ///
    /// Test-only: `for_workspace` is the one production site that attaches
    /// the workspace's evictor, and a hand-built set cannot show it.
    #[cfg(any(test, feature = "testing"))]
    pub fn has_ring_evictor(&self) -> bool {
        self.ring_evictor.is_some()
    }

    /// Say a seat with no held copy was just seen, at `ordinal`.
    fn note_seen(&self, slot: &SessionSlot, ordinal: u64) {
        self.last_seen.lock().unwrap_or_else(PoisonError::into_inner).insert(slot.clone(), ordinal);
    }

    /// Hold the budget off `slot` while a read builds its record.
    ///
    /// **What keeps a rebuild from being evicted before it is served.** See
    /// the `readers` field: the guard spans the catch-up and the lookup.
    pub fn reading(&self, slot: &SessionSlot) -> ReadGuard<'_> {
        *self
            .readers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(slot.clone())
            .or_insert(0) += 1;
        ReadGuard { conversations: self, slot: slot.clone() }
    }

    /// Say a seat the fold has consumed `seq` for, never moving it backwards.
    ///
    /// **What a transcript seed needs.** A seed is a copy of the rows up to
    /// the number the read was catching up to, so marking that number is what
    /// stops a later fill from applying the same frames onto it; and it must
    /// never undo a number the fold marked while the seed was being read.
    pub fn advance_consumed(&self, slot: &SessionSlot, seq: u64) {
        let mut watches = self.consumed.lock().unwrap_or_else(PoisonError::into_inner);
        let watch = watches.entry(slot.clone()).or_insert_with(|| {
            let (tx, _rx) = tokio::sync::watch::channel(0);
            tx
        });
        if seq > *watch.borrow() {
            watch.send_replace(seq);
        }
    }

    /// Whether the seat's turn is in flight right now, from its own frames.
    ///
    /// `false` for a seat this transport has not heard of: nothing holds a
    /// turn there, and a reader folding its transcript is reading a settled
    /// conversation.
    pub fn live_of(&self, slot: &SessionSlot) -> bool {
        self.get(slot).is_some_and(|held| held.lock().live)
    }

    /// Hold `conversation` for `slot`, unless the stream got there first.
    pub fn insert(&self, slot: &SessionSlot, mut conversation: Conversation) -> Arc<Held> {
        let held = {
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            let entry = if let Some(existing) = held.get(slot) {
                Arc::clone(existing)
            } else {
                let (epoch, generation) = self.fresh_copy_state(slot);
                conversation.set_copy_state(epoch, generation);
                let entry = Arc::new(Held::new(conversation));
                self.adjust_total(entry.bytes().cast_signed());
                held.insert(slot.clone(), Arc::clone(&entry));
                entry
            };
            // **A seat just held or just read is the LRU's youngest**, so the
            // next eviction does not take the seat this call is serving. A
            // fresh `Held` starts at zero, which would read as the oldest.
            let seq = self.touch_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            entry.touch(seq);
            // **A copy is held again, so the seat is no longer an evicted
            // one**: its window's front is no longer the only thing the read
            // can rebuild from.
            self.evicted.lock().unwrap_or_else(PoisonError::into_inner).remove(slot);
            entry
        };
        self.seeded.notify_waiters();
        self.evict_over_budget(slot);
        held
    }

    /// Replace a seat's copy outright.
    ///
    /// **What a copy built from a ring stretch needs**: `insert` keeps what is
    /// there, and the stretch replaces it so the frames after it apply to the
    /// copy the read is served from. **The dispatch store is cleared by the
    /// seam that rebuilds, not here**: `fill_seat` clears it before replaying
    /// the ring's frames into it, so a clear after the replay would wipe the
    /// frames the rebuilt copy was just fed. `reseed`, `discard_held` and
    /// eviction clear at their own seams, and the cold seed clears before its
    /// insert.
    pub fn replace(&self, slot: &SessionSlot, mut conversation: Conversation) -> Arc<Held> {
        let (epoch, generation) = self.fresh_copy_state(slot);
        conversation.set_copy_state(epoch, generation);
        let (held, delta) = {
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            let fresh = Arc::new(Held::new(conversation));
            let fresh_bytes = fresh.bytes();
            let old = held.insert(slot.clone(), Arc::clone(&fresh));
            let old_bytes = old.as_ref().map_or(0, |held| held.bytes());
            // **A seat just replaced is the LRU's youngest**, the same as a
            // seat just inserted: the replacement is being served now.
            let seq = self.touch_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            fresh.touch(seq);
            self.evicted.lock().unwrap_or_else(PoisonError::into_inner).remove(slot);
            (fresh, fresh_bytes.cast_signed() - old_bytes.cast_signed())
        };
        self.adjust_total(delta);
        self.seeded.notify_waiters();
        self.evict_over_budget(slot);
        held
    }

    /// Drop a seat's held copy after a frame fold panicked on it, under the
    /// caller's fill lock, and reset the watermark so the next read rebuilds
    /// or seeds the copy rather than skipping the frame that failed.
    ///
    /// **The ring stays only when its epoch opened without rows.** A seat
    /// whose latest seal carried history had that history applied from the
    /// seal frame itself, which the fold has already consumed - the ring
    /// cannot carry it, so keeping the ring would leave every later read
    /// refused `AwaitsSeal` for the rest of the epoch. Shedding the ring also
    /// clears the seal's `sealed_with_rows` mark, so the next read seeds from
    /// the transcript (the eviction contract) instead. A seat whose epoch
    /// opened with no rows keeps its ring so a fresh-seat copy rebuilds from
    /// it.
    ///
    /// The caller holds `slot`'s fill lock, so no concurrent fill or seed can
    /// interleave between the panic and the discard.
    pub fn discard_under_fill(&self, slot: &SessionSlot) {
        let shed_ring =
            self.ring_evictor.as_ref().is_some_and(|evictor| evictor.epoch_opened_with_rows(slot));
        self.discard_held(slot, shed_ring);
    }

    /// Drop a seat's held copy AND its ring after a fill's frame replay
    /// panicked on it, under the caller's fill lock.
    ///
    /// **The ring is always shed.** The frame that panicked is in the ring;
    /// replaying it would panic again, so the next read seeds from the
    /// transcript instead.
    pub fn shed_after_fill_panic(&self, slot: &SessionSlot) {
        self.discard_held(slot, true);
    }

    /// Shared interior of [`Self::discard_under_fill`] and
    /// [`Self::shed_after_fill_panic`]; the caller holds the seat's fill lock.
    fn discard_held(&self, slot: &SessionSlot, shed_ring: bool) {
        let bytes = {
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            held.remove(slot).map(|evicted| evicted.bytes())
        };
        if let Some(bytes) = bytes {
            self.subtract_total(bytes);
        }
        if shed_ring && let Some(evictor) = &self.ring_evictor {
            evictor.evict_ring(slot);
        }
        // **The dispatch store goes with the copy.** A rebuilt copy takes its
        // frames from the ring again; leaving the store standing would append
        // those same frames twice.
        self.dispatch_clear(slot);
        self.evicted.lock().unwrap_or_else(PoisonError::into_inner).insert(slot.clone());
        self.consumed(slot, 0);
        // **A discarded copy is a new generation.** An in-flight settled-turn
        // build that read the copy this discarded must not write its stale
        // delta back into the cache or be served for the next copy.
        self.bump_copy_generation(slot);
        // Wake an in-flight waiter so it re-checks whether a copy has
        // arrived; a wake does not promise a copy exists.
        self.seeded.notify_waiters();
    }

    /// A future that resolves when some seat's copy is first held or reseeded.
    ///
    /// **Enable it before looking the seat up**, or a seat seeded between the
    /// lookup and the wait leaves the caller waiting for something that has
    /// already happened - and bound the wait, because a seat whose session is
    /// gone never answers at all.
    ///
    /// A reseed counts: a seal the header has already moved on from lands on
    /// the copy the seat holds, in place, so a reader waiting for that copy
    /// to become current is woken by it rather than by the seat's first hold.
    ///
    /// A fold-panic discard wakes this notice too: dropping the seat's copy
    /// under the fill lock notifies all waiters so a caller waiting for a copy
    /// re-checks. A wake does not promise a copy is available; the waiter
    /// re-checks and keeps waiting until its own bound.
    pub fn seeded_notice(&self) -> tokio::sync::futures::Notified<'_> {
        self.seeded.notified()
    }

    /// Fold one update into the seat it names.
    ///
    /// `seq` is the number the frame was minted under; the copy records it as
    /// the newest it reflects. This carries no stream epoch, so a seal's epoch
    /// is counted from the seals applied; the transport's fold and fill call
    /// `Self::apply_at` with the epoch the fanout stamped on the frame.
    pub fn apply(&self, update: &SessionUpdate, seq: Option<u64>) {
        self.apply_at(update, seq, None);
    }

    /// Fold one update stamped with the stream epoch its frame carried.
    ///
    /// A seal moves the seat's epoch to the stamp (or one past the current
    /// when none was given) and reseeds the copy; every other update moves the
    /// copy's epoch with the seat's without touching its generation, so the
    /// copy validates the spans a settled-turn build reads against the epoch
    /// its turn-end frame was minted in.
    pub(crate) fn apply_at(&self, update: &SessionUpdate, seq: Option<u64>, epoch: Option<u64>) {
        let Some(slot) = update.slot() else {
            return;
        };
        let seal = matches!(
            update,
            SessionUpdate::Connected { .. } | SessionUpdate::SessionReplaced { .. }
        );
        let epoch = self.record_stream_epoch(slot, epoch, seal);
        let mut delta = 0isize;
        match update {
            // A connect and a resume say the same thing about this seat -
            // here is its conversation - so they RESEED it, materialising it
            // if this is the first word about the seat. Appending instead
            // would put the history in front of the frames the seat already
            // carried.
            SessionUpdate::Connected { history, compaction_count, dropped, session_id, .. }
            | SessionUpdate::SessionReplaced {
                history,
                compaction_count,
                dropped,
                session_id,
                ..
            } => {
                self.reseed(slot, history, *compaction_count, *dropped, Some(session_id));
            }
            // Every other slotted update folds into the copy the seat holds,
            // or is dropped when it holds none.
            _ => {
                let Some(held) = self.get(slot) else {
                    return;
                };
                // The delivery row's parse and its failure log run before the
                // seat's lock is taken, so a bad delivery payload never holds
                // the fold's lock.
                let forged = forged_row(update, slot);
                let mut conversation = held.lock();
                held.move_stream_epoch(&mut conversation, epoch);
                self.fold_frame(slot, &mut conversation, update, seq, forged);
                delta = held.reweigh(&conversation);
            }
        }
        self.adjust_total(delta);
        self.evict_over_budget(slot);
    }

    /// Put `history` on `slot`, materialising the seat when this is the first
    /// word about it.
    ///
    /// **Held means reseed and NOT insert**: `insert` keeps what is there, so
    /// a connect on a seat already carrying a conversation would leave that
    /// conversation in place and the new history discarded.
    ///
    /// The watermark goes to zero: a seal opens a new epoch, whose frame
    /// count starts at 1.
    fn reseed(
        &self,
        slot: &SessionSlot,
        history: &[Message],
        compaction_count: u32,
        carried: usize,
        occupant: Option<&forge_primitives::SessionId>,
    ) {
        // **A new epoch drops the seat's dispatch store with the old copy.**
        // The store belongs to the copy it was fed beside; latest words start
        // from the frames that follow the seal.
        self.dispatch_clear(slot);
        if let Some(held) = self.get(slot) {
            let delta = {
                let mut conversation = held.lock();
                conversation.seed(history.to_vec(), compaction_count, carried);
                conversation.set_watermark(0);
                // **The new epoch and generation move under the copy's own
                // lock**, so a settled-turn snapshot sees either the old copy
                // with its old epoch or the new copy with the new epoch, never
                // the new rows under the old epoch.
                let (epoch, generation) = self.fresh_copy_state(slot);
                conversation.set_copy_state(epoch, generation);
                held.stream_epoch.store(epoch, std::sync::atomic::Ordering::Release);
                // **The lock-free mirror moves with the conversation it
                // mirrors**, in one step: a reader deciding whether this copy
                // is the seat's must never wait for the fold, and must never
                // read the previous run beside the new one.
                held.reseat(&mut conversation, occupant);
                held.reweigh(&conversation)
            };
            // A reader waiting for a copy of another occupant is waiting for
            // exactly this, and it landed in place.
            self.seeded.notify_waiters();
            self.adjust_total(delta);
            self.evict_over_budget(slot);
        } else {
            let mut conversation = Conversation::new(history.to_vec(), compaction_count, carried);
            conversation.set_watermark(0);
            if let Some(occupant) = occupant {
                conversation.set_occupant(Some(occupant.clone()));
            }
            self.insert(slot, conversation);
        }
    }

    /// How many seats are held.
    pub fn len(&self) -> usize {
        self.held.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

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
/// over-bound and evicted reads are not kept.** An unchanged key serves the
/// rows its own read produced; within the window the re-key's wall clock and
/// the cron-name store can still differ (below), and a moved transcript, a
/// moved sidecar or a new delivered prompt takes a fresh read. The live
/// orchestrator session's files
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
    delivered: forge_primitives::transcript_rows::DeliveredStamp,
    at: std::time::Instant,
    /// An upper bound on the wire bytes the read may parse (see
    /// `TranscriptRevision::parsed_bytes`) plus its per-message overhead,
    /// charged against [`CONVERSATION_READ_CACHE_BYTES`].
    charge: u64,
    read: Arc<forge_primitives::ConversationHistory>,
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

/// The transport's repair-read cache: one seat's last whole transcript read,
/// held so a catch-up burst of seat-range asks shares one parse.
///
/// The socket is the only caller: a return after a hidden spell asks range
/// after range, and every ask used to read the transcript from disk again.
/// The cache belongs to the transport rather than the view surface because
/// what it serves is the socket's repair path, not a read verb a view names.
pub struct ConversationReadCache {
    workspace: Arc<forge_workspace::Workspace>,
    /// The last whole read per seat, so a catch-up burst's repairs share one
    /// parse (see [`CONVERSATION_READ_WINDOW`]).
    reads: Mutex<HashMap<SessionSlot, CachedConversationRead>>,
    /// How long a held read may still answer, in milliseconds: the window is
    /// a field rather than the constant so a test drives expiry instead of
    /// racing a real clock.
    window_ms: std::sync::atomic::AtomicU64,
    /// The total wire the held reads may reach, as a field for the same
    /// reason: a test can force an eviction without a 128 MiB transcript.
    cache_bytes: std::sync::atomic::AtomicU64,
    /// One read in flight per seat: two asks that missed together share the
    /// leader's parse when its read is kept, and the follower re-checks the
    /// map after the leader's read lands.
    /// Pruned by [`Self::release_flight`] so the map holds no lock per seat
    /// the process ever asked for.
    flights: std::sync::Mutex<HashMap<SessionSlot, Arc<std::sync::Mutex<()>>>>,
    #[cfg(any(test, feature = "testing"))]
    /// Where a test parks a generation of asks between their miss and their
    /// flight, so they all miss before any reads, and can change the files
    /// between an ask's pre-flight key and its post-wait key. Test-only.
    gate: std::sync::Mutex<Option<ArmedReadGate>>,
    /// How many whole reads were parsed, so a test can prove a burst shared
    /// one and a changed file took a fresh one.
    #[cfg(any(test, feature = "testing"))]
    reads_run: std::sync::atomic::AtomicU64,
}

impl ConversationReadCache {
    pub fn new(workspace: Arc<forge_workspace::Workspace>) -> Self {
        Self {
            workspace,
            reads: std::sync::Mutex::new(std::collections::HashMap::new()),
            window_ms: std::sync::atomic::AtomicU64::new(
                u64::try_from(CONVERSATION_READ_WINDOW.as_millis()).unwrap_or(u64::MAX),
            ),
            cache_bytes: std::sync::atomic::AtomicU64::new(CONVERSATION_READ_CACHE_BYTES),
            flights: std::sync::Mutex::new(std::collections::HashMap::new()),
            #[cfg(any(test, feature = "testing"))]
            gate: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            reads_run: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// The shared whole read `slot`'s transcript can answer a repair ask
    /// with, kept for the next ask while the window holds.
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
    /// through the seat's flight when the read is kept; an empty or
    /// over-bound read is taken again by the follower.
    pub(crate) fn shared(
        &self,
        slot: &SessionSlot,
        cwd_raw: &std::path::Path,
    ) -> Option<Arc<forge_primitives::ConversationHistory>> {
        let (session_id, cwd) = transcript_place(&self.workspace, slot, cwd_raw)?;
        let (revision, delivered) = self.key(slot, &session_id, &cwd);
        // **The pre-flight miss is kept.** Its lookup is the one that drops
        // a stale entry, so the post-wait lookup then finds nothing; without
        // this the record would say "no held read" for a read that was
        // replaced after its files moved.
        let preflight = match self.held(slot, &session_id, &cwd, revision.as_ref(), &delivered) {
            Ok(read) => return Some(read),
            Err(miss) => miss,
        };
        // **One read in flight per seat.** Two asks that missed together
        // would otherwise parse the same file twice; the follower waits here
        // and finds the leader's read in the map above.
        let flight = {
            let mut flights =
                self.flights.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(flights.entry(slot.clone()).or_default())
        };
        #[cfg(any(test, feature = "testing"))]
        self.pass_test_gate();
        let flying = flight.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // **The key this ask reads and keeps under is the one after the
        // wait.** A follower that kept its pre-wait revision or stamp could
        // drop a newer valid entry another ask just stored and parse again
        // behind it; an old key would also hold rows under files that have
        // already moved.
        let Some((session_id, cwd)) = transcript_place(&self.workspace, slot, cwd_raw) else {
            drop(flying);
            drop(flight);
            self.release_flight();
            return None;
        };
        let (revision, delivered) = self.key(slot, &session_id, &cwd);
        let miss = match self.held(slot, &session_id, &cwd, revision.as_ref(), &delivered) {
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
        // **Every parse this cache takes passes here**, so this is where a
        // cached read is counted: the burst's claim is that several asks
        // share one, and the transport test reads this to prove the call
        // site still takes the shared path. The surface's own whole-read
        // verb does not count here - it never goes through the cache.
        #[cfg(any(test, feature = "testing"))]
        self.reads_run.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let history = Arc::new(read_repair_conversation(&self.workspace, slot, &session_id, &cwd));
        self.keep(slot, &session_id, &cwd, revision, delivered, &history, miss);
        drop(flying);
        drop(flight);
        self.release_flight();
        Some(history)
    }

    /// The key a read of `slot`'s transcript would be taken under right now:
    /// the files' own revision and the delivery stamp the transforms read.
    fn key(
        &self,
        slot: &SessionSlot,
        session_id: &str,
        cwd: &str,
    ) -> (
        Option<forge_workspace::userdata::catalog::scan::TranscriptRevision>,
        forge_primitives::transcript_rows::DeliveredStamp,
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
        let mut flights = self.flights.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        flights.retain(|_, held| Arc::strong_count(held) > 1);
    }

    /// The held read `slot`'s current files and delivery state can answer
    /// with, and the entry dropped when they cannot:
    /// **an entry past its window or past its key answers nothing again**, so
    /// an ask that turns out to need a fresh read does not leave it standing.
    /// The miss says why, for the record the read writes.
    fn held(
        &self,
        slot: &SessionSlot,
        session_id: &str,
        cwd: &str,
        revision: Option<&forge_workspace::userdata::catalog::scan::TranscriptRevision>,
        delivered: &forge_primitives::transcript_rows::DeliveredStamp,
    ) -> Result<Arc<forge_primitives::ConversationHistory>, ReadMiss> {
        let Some(revision) = revision else {
            // **A vanished transcript still drops its held entry**, so the
            // "dropped by the seat's own next ask" the window doc promises
            // holds for this path too.
            self.reads.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(slot);
            return Err(ReadMiss::NoFile);
        };
        let window = std::time::Duration::from_millis(
            self.window_ms.load(std::sync::atomic::Ordering::Relaxed),
        );
        let mut reads = self.reads.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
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
    fn keep(
        &self,
        slot: &SessionSlot,
        session_id: &str,
        cwd: &str,
        revision: Option<forge_workspace::userdata::catalog::scan::TranscriptRevision>,
        delivered: forge_primitives::transcript_rows::DeliveredStamp,
        history: &Arc<forge_primitives::ConversationHistory>,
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
        let bound = self.cache_bytes.load(std::sync::atomic::Ordering::Relaxed);
        let window = std::time::Duration::from_millis(
            self.window_ms.load(std::sync::atomic::Ordering::Relaxed),
        );
        let mut reads = self.reads.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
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

    /// How many whole transcript reads this cache parsed. Test-only: the
    /// repair burst's whole claim is that several asks share one.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_reads(&self) -> u64 {
        self.reads_run.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Drive the repair read's validity window, so a test states expiry
    /// rather than racing a real second. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn set_window(&self, window: std::time::Duration) {
        self.window_ms.store(
            u64::try_from(window.as_millis()).unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// Drive the repair cache's byte bound, so a test forces an eviction or
    /// the over-bound skip without a 128 MiB transcript. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn set_cache_bytes(&self, bytes: u64) {
        self.cache_bytes.store(bytes, std::sync::atomic::Ordering::Relaxed);
    }

    /// Park the next `passes` asks between their miss and their flight, so
    /// they all miss before any reads, and hold a second barrier a test
    /// clears after changing the files the key is taken from. Test-only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_gate(&self, gate: ConversationReadGate) {
        *self.gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(ArmedReadGate { passes: gate.passes, parked: gate.parked, resume: gate.resume });
    }

    /// **One generation, `passes` asks wide.** Each ask that reaches the
    /// gate takes one pass and parks; the seed is spent and dropped when the
    /// last one takes its own, so an ask after the generation - or after the
    /// scope's assertion - passes straight through instead of parking alone.
    #[cfg(any(test, feature = "testing"))]
    fn pass_test_gate(&self) {
        let mut held = self.gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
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
}

/// The session id and the working directory a transcript read for `slot`
/// needs, each unmet case recorded as it was met.
///
/// **The id is the live occupant's when there is one, and the store's own
/// row otherwise.** A sleeping seat still has a session - the one a wake
/// resumes - and its transcript is what a view opening on it reads, so a
/// read that resolved only pooled sessions drew a sleeping seat empty.
pub(crate) fn transcript_place(
    workspace: &forge_workspace::Workspace,
    slot: &SessionSlot,
    cwd_raw: &std::path::Path,
) -> Option<(String, String)> {
    let Some(session_id) = workspace.transcript_session_id_for(slot) else {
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
        let Some(recorded) = workspace.cwd_for_session(slot) else {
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
        std::path::PathBuf::from(recorded)
    } else {
        cwd_raw.to_path_buf()
    };
    let cwd = workspace.git_scan_cwd_for_session(slot, &cwd_raw);
    Some((session_id, cwd.to_string_lossy().into_owned()))
}

/// One whole read of a placed session's transcript, with the transforms
/// every path that serves the record shares.
///
/// **The chat copy carries main frames only.** An expanded agent row reads
/// its dispatch's sidecar on demand, so the seed stops folding sidecars in.
pub(crate) fn read_conversation(
    workspace: &forge_workspace::Workspace,
    slot: &SessionSlot,
    session_id: &str,
    cwd: &str,
) -> forge_primitives::ConversationHistory {
    read_conversation_with(workspace, slot, session_id, cwd, false)
}

/// The repair read's whole transcript: the session's rows with sub-agent
/// sidecars folded in under their dispatches, so the stream-numbered repair
/// keeps its numbered slots (a parented frame occupies one slot the repair
/// answers as a numbered placeholder).
pub(crate) fn read_repair_conversation(
    workspace: &forge_workspace::Workspace,
    slot: &SessionSlot,
    session_id: &str,
    cwd: &str,
) -> forge_primitives::ConversationHistory {
    read_conversation_with(workspace, slot, session_id, cwd, true)
}

/// [`read_conversation`] over either the main thread alone or the folded
/// read the repair numbering needs.
fn read_conversation_with(
    workspace: &forge_workspace::Workspace,
    slot: &SessionSlot,
    session_id: &str,
    cwd: &str,
    folded: bool,
) -> forge_primitives::ConversationHistory {
    let read = if folded {
        forge_workspace::session_history(workspace.config_dir(), session_id, cwd)
    } else {
        forge_workspace::session_history_main_thread(workspace.config_dir(), session_id, cwd)
    };
    // **The page carries the delivery id, not the CLI's** (#3073). A prompt
    // pressed into a running turn comes back from the transcript under an id
    // the CLI minted; this process's own record of what it drew puts its id
    // back, so a client holds one id for one prompt and the live row and the
    // page row are the same row.
    let delivered = workspace.delivered_log(slot);
    let mut messages = crate::transcript::rekey_delivered(
        crate::transcript::notices_as_blocks(read.messages),
        &delivered,
        crate::transcript::now_ms(),
    );
    // **The read half of the row's own block**, attached where the
    // transcript is read so every path cut from it - the cold open, a page
    // below the held window, the seed a reconnect takes - serves the same
    // row the live frame drew.
    workspace.attach_cron_blocks(slot, &mut messages);
    forge_primitives::ConversationHistory {
        messages,
        compaction_count: read.compaction_count,
        session_id: Some(session_id.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use forge_primitives::{ContentBlock, SessionId};
    use forge_workspace::ConversationEvictor;
    use forge_workspace::conversation_window::{CONVERSATION_CAP, CONVERSATION_SLACK};

    use super::*;

    fn a_seat() -> SessionSlot {
        SessionSlot::orchestrator("TestOrg", "proj")
    }

    /// **A copy with no occupant answers for any occupant.** The arm is
    /// load-bearing, not defensive: a transcript that named no session seeds
    /// a copy with no occupant, and reading it as "not the seat's" would drop
    /// that copy's history.
    #[test]
    fn a_copy_with_no_occupant_matches_any_occupant() {
        let bare = Held::new(Conversation::empty());
        assert!(
            bare.holds_occupant(Some(&SessionId::from("6c2d3e4f-5061-4b72-8839-ad1e2f3a4b56"))),
            "an occupant-less copy must match a live header, or a sleeping seat answers empty",
        );

        let mut seeded = Conversation::empty();
        let old = SessionId::from("1f2e3d4c-5b6a-4978-8801-1234567890ab");
        let new = SessionId::from("2a3b4c5d-6e7f-4809-9a1b-234567890abc");
        seeded.set_occupant(Some(old.clone()));
        let seeded = Held::new(seeded);
        assert!(seeded.holds_occupant(Some(&old)), "a copy of the current occupant is the seat's");
        assert!(!seeded.holds_occupant(Some(&new)), "a copy of another occupant is no copy");
    }

    /// The turn-end span this copy recorded for `seq`, read under its lock.
    fn turn_span(held: &Conversations, seq: u64) -> Option<(usize, usize)> {
        let conversation = held.get(&a_seat()).expect("the seat is held");
        let conversation = conversation.lock();
        conversation.turn_end_span(seq)
    }

    /// **Each turn end records the span it settled**, in the conversation's
    /// own numbering, and a replayed frame changes nothing.
    #[test]
    fn a_turn_end_span_runs_from_the_previous_end_and_moves_on() {
        let held = Conversations::new();
        held.insert(
            &a_seat(),
            Conversation::new(vec![a_frame("seed one"), a_frame("seed two")], 0, 0),
        );
        let end = SessionUpdate::TurnComplete { key: a_seat(), terminal_reason: None };
        held.apply(
            &SessionUpdate::ChatAppended {
                key: a_seat(),
                msg: a_frame("first appended"),
                source: None,
            },
            Some(1),
        );
        held.apply(&end, Some(2));
        assert_eq!(
            turn_span(&held, 2),
            Some((2, 3)),
            "the first span runs from the seed's end to the frame's own end",
        );

        held.apply(
            &SessionUpdate::ChatAppended {
                key: a_seat(),
                msg: a_frame("second appended"),
                source: None,
            },
            Some(3),
        );
        held.apply(
            &SessionUpdate::ChatAppended {
                key: a_seat(),
                msg: a_frame("third appended"),
                source: None,
            },
            Some(4),
        );
        held.apply(&end, Some(5));
        assert_eq!(
            turn_span(&held, 5),
            Some((3, 5)),
            "the next span starts where the previous one stopped",
        );

        held.apply(&end, Some(5));
        assert_eq!(turn_span(&held, 5), Some((3, 5)), "a replayed end leaves its span as it was");
        held.apply(
            &SessionUpdate::ChatAppended {
                key: a_seat(),
                msg: a_frame("after the replay"),
                source: None,
            },
            Some(6),
        );
        held.apply(&end, Some(7));
        assert_eq!(
            turn_span(&held, 7),
            Some((5, 6)),
            "and the next span still starts at the last recorded end",
        );
    }

    /// **Replaying an older turn-end seq after a newer one changes nothing.**
    /// A guard that only looked at the newest mark would push a shadowing
    /// mark over the original span and move the next start.
    #[test]
    fn a_replayed_older_turn_end_leaves_its_span_original() {
        let held = Conversations::new();
        held.insert(&a_seat(), Conversation::new(vec![a_frame("seed")], 0, 0));
        let end = SessionUpdate::TurnComplete { key: a_seat(), terminal_reason: None };
        for seq in 1..=2u64 {
            held.apply(
                &SessionUpdate::ChatAppended {
                    key: a_seat(),
                    msg: a_frame(&format!("row {seq}")),
                    source: None,
                },
                Some(seq),
            );
        }
        // Two turn ends: seq 3 settles rows after the seed through row 2, seq
        // 6 settles rows 3 and 4.
        held.apply(&SessionUpdate::TurnComplete { key: a_seat(), terminal_reason: None }, Some(3));
        assert_eq!(turn_span(&held, 3), Some((1, 3)), "precondition: the first span");
        for seq in 4..=5u64 {
            held.apply(
                &SessionUpdate::ChatAppended {
                    key: a_seat(),
                    msg: a_frame(&format!("row {seq}")),
                    source: None,
                },
                Some(seq),
            );
        }
        held.apply(&SessionUpdate::TurnComplete { key: a_seat(), terminal_reason: None }, Some(6));
        assert_eq!(turn_span(&held, 6), Some((3, 5)), "precondition: the second span");

        // Replay the older seq after the newer mark.
        held.apply(&end, Some(3));
        assert_eq!(turn_span(&held, 3), Some((1, 3)), "the older span stays as it was recorded");
        assert_eq!(turn_span(&held, 6), Some((3, 5)), "and the newer span is untouched");
        held.apply(
            &SessionUpdate::ChatAppended { key: a_seat(), msg: a_frame("row 6"), source: None },
            Some(7),
        );
        held.apply(&SessionUpdate::TurnComplete { key: a_seat(), terminal_reason: None }, Some(8));
        assert_eq!(
            turn_span(&held, 8),
            Some((5, 6)),
            "and the next span still starts at the last recorded end",
        );
    }

    /// **A tail copy's first turn-end span starts at its base**, not at the
    /// empty copy's zero.
    #[test]
    fn a_tail_copy_records_a_turn_end_span_from_its_base() {
        let mut tail = Conversation::tail();
        assert_eq!(tail.dropped(), 1, "precondition: the rebuilt front is a cut at one");
        tail.append(a_frame("first after the cut"));
        tail.note_turn_end(1);
        assert_eq!(tail.turn_end_span(1), Some((1, 2)), "the span starts at the tail's own base");
    }

    /// **A reseed clears the turn-end spans and resets where the next one
    /// starts**, so a span from before it never crosses into the new window.
    #[test]
    fn a_reseed_resets_the_turn_end_span() {
        let held = Conversations::new();
        held.insert(&a_seat(), Conversation::new(vec![a_frame("seed")], 0, 0));
        held.apply(
            &SessionUpdate::ChatAppended {
                key: a_seat(),
                msg: a_frame("before the reseed"),
                source: None,
            },
            Some(1),
        );
        held.apply(&SessionUpdate::TurnComplete { key: a_seat(), terminal_reason: None }, Some(2));
        assert_eq!(turn_span(&held, 2), Some((1, 2)), "precondition: a span before the reseed");

        let history: Vec<Message> = (0..5).map(|at| a_frame(&format!("reseed {at}"))).collect();
        held.apply(&a_connect(history, 0), None);
        assert_eq!(turn_span(&held, 2), None, "a reseed clears the spans recorded before it");

        held.apply(
            &SessionUpdate::ChatAppended {
                key: a_seat(),
                msg: a_frame("after the reseed"),
                source: None,
            },
            Some(3),
        );
        held.apply(&SessionUpdate::TurnComplete { key: a_seat(), terminal_reason: None }, Some(4));
        assert_eq!(
            turn_span(&held, 4),
            Some((5, 6)),
            "the first span after a reseed starts at the reseed's own end",
        );
    }

    /// **A window drop moves the held indices but not the numbering a span
    /// is recorded in**: the absolute positions of the frames stay exact
    /// across the drop.
    #[test]
    fn a_window_drop_keeps_turn_end_span_positions() {
        let held = Conversations::new();
        let seed = a_frame("seed");
        let seeded: Vec<Message> = vec![seed; CONVERSATION_CAP];
        let seeded_len = seeded.len();
        held.insert(&a_seat(), Conversation::new(seeded, 0, 0));
        {
            let conversation = held.get(&a_seat()).expect("the seat is held");
            let conversation = conversation.lock();
            assert_eq!(conversation.dropped(), 0, "precondition: the seed fits the window");
            assert_eq!(conversation.messages().len(), seeded_len);
        }
        // The window grows into its slack and sheds its front on the frame
        // that pushes it past `CONVERSATION_CAP + CONVERSATION_SLACK`.
        let appended = CONVERSATION_SLACK + 1;
        let chat =
            SessionUpdate::ChatAppended { key: a_seat(), msg: a_frame("appended"), source: None };
        for _ in 0..appended {
            held.apply(&chat, None);
        }
        held.apply(&SessionUpdate::TurnComplete { key: a_seat(), terminal_reason: None }, Some(1));

        assert_eq!(
            turn_span(&held, 1),
            Some((seeded_len, seeded_len + appended)),
            "the span keeps the conversation's absolute numbering across the drop",
        );
        let conversation = held.get(&a_seat()).expect("the seat is held");
        let conversation = conversation.lock();
        assert!(conversation.dropped() > 0, "precondition: the window shed its front");
        assert_eq!(
            conversation.dropped().saturating_add(conversation.messages().len()),
            seeded_len + appended,
            "and the window still ends at the conversation's newest row",
        );
    }

    /// **An eviction clears the consumed watermark with the copy.** The
    /// watermark belongs to the dropped copy; left standing it would tell a
    /// catch-up a missing seat is current, and catch_up refuses a stale mark
    /// beside a missing copy. The copy generation moves and any cached delta
    /// for it goes with the copy so a stale build cannot land after the clear.
    #[test]
    fn an_eviction_clears_the_consumed_watermark() {
        let first = Conversation::new(vec![a_frame("first seat")], 0, 0);
        let weight = first.bytes();
        assert!(weight > 0, "precondition: the copy weighs something");
        let held = Conversations::with_budget(weight, None);
        held.insert(&a_seat(), first);
        held.consumed(&a_seat(), 9);
        assert_eq!(held.consumed_for(&a_seat()), 9, "precondition: the copy took its mark");
        let generation = held.copy_generation(&a_seat());
        let key = SettledDeltaKey::new(&a_seat(), 1, 0, None, 4_096, 2_048);
        let frames = Arc::new(SettledFrames::new(Arc::from("{\"kind\":\"settled_turns\"}")));
        assert!(
            held.cache_settled_delta(&key, generation, Some(Arc::clone(&frames))),
            "precondition: the copy's delta is cached under its generation",
        );

        let other = SessionSlot::orchestrator("Org", "other");
        held.insert(&other, Conversation::new(vec![a_frame("other seat")], 0, 0));

        assert!(held.get(&a_seat()).is_none(), "the first seat was evicted under the budget");
        assert_eq!(
            held.consumed_for(&a_seat()),
            0,
            "and its consumed watermark went with the copy",
        );
        assert_eq!(
            held.copy_stream_epoch(&a_seat()),
            None,
            "no copy epoch stands for the evicted seat"
        );
        assert!(
            held.copy_generation(&a_seat()) > generation,
            "the eviction bumped the copy generation",
        );
        assert!(
            matches!(held.cached_settled_delta(&key), SettledDeltaLookup::Miss),
            "and cleared the seat's cached delta",
        );
    }

    /// **The lock-free copy epoch mirror follows the copy across a reseed and
    /// its wait wakes when the copy reaches the wanted epoch.**
    #[tokio::test]
    async fn awaiting_the_copy_epoch_returns_once_the_reseed_lands() {
        let held = Arc::new(Conversations::new());
        held.insert(&a_seat(), Conversation::new(vec![a_frame("seed")], 0, 0));
        assert_eq!(held.copy_stream_epoch(&a_seat()), Some(0), "a fresh copy stands at epoch 0");
        let driver = {
            let held = Arc::clone(&held);
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                held.apply_at(&a_connect(Vec::new(), 0), None, Some(1));
            })
        };
        assert!(
            held.await_copy_epoch(&a_seat(), 1, std::time::Duration::from_secs(5)).await,
            "the wait returned when the reseed moved the copy to epoch 1",
        );
        assert_eq!(held.copy_stream_epoch(&a_seat()), Some(1));
        driver.await.expect("the driver completed");
    }

    /// **The shared delta cache is keyed by seat, seq, epoch, occupant, budget
    /// and cap, bounded to its newest entries, cleared for a seat on reseed,
    /// and refuses a write whose generation has moved.**
    #[test]
    fn the_settled_delta_cache_is_bounded_keyed_and_cleared_on_reseed() {
        let held = Conversations::new();
        let occupant = SessionId::from("5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45");
        let text: Arc<str> = Arc::from("{\"kind\":\"settled_turns\"}");
        let key =
            |seq: u64, epoch: u64, occupant: Option<&SessionId>, budget: usize, cap: usize| {
                SettledDeltaKey::new(&a_seat(), seq, epoch, occupant, budget, cap)
            };
        let first = key(1, 0, Some(&occupant), 4_096, 2_048);
        assert!(
            matches!(held.cached_settled_delta(&first), SettledDeltaLookup::Miss),
            "precondition: a miss before anything is cached",
        );
        let generation = held.copy_generation(&a_seat());
        let frames = Arc::new(SettledFrames::new(Arc::clone(&text)));
        assert!(
            held.cache_settled_delta(&first, generation, Some(Arc::clone(&frames))),
            "a current-generation write is accepted",
        );
        assert!(
            matches!(
                held.cached_settled_delta(&first),
                SettledDeltaLookup::Frame(cached) if cached.text() == text
            ),
            "the same key hits",
        );
        assert!(
            matches!(
                held.cached_settled_delta(&key(1, 0, None, 4_096, 2_048)),
                SettledDeltaLookup::Miss
            ),
            "another occupant misses",
        );
        assert!(
            matches!(
                held.cached_settled_delta(&key(1, 0, Some(&occupant), 8_192, 2_048)),
                SettledDeltaLookup::Miss
            ),
            "the effective budget is part of the key",
        );
        assert!(
            matches!(
                held.cached_settled_delta(&key(1, 0, Some(&occupant), 4_096, 1_024)),
                SettledDeltaLookup::Miss
            ),
            "the tool-record cap is part of the key",
        );
        let empty = key(2, 0, Some(&occupant), 4_096, 2_048);
        assert!(held.cache_settled_delta(&empty, generation, None));
        assert!(
            matches!(held.cached_settled_delta(&empty), SettledDeltaLookup::Nothing),
            "an empty span is a cache hit that sends nothing",
        );

        for seq in 0..=SETTLED_DELTA_CACHE as u64 {
            let cached = key(100 + seq, 0, Some(&occupant), 4_096, 2_048);
            held.cache_settled_delta(&cached, generation, Some(Arc::clone(&frames)));
        }
        assert!(
            matches!(held.cached_settled_delta(&first), SettledDeltaLookup::Miss),
            "the cache keeps only its newest entries",
        );
        assert!(
            matches!(
                held.cached_settled_delta(&key(
                    100 + SETTLED_DELTA_CACHE as u64,
                    0,
                    Some(&occupant),
                    4_096,
                    2_048
                )),
                SettledDeltaLookup::Frame(_)
            ),
            "and the newest is still held",
        );

        let mut conversation = Conversation::new(vec![a_frame("seed")], 0, 0);
        conversation.set_occupant(Some(occupant.clone()));
        held.insert(&a_seat(), conversation);
        let generation = held.copy_generation(&a_seat());
        let old_key = key(500, 0, Some(&occupant), 4_096, 2_048);
        assert!(
            held.cache_settled_delta(&old_key, generation, Some(Arc::clone(&frames))),
            "precondition: the entry is cached",
        );
        assert!(
            matches!(held.cached_settled_delta(&old_key), SettledDeltaLookup::Frame(_)),
            "precondition: the old epoch's entry hits",
        );
        // A same-session-id reseed moves the epoch and generation and clears
        // the seat's entries.
        held.apply(&a_connect(Vec::new(), 0), None);
        assert_eq!(held.stream_epoch(&a_seat()), 1, "the seal opened the next stream epoch");
        assert!(
            matches!(held.cached_settled_delta(&old_key), SettledDeltaLookup::Miss),
            "a reseed clears the seat's cached deltas",
        );
        assert!(
            !held.cache_settled_delta(&old_key, generation, Some(Arc::clone(&frames))),
            "an old-generation write racing the clear is refused",
        );
        let new_generation = held.copy_generation(&a_seat());
        let new_key = key(500, 1, Some(&occupant), 4_096, 2_048);
        let fresh: Arc<str> = Arc::from("{\"kind\":\"settled_turns\",\"fresh\":true}");
        let fresh_frames = Arc::new(SettledFrames::new(Arc::clone(&fresh)));
        assert!(
            held.cache_settled_delta(&new_key, new_generation, Some(Arc::clone(&fresh_frames))),
            "the new epoch's same seq takes its own entry",
        );
        assert!(
            matches!(
                held.cached_settled_delta(&new_key),
                SettledDeltaLookup::Frame(cached) if cached.text() == fresh
            ),
            "and serves its own rows rather than the old epoch's",
        );
        assert!(
            matches!(held.cached_settled_delta(&old_key), SettledDeltaLookup::Miss),
            "while the old epoch's key still misses",
        );
    }

    /// **A delta built under one budget or cap is not served under another**:
    /// the cache key carries both, so a connection under reloaded settings
    /// builds its own frame instead of receiving one over or under its caps.
    #[test]
    fn a_cached_delta_under_one_budget_is_not_served_under_another() {
        let held = Conversations::new();
        let occupant = SessionId::from("5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45");
        let text: Arc<str> = Arc::from("{\"kind\":\"settled_turns\"}");
        let key = SettledDeltaKey::new(&a_seat(), 4, 0, Some(&occupant), 1_024, 512);
        let generation = held.copy_generation(&a_seat());
        let frames = Arc::new(SettledFrames::new(Arc::clone(&text)));
        assert!(
            held.cache_settled_delta(&key, generation, Some(Arc::clone(&frames))),
            "precondition: the entry is cached",
        );
        let other_budget = SettledDeltaKey::new(&a_seat(), 4, 0, Some(&occupant), 2_048, 512);
        assert!(
            matches!(held.cached_settled_delta(&other_budget), SettledDeltaLookup::Miss),
            "the entry built under 1 KB does not answer a 2 KB reader",
        );
        let other_cap = SettledDeltaKey::new(&a_seat(), 4, 0, Some(&occupant), 1_024, 1_024);
        assert!(
            matches!(held.cached_settled_delta(&other_cap), SettledDeltaLookup::Miss),
            "nor one built under a different record cap",
        );
        assert!(
            matches!(held.begin_settled_delta(&other_budget), SettledDeltaClaim::Owner(_)),
            "the different-budget reader claims its own build rather than reusing the old frame",
        );
        assert!(
            matches!(held.cached_settled_delta(&key), SettledDeltaLookup::Frame(_)),
            "while the original reader still hits its own entry",
        );
    }

    /// **Single flight: one build per key.** A second caller asking for a key
    /// that is already cached hits it; one asking while a build is claimed
    /// waits for that build instead of claiming another.
    #[test]
    fn a_settled_delta_claim_is_single_flight_and_cleaned_up() {
        let held = Conversations::new();
        let occupant = SessionId::from("5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45");
        let key = SettledDeltaKey::new(&a_seat(), 9, 0, Some(&occupant), 1_024, 512);
        let SettledDeltaClaim::Owner(owner) = held.begin_settled_delta(&key) else {
            panic!("the first caller owns the build");
        };
        assert_eq!(held.settled_flights(), 1, "the build is in flight");
        match held.begin_settled_delta(&key) {
            SettledDeltaClaim::Wait(_) => {}
            _ => panic!("a second caller waits for the in-flight build"),
        }
        drop(owner);
        assert_eq!(held.settled_flights(), 0, "dropping the owner releases the flight");
        assert!(
            matches!(held.begin_settled_delta(&key), SettledDeltaClaim::Owner(_)),
            "with the flight released a later caller claims the build again",
        );
    }

    /// **A stale-era drop leaves the current epoch's cached delta alone**:
    /// another connection may have just cached a valid frame for it.
    #[test]
    fn dropping_stale_deltas_keeps_the_current_epochs_entry() {
        let held = Conversations::new();
        held.insert(&a_seat(), Conversation::new(vec![a_frame("seed")], 0, 0));
        held.apply_at(&a_connect(Vec::new(), 0), None, Some(1));
        let generation = held.copy_generation(&a_seat());
        let key = SettledDeltaKey::new(&a_seat(), 4, 1, None, 4_096, 2_048);
        let frames = Arc::new(SettledFrames::new(Arc::from("{\"kind\":\"settled_turns\"}")));
        assert!(held.cache_settled_delta(&key, generation, Some(Arc::clone(&frames))));
        let stale = SettledDeltaKey::new(&a_seat(), 3, 0, None, 4_096, 2_048);
        {
            let mut cache =
                held.settled_deltas.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.entries.push_back(SettledDeltaEntry {
                key: stale.clone(),
                generation,
                frames: Some(Arc::clone(&frames)),
            });
        }
        held.drop_stale_settled_deltas(&a_seat());
        assert!(
            matches!(held.cached_settled_delta(&key), SettledDeltaLookup::Frame(_)),
            "the current epoch's entry survives the stale drop",
        );
        let cache = held.settled_deltas.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            cache.entries.iter().all(|entry| entry.key != stale),
            "the old epoch's entry was dropped",
        );
    }

    /// **A replayed evicted turn-end seq does not move the newest spans.**
    /// Accepted, an older seq would pop the newest mark out of the bounded
    /// deque and leave a gap in the spans later signatures read.
    #[test]
    fn a_replayed_evicted_turn_end_leaves_the_newest_spans_untouched() {
        let mut conversation = Conversation::new(vec![a_frame("seed")], 0, 0);
        for seq in 1..=10u64 {
            conversation.append(a_frame(&format!("row {seq}")));
            conversation.note_turn_end(seq * 2);
        }
        let newest = conversation.turn_end_span(20);
        let previous = conversation.turn_end_span(18);
        assert!(newest.is_some() && previous.is_some(), "precondition: the newest spans stand");
        // Seq 2's mark was evicted (TURN_END_MARKS keep only the newest 8);
        // replaying it must neither re-add it nor pop another mark.
        conversation.note_turn_end(2);
        assert_eq!(conversation.turn_end_span(2), None, "the evicted replay was rejected");
        assert_eq!(conversation.turn_end_span(20), newest, "the newest span is untouched");
        assert_eq!(conversation.turn_end_span(18), previous, "and so is the one before it");
        conversation.note_turn_end(22);
        assert_eq!(
            conversation.turn_end_span(22),
            Some((conversation.messages().len(), conversation.messages().len())),
            "the next span starts where the newest recorded end sat, not where the replay would",
        );
    }

    /// **`sealed_for` demands an occupant on both sides.** A copy can prove
    /// its epoch's seal landed only when it and the header name the same
    /// occupant; an occupant-less copy and a header naming nobody both fail.
    #[test]
    fn sealed_for_demands_an_occupant_on_both_sides() {
        let a = SessionId::from("1f2e3d4c-5b6a-4978-8801-1234567890ab");
        let b = SessionId::from("2a3b4c5d-6e7f-4809-9a1b-234567890abc");
        let mut seeded = Conversation::empty();
        seeded.set_occupant(Some(a.clone()));
        let named = Held::new(seeded);
        assert!(named.sealed_for(Some(&a)), "the same occupant on both sides proves the seal");
        assert!(!named.sealed_for(Some(&b)), "another header occupant cannot");
        assert!(!named.sealed_for(None), "a header naming nobody cannot");
        let bare = Held::new(Conversation::empty());
        assert!(!bare.sealed_for(Some(&a)), "an occupant-less copy cannot prove its seal");
    }

    /// **A reseed moves the lock-free occupant mirror with its conversation**:
    /// the mirror is what a reader deciding "is this copy the seat's?" reads
    /// without the fold lock, so a resume that swapped the occupant must not
    /// leave the previous run answering as the seat's.
    #[test]
    fn a_reseed_moves_the_lock_free_occupant_mirror() {
        let previous = SessionId::from("1f2e3d4c-5b6a-4978-8801-1234567890ab");
        let next = SessionId::from("5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45");
        let held = Conversations::new();
        let mut seeded = Conversation::empty();
        seeded.set_occupant(Some(previous.clone()));
        held.insert(&a_seat(), seeded);
        let conversation = held.get(&a_seat()).expect("the seat is held");
        assert!(conversation.holds_occupant(Some(&previous)), "precondition: the old run's copy");

        held.apply(&a_connect(Vec::new(), 0), None);

        let conversation = held.get(&a_seat()).expect("the seat is still held");
        assert!(
            conversation.holds_occupant(Some(&next)),
            "the mirror follows the occupant a reseed installed",
        );
        assert!(
            !conversation.holds_occupant(Some(&previous)),
            "and the previous run no longer reads as the seat's",
        );
    }

    /// **The occupant check never waits on the fold**: a copy mid-fold still
    /// answers whether it is the seat's, without the condvar the fold holds -
    /// the worker starvation this cut removed from the loop.
    #[tokio::test]
    async fn the_occupant_check_does_not_wait_for_a_running_fold() {
        let occupant = SessionId::from("5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45");
        let mut seeded = Conversation::new(vec![a_frame("kept")], 0, 0);
        seeded.set_occupant(Some(occupant.clone()));
        let held = Arc::new(Held::new(seeded));
        let folding = Folding::begin(&held).expect("a fold is due");
        let probe = Arc::clone(&held);
        let wanted = occupant.clone();
        // **A worker, not the test's own thread**: if the check took the fold
        // lock it would park here, and the timeout is what fails the test.
        let checked = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::task::spawn_blocking(move || probe.holds_occupant(Some(&wanted))),
        )
        .await
        .expect("the check did not wait on the fold")
        .expect("the check thread finished");
        assert!(checked, "a mid-fold check still answers for its occupant");
        drop(folding);
    }

    fn a_model() -> forge_primitives::runtime::CurrentModel {
        forge_primitives::runtime::CurrentModel {
            requested_id: None,
            resolved_id: "claude-opus-5".to_owned(),
            display_name_short: "Opus".to_owned(),
            display_name_long: "Opus 5".to_owned(),
            catalog_id: None,
            supports_effort: false,
            supported_effort_levels: Vec::new(),
            supports_auto_mode: None,
            supports_adaptive_thinking: None,
            is_authoritative: false,
        }
    }

    /// An assistant frame calling `tool`, optionally one a sub-agent made.
    fn a_frame(text: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": text},
            "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
        }))
        .expect("a user frame")
    }

    fn said(message: &Message) -> String {
        let Message::User { message, .. } = message else {
            return String::new();
        };
        message
            .content
            .iter()
            .find_map(|block| match block {
                ContentBlock::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// `turns` turns of three frames each: the row that opens one, a call the
    /// turn made, and the result answering it.
    ///
    /// **Three rather than one, so a drop lands mid-turn.** A cap that cut
    /// its window at a turn boundary whatever it did would be a cap this
    /// fixture could not tell from one that cut wherever it liked.
    fn a_long_history(turns: usize) -> Vec<Message> {
        let mut messages = Vec::with_capacity(turns * 3);
        for at in 0..turns {
            messages.push(a_frame(&format!("turn {at}")));
            messages.push(
                serde_json::from_value(serde_json::json!({
                    "type": "assistant",
                    "uuid": format!("a{at}"),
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
                    "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
                }))
                .expect("an assistant frame"),
            );
            messages.push(
                serde_json::from_value(serde_json::json!({
                    "type": "user",
                    "uuid": format!("u{at}"),
                    "message": {
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": format!("tu{at}"),
                            "content": "ok",
                        }],
                    },
                    "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
                }))
                .expect("a user frame"),
            );
        }
        messages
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

    /// The newest page of a held conversation, as a client reads one.
    fn newest_page(held: &Held, turns: u32) -> crate::transport::wire::Page {
        held.read(|held| {
            crate::transport::wire::page(
                held.messages(),
                held.rendered(),
                held.dropped(),
                held.dropped_thinking(),
                None,
                turns,
            )
        })
    }

    /// The newest page with the cut's thinking debt folded into it, which is
    /// the shape the transport serves.
    fn page_with_debt(held: &Held, turns: u32) -> crate::transport::wire::Page {
        held.read(|held| {
            crate::transport::wire::page_within(
                held.messages(),
                held.rendered(),
                held.dropped(),
                held.dropped_thinking(),
                None,
                turns,
                usize::MAX,
                "test",
                None,
            )
        })
    }

    /// One thinking-token counter, with a cumulative absolute that is not its
    /// delta - so summing the wrong field fails.
    fn a_counter(at: usize, delta: i64) -> Message {
        let absolute = at.saturating_add(1) * usize::try_from(delta).expect("a positive delta");
        serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "thinking_tokens",
            "estimated_tokens": absolute,
            "estimated_tokens_delta": delta,
            "uuid": format!("t-{at}"),
            "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
        }))
        .expect("a counter frame")
    }

    /// The frame a compaction leaves, which the scan reads as a boundary.
    fn a_compact_boundary() -> Message {
        Message::CompactBoundary {
            trigger: "auto".to_owned(),
            pre_tokens: 100_000,
            post_tokens: Some(21_000),
            uuid: "b1c2d3e4-0000-4000-8000-000000000001".to_owned(),
            session_id: "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45".to_owned(),
            metadata_extras: serde_json::Map::new(),
            extras: serde_json::Map::new(),
        }
    }

    /// The frame an error leaves, which ends a turn as a `Result` does.
    fn a_error_frame() -> Message {
        Message::Error { error: "the turn failed".to_owned(), extras: serde_json::Map::new() }
    }

    /// One turn with `counters` thinking-token frames after its opening row.
    fn a_thought_heavy_turn(counters: usize) -> Vec<Message> {
        let mut messages = vec![a_frame("a thought-heavy turn")];
        for at in 0..counters {
            messages.push(a_counter(at, 1));
        }
        messages
    }

    /// The sum of the counter deltas a page serves.
    fn served_thinking(page: &crate::transport::wire::Page) -> f64 {
        page.turns
            .iter()
            .flat_map(|turn| turn.messages.iter())
            .filter_map(|frame| {
                if frame["type"] == "system" && frame["subtype"] == "thinking_tokens" {
                    frame["estimated_tokens_delta"].as_f64()
                } else {
                    None
                }
            })
            .sum()
    }

    /// **A cut inside a running turn leaves a debt the page pays.** The window
    /// caps at 4,000 frames plus 1,000 slack, and a thinking storm is exactly
    /// the turn that outgrows it: the cut takes the turn's leading counters,
    /// and the page must carry their growth back on the first counter it has.
    #[test]
    fn a_thought_heavy_turn_serves_its_whole_sum_after_the_window_sheds_its_head() {
        let counters = 5_100;
        let held = Held::new(Conversation::new(a_thought_heavy_turn(counters), 0, 0));

        let dropped = held.read(Conversation::dropped_thinking);
        assert!(dropped > 0.0, "the cut took the turn's leading counters");

        let page = page_with_debt(&held, u32::MAX);
        assert_eq!(
            served_thinking(&page),
            5_100.0,
            "the page carries the whole turn, not only the counters that survived",
        );
    }

    /// **A settled turn still draws its report, so its debt survives the
    /// result.** Only a frame that opens the next turn clears it, and the rule
    /// names no turn end at all - `Result` and `Error` are treated alike.
    #[test]
    fn the_dropped_thinking_survives_a_result_and_clears_on_the_next_turn() {
        let mut conversation = Conversation::empty();
        conversation.append(a_frame("a thought-heavy turn"));
        for at in 0..5_100 {
            conversation.append(a_counter(at, 1));
        }
        let carried = conversation.dropped_thinking();
        assert!(carried > 0.0, "the drop carries a debt");

        conversation.append(a_result_frame());
        assert_eq!(
            conversation.dropped_thinking(),
            carried,
            "a settled turn is still the newest turn a page serves",
        );

        conversation.append(a_error_frame());
        assert_eq!(conversation.dropped_thinking(), carried, "an error ends a turn the same way");

        conversation.append(a_frame("the next turn"));
        assert_eq!(
            conversation.dropped_thinking(),
            0.0,
            "a frame that opens a turn starts with nothing carried",
        );
    }

    /// **A turn that fits is served exactly as it was.** No cut means no debt,
    /// and the page's frames are the input's own bytes.
    #[test]
    fn a_turn_that_fits_is_served_unchanged() {
        let mut conversation = Conversation::empty();
        conversation.append(a_frame("a small turn"));
        for at in 0..10 {
            conversation.append(a_counter(at, 2));
        }
        assert_eq!(conversation.dropped_thinking(), 0.0, "no cut, no debt");

        let expected: Vec<serde_json::Value> = conversation
            .messages()
            .iter()
            .map(|message| serde_json::to_value(message).expect("a frame encodes"))
            .collect();
        let held = Held::new(conversation);
        let page = page_with_debt(&held, u32::MAX);
        assert_eq!(served_thinking(&page), 20.0, "the page is the turn's own sum");
        assert_eq!(
            page.turns[0].messages, expected,
            "a fitting turn's frames are its input, byte for byte",
        );
    }

    /// **A second drop in one turn adds to the debt; it does not replace it.**
    /// The live path drops a thousand frames at a time once the window passes
    /// its slack, and the counters it sheds accumulate until a turn opens.
    #[test]
    fn a_second_live_drop_accumulates_the_debt() {
        let counters = 6_100;
        let mut conversation = Conversation::empty();
        conversation.append(a_frame("a thought-heavy turn"));
        for at in 0..counters {
            conversation.append(a_counter(at, 1));
        }
        assert_eq!(conversation.dropped_thinking(), 2_000.0, "two drops of a thousand counters");

        let held = Held::new(conversation);
        let page = page_with_debt(&held, u32::MAX);
        assert_eq!(served_thinking(&page), 6_100.0, "the page carries the whole turn");
    }

    /// **A settled seed keeps the debt its own cut produced.** The newest turn
    /// is settled, and its report still draws the figure.
    #[test]
    fn a_settled_seed_keeps_its_cut_debt() {
        let counters = 5_100;
        let mut history = a_thought_heavy_turn(counters);
        history.push(a_result_frame());
        let held = Held::new(Conversation::new(history, 0, 0));

        assert!(held.read(Conversation::dropped_thinking) > 0.0, "the seed's cut carries a debt");
        let page = page_with_debt(&held, u32::MAX);
        assert_eq!(served_thinking(&page), 5_100.0, "the settled page carries the whole turn");
    }

    /// **A seed primes the scan, and an append after it continues from that
    /// state.** A compaction boundary in the seeded history is what makes the
    /// continuation that follows open no turn; a fresh scan would open one and
    /// clear the debt.
    #[test]
    fn a_seed_primes_the_scan_for_the_frames_after_it() {
        let mut history = a_thought_heavy_turn(5_100);
        history.push(a_compact_boundary());
        let mut conversation = Conversation::new(history, 0, 0);
        let carried = conversation.dropped_thinking();
        assert!(carried > 0.0, "precondition: the seed's cut carries a debt");

        conversation.append(a_frame(
            "This session is being continued from a previous conversation that ran out of context.",
        ));
        assert_eq!(
            conversation.dropped_thinking(),
            carried,
            "the continuation is not an opening, so the debt stays",
        );
    }

    fn a_connect(history: Vec<Message>, compaction_count: u32) -> SessionUpdate {
        SessionUpdate::Connected {
            key: a_seat(),
            session_id: SessionId::new("5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45"),
            cwd: "/tmp".to_owned(),
            current_model: a_model(),
            available_models: Vec::new(),
            mode: None,
            history,
            dropped: 0,
            compaction_count,
        }
    }

    /// **The property the whole seed rests on: a seal is a reseed, not an
    /// append.** If it appended instead of replacing, a seat would carry its
    /// history in front of the frames it already had.
    #[test]
    fn a_connect_replaces_what_the_seat_held() {
        let history = vec![a_frame("first"), a_frame("second")];

        let held = Conversations::new();
        held.insert(&a_seat(), Conversation::new(vec![a_frame("stale")], 0, 0));
        held.apply(&a_connect(history, 0), None);

        let read: Vec<String> = {
            let conversation = held.get(&a_seat()).expect("the seat is held");
            let conversation = conversation.lock();
            conversation.messages().iter().map(said).collect()
        };
        assert_eq!(
            read,
            vec!["first".to_owned(), "second".to_owned()],
            "a connect replaces what the seat held",
        );
    }

    /// A frame the model produced, which is what opens a turn's liveness.
    fn a_working_frame() -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "assistant",
            "uuid": "a-working",
            "message": {
                "id": "msg_working",
                "role": "assistant",
                "model": "claude-opus-5",
                "content": [{ "type": "text", "text": "working" }],
            },
            "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
        }))
        .expect("an assistant frame")
    }

    /// The frame that ends a turn, per the delivered ladder.
    fn a_result_frame() -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "result",
            "subtype": "success",
            "uuid": "r-1",
            "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
            "is_error": false,
            "num_turns": 1,
            "duration_ms": 12,
            "duration_api_ms": 9,
        }))
        .expect("a result frame")
    }

    /// An assistant frame calling `id`, which is both a call and the frame
    /// that opens a turn's liveness.
    fn a_call_frame(id: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "assistant",
            "uuid": format!("a-{id}"),
            "message": {
                "id": "msg_call",
                "role": "assistant",
                "model": "claude-opus-5",
                "content": [{
                    "type": "tool_use",
                    "id": id,
                    "name": "mcp__forge__agents__despawn",
                    "input": { "label": "probe" },
                }],
            },
            "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
        }))
        .expect("an assistant frame")
    }

    /// The chase's board notice, as the CLI presses it into a running turn:
    /// a text row under the id forge minted for the dispatch.
    fn a_forge_row(uuid: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "user",
            "uuid": uuid,
            "message": {
                "role": "user",
                "content": [{
                    "type": "text",
                    "text": "task board: \"probe holds no row\" has no live owner",
                }],
            },
            "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
        }))
        .expect("a user frame")
    }

    /// **The hop that carries the seat's flag into the fold is pinned.**
    ///
    /// The fold's own tests hand `render` the flag directly, so nothing there
    /// would notice a caller passing `false` - and #2379's fix would revert
    /// quietly with a full green suite. This folds THROUGH `Held` with a live
    /// seat and the mid-call shape, asserting the one boundary the hop exists
    /// to protect.
    #[test]
    fn a_live_seats_mid_call_notice_folds_into_one_turn_through_held() {
        let held = Held::new(Conversation::new(
            vec![
                a_frame("despawn the probe"),
                a_call_frame("call_1"),
                a_forge_row("forge_nudge_1_deadbeef"),
            ],
            0,
            0,
        ));

        let turns = held.read(|held| held.rendered().turns.len());
        assert_eq!(turns, 1, "the notice stays in the turn the seat's ladder reports live");
    }

    /// **The seat's turn state travels to the fold, folded off its frames.**
    ///
    /// The frame that would say a turn is running (`session_state_changed`)
    /// is never sent, so the fold cannot read liveness off its own list: the
    /// transport derives the delivered ladder - the model's own frames open a
    /// turn, its `Result` (or the error it gives up with) closes it - and the
    /// fold reads that as "the open turn is live", which is what keeps a
    /// mid-call delivery from being cut off from a result that has not
    /// streamed yet (#2379). A seed materialised mid-turn starts live for the
    /// same reason.
    #[test]
    fn the_seats_live_turn_travels_to_the_fold() {
        let held = Conversations::new();
        held.insert(&a_seat(), Conversation::empty());
        assert!(!held.live_of(&a_seat()), "nothing is open on an empty seat");

        held.apply(
            &SessionUpdate::ChatAppended { key: a_seat(), msg: a_working_frame(), source: None },
            None,
        );
        assert!(held.live_of(&a_seat()), "the model's own frame opens a turn");

        held.apply(
            &SessionUpdate::ChatAppended { key: a_seat(), msg: a_result_frame(), source: None },
            None,
        );
        assert!(!held.live_of(&a_seat()), "and the turn's report closes it");

        held.apply(&a_connect(vec![a_frame("mid-turn"), a_working_frame()], 0), None);
        assert!(held.live_of(&a_seat()), "a seed materialised mid-turn reads live");
    }

    /// A frame the session emits after the seed joins the conversation, which
    /// is what the held copy is for.
    #[test]
    fn a_frame_after_a_seed_joins_the_conversation() {
        let held = Conversations::new();
        held.insert(&a_seat(), Conversation::empty());
        held.apply(&a_connect(vec![a_frame("from the replay")], 0), None);

        held.apply(
            &SessionUpdate::ChatAppended { key: a_seat(), msg: a_frame("after"), source: None },
            None,
        );

        let conversation = held.get(&a_seat()).expect("the seat is held");
        let conversation = conversation.lock();
        let said: Vec<String> = conversation.messages().iter().map(said).collect();
        assert_eq!(said, vec!["from the replay".to_owned(), "after".to_owned()]);
    }

    /// A compaction the session reports MOVES the seat's count, which is what
    /// the header reads.
    ///
    /// **The boundary arrives as a frame rather than in a seed**, so a record
    /// that took only the count its last connect carried would report the
    /// number from before every compaction since.
    #[test]
    fn a_compact_boundary_frame_moves_the_seats_count() {
        let held = Conversations::new();
        held.insert(&a_seat(), Conversation::empty());
        held.apply(&a_connect(vec![a_frame("before the compaction")], 0), None);

        held.apply(
            &SessionUpdate::ChatAppended {
                key: a_seat(),
                msg: Message::CompactBoundary {
                    trigger: "auto".to_owned(),
                    pre_tokens: 100_000,
                    post_tokens: Some(21_000),
                    uuid: "b1c2d3e4-0000-4000-8000-000000000001".to_owned(),
                    session_id: "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45".to_owned(),
                    metadata_extras: serde_json::Map::new(),
                    extras: serde_json::Map::new(),
                },
                source: None,
            },
            None,
        );

        let conversation = held.get(&a_seat()).expect("the seat is held");
        let conversation = conversation.lock();
        assert_eq!(
            conversation.compaction_count(),
            1,
            "the count follows the frames the session emits, not only the seed",
        );
    }

    /// A seed carries the count it brings, on both routes in.
    ///
    /// **The frame test above pins the half that moves; this is the half that
    /// arrives WITH a history**, and forcing it to zero at either constructor
    /// would report "no compactions" on a resumed seat with nothing failing.
    #[test]
    fn a_seed_carries_the_count_it_brings() {
        let fresh = Conversations::new();
        fresh.apply(&a_connect(vec![a_frame("resumed")], 3), None);
        let conversation = fresh.get(&a_seat()).expect("the seat is held");
        assert_eq!(conversation.lock().compaction_count(), 3, "a connect's count is kept");

        let reseeded = Conversations::new();
        reseeded.insert(&a_seat(), Conversation::new(vec![a_frame("stale")], 0, 0));
        reseeded.apply(&a_connect(vec![a_frame("replayed")], 2), None);
        let conversation = reseeded.get(&a_seat()).expect("the seat is held");
        assert_eq!(
            conversation.lock().compaction_count(),
            2,
            "and a reseed replaces it rather than zeroing it",
        );
    }

    /// A connect holds the seat's conversation whether or not anyone is
    /// watching it, because nothing can rebuild one that was let go: the
    /// conversation has no read behind it, so a seat dropped is a seat whose
    /// next ask has no answer.
    #[test]
    fn a_connect_holds_the_seat_without_anyone_watching() {
        let held = Conversations::new();

        held.apply(&a_connect(vec![a_frame("running, unwatched")], 0), None);

        assert_eq!(held.len(), 1, "the seat is held from its connect");
        let conversation = held.get(&a_seat()).expect("the seat is held");
        let conversation = conversation.lock();
        assert_eq!(conversation.messages().len(), 1, "carrying the history the connect brought");
    }

    /// The dispatch rule and its flag moved to `forge-workspace` with the push
    /// that announces the raise: the rule's own test lives beside it there
    /// (`a_dispatch_is_an_assistant_frame_calling_task_or_agent`), and this
    /// crate answers the flag through the view surface rather than computing
    /// it.
    /// A reseed leaves the boundaries consistent with the messages they
    /// describe, so a page over a just-reseeded seat cannot slice past the end
    /// of the list it is reading.
    ///
    /// **`messages` and `spans` are one value in two fields**, and a reader
    /// sees both or neither: the spans name a prefix of the messages, and a
    /// list that shrank under boundaries that did not is how a page walks off
    /// the end of an empty one.
    #[test]
    fn a_reseed_leaves_the_boundaries_describing_the_messages() {
        let held = Conversations::new();
        held.insert(&a_seat(), Conversation::new(vec![a_frame("one"), a_frame("two")], 0, 0));
        let conversation = held.get(&a_seat()).expect("the seat is held");
        conversation.fold();
        assert_eq!(conversation.lock().rendered().turns.len(), 2, "precondition: two turns folded");

        held.apply(&a_connect(Vec::new(), 0), None);

        let conversation = held.get(&a_seat()).expect("the seat is held");
        let held = conversation.lock();
        assert!(held.messages().is_empty(), "the reseed replaced the messages");
        assert!(
            held.rendered().turns.is_empty(),
            "and the boundaries went with them, rather than describing a list that is gone",
        );
    }

    /// A fold that does not reach its end gives the messages back, and is
    /// folded again by the next read.
    ///
    /// **The guard's whole job, and the failure it prevents is a wedge rather
    /// than a bad page**: the messages are out of the seat while the render
    /// runs, so a panic that unwound past them would drop the conversation,
    /// leave `folding` set, and never wake the readers - parking every page
    /// request on the seat, and through `apply` the socket's single stream
    /// folder, for the process's life.
    ///
    /// **And the boundaries a guard installs describe nothing**, so the seat
    /// has to stay due a fold: a read that took it as folded would cut its
    /// page on no turns and hand the whole conversation back as one - the
    /// unbounded response this change exists to bound.
    #[test]
    fn a_fold_that_does_not_finish_gives_the_messages_back() {
        let conversation = Conversation::new(vec![a_frame("kept")], 0, 0);

        let held = Held::new(conversation);
        let taken = Folding::begin(&held).expect("a fold is due");
        // Read through the raw mutex rather than `lock`: `lock` WAITS for
        // a fold in progress, which is the state this test is standing in.
        let out = held.conversation.lock().expect("the mutex").messages().len();
        assert_eq!(out, 0, "precondition: the messages are out of the seat");

        // Dropped rather than finished, which is what unwinding does.
        drop(taken);

        {
            let held = held.lock();
            assert!(!held.folding, "the seat is not left waiting for a fold that will never end");
            assert_eq!(held.messages().len(), 1, "and the messages it took are back in it");
        }

        let turns = held.read(|conversation| conversation.rendered().turns.len());
        assert_eq!(turns, 1, "the next read folds them, rather than serving no boundaries");
    }

    /// The failure notice's forged row is part of the conversation the
    /// transport is holding.
    ///
    /// **It is forged per CONNECTION at send time, so it never arrives here as
    /// a `ChatAppended`** - and a held copy that ignored it would lose the row
    /// while its answer stayed, which is a reply to nothing. Nothing observed
    /// this: with the append removed the whole workspace suite stays green.
    #[test]
    fn a_forged_failure_notice_row_joins_the_conversation_it_is_held_for() {
        use forge_workspace::{MessageId, WrappedKind, WrappedPrompt};

        let held = Conversations::new();
        held.insert(&a_seat(), Conversation::new(vec![a_frame("asked")], 0, 0));

        held.apply(
            &SessionUpdate::PeerEnvelopeAppended {
                key: a_seat(),
                uuid: "cap-notice".to_owned(),
                wrapped: WrappedPrompt {
                    id: MessageId("m-1".to_owned()),
                    kind: WrappedKind::DeliveryFailureNotice,
                    sender_name: "companies".to_owned(),
                    sender_org: "Busytools".to_owned(),
                    body: "target session connection lost".to_owned(),
                },
            },
            None,
        );

        let conversation = held.get(&a_seat()).expect("the seat is held");
        let conversation = conversation.lock();
        let said: Vec<String> = conversation.messages().iter().map(said).collect();
        assert_eq!(
            said,
            vec![
                "asked".to_owned(),
                "[Message to agent 'companies' (org 'Busytools') failed to deliver: target \
                 session connection lost]"
                    .to_owned(),
            ],
            "the notice the connection forges is in the conversation a page is built from",
        );
    }

    /// **A notice is a message of the conversation it is about.** It stops
    /// being live-only: a page attaching after the frame reads the line from
    /// the held copy instead of drawing an answer to nothing, and the id it
    /// crosses with is on the row so the two carriers are one item.
    #[test]
    fn a_notice_is_held_as_a_message_with_its_id() {
        let held = Conversations::new();
        held.insert(&a_seat(), Conversation::new(vec![a_frame("asked")], 0, 0));

        held.apply(
            &SessionUpdate::Notice {
                key: a_seat(),
                id: "forge_notice_1".to_owned(),
                severity: forge_workspace::NoticeSeverity::Error,
                text: "the mode was refused".to_owned(),
            },
            Some(7),
        );

        let conversation = held.get(&a_seat()).expect("the seat is held");
        let conversation = conversation.lock();
        let Some(Message::System { subtype, data, .. }) = conversation.messages().last() else {
            panic!("the notice became a message: {:?}", conversation.messages());
        };
        assert_eq!(subtype, "forge_notice", "the shape the page already draws");
        assert_eq!(data["uuid"], serde_json::json!("forge_notice_1"), "under its own id");
        assert_eq!(data["severity"], serde_json::json!("error"));
        assert_eq!(data["text"], serde_json::json!("the mode was refused"));
        // **The id is the row's key on both carriers.** The client names a row
        // by the frame's top-level `uuid`; a system frame's flattened data is
        // where that has to land, or the live line and this held copy draw as
        // two rows.
        let served = serde_json::to_value(conversation.messages().last().expect("the held row"))
            .expect("the held message encodes");
        assert_eq!(
            served["uuid"],
            serde_json::json!("forge_notice_1"),
            "the id is top-level on the served frame: {served}",
        );
        assert_eq!(
            conversation.watermark(),
            7,
            "and the frame's number is covered, though it forged a row",
        );
    }

    /// **A delivery the session task draws at `started` forges nothing here.**
    /// Its row arrives as a `ChatAppended` like any other; a forged copy from
    /// the typed update would put the same words in the conversation twice.
    #[test]
    fn a_delivery_that_draws_at_started_appends_no_forged_row() {
        let held = Conversations::new();
        held.insert(&a_seat(), Conversation::new(vec![a_frame("asked")], 0, 0));

        held.apply(
            &SessionUpdate::GotifyNotificationAppended {
                key: a_seat(),
                notification: forge_workspace::GotifyNotification {
                    app: "ci".to_owned(),
                    title: "the delivery arrived".to_owned(),
                    message: "green".to_owned(),
                    priority: 3,
                },
                uuid: "cap-gotify".to_owned(),
            },
            None,
        );

        let conversation = held.get(&a_seat()).expect("the seat is held");
        let conversation = conversation.lock();
        let said: Vec<String> = conversation.messages().iter().map(said).collect();
        assert_eq!(
            said,
            vec!["asked".to_owned()],
            "the typed update is not a row: the CLI's started frame draws it",
        );
    }

    /// A read after a reseed answers a page over the reseeded conversation, and
    /// never a slice past the end of it.
    ///
    /// **What this pins is the OUTCOME and not the retry that usually brings
    /// it about.** A reseed landing between `read`'s fold and its read is a
    /// race with no deterministic trigger, so the retry cannot be made to fire
    /// on demand; what a test can hold is that the state a reseed leaves is one
    /// a page can be cut on. A raced probe of 300 iterations saw no incoherent
    /// page, and that is evidence rather than proof.
    #[test]
    fn a_read_after_a_reseed_is_a_page_and_not_a_panic() {
        let held = Conversations::new();
        held.insert(&a_seat(), Conversation::new(vec![a_frame("one"), a_frame("two")], 0, 0));

        // A reseed with no fold after it: the boundaries are cleared, so what
        // a reader gets is the whole list as one turn rather than a slice past
        // the end of it.
        held.apply(&a_connect(vec![a_frame("replaced")], 0), None);

        let conversation = held.get(&a_seat()).expect("the seat is held");
        let page = conversation.read(|held| {
            crate::transport::wire::page(
                held.messages(),
                held.rendered(),
                held.dropped(),
                held.dropped_thinking(),
                None,
                5,
            )
        });
        assert_eq!(page.turns.len(), 1, "the reseeded conversation is one turn");
        assert_eq!(
            page.turns[0].messages.len(),
            1,
            "and the page carries what the reseed put there",
        );
    }

    /// A task notice a history carries reaches the conversation in the shape a
    /// view reads an ending from, not as the reader's own words.
    ///
    /// **The read converts these and a seed takes the history raw**, so
    /// without this a resumed seat serves the `<task-notification>` XML as
    /// text, the ending goes unread, and for a notice in the same turn as its
    /// call nothing ends that call at all - the conversion #1364 shipped,
    /// undone by the held copy.
    #[test]
    fn a_task_notice_in_a_seeded_history_is_a_block_and_not_text() {
        let notice = "<task-notification><tool-use-id>tu1</tool-use-id>\
                      <status>completed</status><summary>done</summary></task-notification>";

        // Both routes a history takes in - a connect that materialises the
        // seat and a reseed that replaces one - because each converts it
        // itself, and either could be the one that forgot.
        let fresh = Conversation::new(vec![a_frame(notice)], 0, 0);
        let mut reseeded = Conversation::new(vec![a_frame("stale")], 0, 0);
        reseeded.seed(vec![a_frame(notice)], 0, 0);

        for (conversation, route) in [(&fresh, "a connect"), (&reseeded, "a reseed")] {
            let Message::User { message, .. } = &conversation.messages()[0] else {
                panic!("a user frame is what the history carried ({route})");
            };
            assert!(
                matches!(
                    &message.content[0],
                    ContentBlock::QueuedCommand { command_mode: Some(mode), .. }
                        if mode == "task-notification"
                ),
                "the notice is served as the block a view reads an ending from, not as text \
                 ({route}): {:?}",
                message.content[0],
            );
        }
    }

    /// A frame on a seat nothing has seeded is dropped rather than inventing
    /// a conversation: a seat whose connect this transport never saw has no
    /// copy, and there is nothing to append to.
    #[test]
    fn a_frame_before_a_seat_is_seeded_holds_nothing() {
        let held = Conversations::new();

        held.apply(
            &SessionUpdate::ChatAppended {
                key: a_seat(),
                msg: a_frame("before the seed"),
                source: None,
            },
            None,
        );

        assert_eq!(held.len(), 0, "a frame alone does not materialise a seat");
    }

    /// The cap bounds what a seat holds: appending past its slack drops the
    /// oldest messages and keeps the newest.
    ///
    /// **The drop runs at the slack and keeps the cap**, so the seat carries
    /// a window plus a slack's worth of room for the appends that refill it -
    /// and it runs before the push, which is what keeps the store from
    /// doubling past the slack it was sized for.
    #[test]
    fn an_append_past_the_caps_slack_drops_the_oldest_messages() {
        let mut conversation = Conversation::empty();
        for at in 0..CONVERSATION_CAP + CONVERSATION_SLACK {
            conversation.append(a_frame(&format!("{at}")));
        }
        assert_eq!(
            conversation.messages().len(),
            CONVERSATION_CAP + CONVERSATION_SLACK,
            "precondition: the slack is filled and nothing has been dropped",
        );

        conversation.append(a_frame("one past the slack"));

        assert_eq!(
            conversation.messages().len(),
            CONVERSATION_CAP + 1,
            "the drop keeps the cap, and the frame that triggered it joins them",
        );
        assert_eq!(
            conversation.dropped(),
            CONVERSATION_SLACK,
            "and it counted every message it left behind",
        );
        assert_eq!(
            said(&conversation.messages()[0]),
            format!("{CONVERSATION_SLACK}"),
            "the oldest kept is the one the cap reaches back to",
        );
        assert_eq!(
            said(conversation.messages().last().expect("a newest")),
            "one past the slack",
            "and the newest is the frame that just arrived",
        );
    }

    /// **A seed over the cap keeps the window and reports the cut** - the
    /// store's own shape is the window module's to pin, and this is the seat's
    /// half: what it keeps and what it counts as left behind.
    #[test]
    fn a_conversation_over_the_cap_keeps_the_window_and_reports_the_cut() {
        let one = a_frame("a message");
        let history = vec![one; CONVERSATION_CAP * 4];

        let conversation = Conversation::new(history, 0, 0);

        assert_eq!(conversation.messages().len(), CONVERSATION_CAP, "a seed keeps the cap");
        assert_eq!(conversation.dropped(), CONVERSATION_CAP * 3, "and reports what it left behind");
    }

    /// **The drop does not touch the window.** `SUBSCRIBE_TURNS` is what every
    /// client is handed when it attaches, so the page read over a capped
    /// conversation has to answer exactly what it answers over the same
    /// conversation with nothing dropped - the same turns, whole, and a
    /// cursor naming the same message.
    #[test]
    fn the_drop_leaves_the_newest_page_exactly_as_it_was() {
        let messages = a_long_history(CONVERSATION_CAP + CONVERSATION_SLACK);
        let whole = crate::transcript::render(&messages, false);
        let unbounded = crate::transport::wire::page(
            &messages,
            &whole,
            0,
            0.0,
            None,
            crate::transport::wire::SUBSCRIBE_TURNS,
        );

        let conversation = Conversation::new(messages, 0, 0);
        assert!(conversation.dropped() > 0, "precondition: the seed was over the cap");
        let held = Held::new(conversation);
        let capped = newest_page(&held, crate::transport::wire::SUBSCRIBE_TURNS);

        assert_eq!(
            turn_texts(&capped),
            turn_texts(&unbounded),
            "the newest page is the conversation's, not the window's",
        );
        assert_eq!(
            capped.cursor, unbounded.cursor,
            "and the cursor above it names the same message: a drop renumbers the held list, \
             not the conversation",
        );
    }

    /// **A connect restarts the numbering.** It hands over a history read off
    /// the transcript, which is a row subset rather than this seat's own frame
    /// sequence, so an offset carried over it would be off by however far the
    /// two diverge.
    #[test]
    fn a_connects_history_restarts_the_numbering() {
        let held = Conversations::new();
        held.apply(&a_connect(a_long_history(CONVERSATION_CAP + CONVERSATION_SLACK), 0), None);
        let conversation = held.get(&a_seat()).expect("the seat is held");
        let dropped = conversation.lock().dropped();
        assert!(dropped > 0, "precondition: the connect was over the cap");

        let window = conversation.lock().messages().to_vec();
        held.apply(&a_connect(window, 0), None);
        assert_eq!(
            conversation.lock().dropped(),
            0,
            "a connect's history restarts it, however its window looks",
        );
    }

    /// **A cursor keeps its numbering across a drop the APPENDS ran too.**
    ///
    /// The two tests beside this one seed their drops through a constructor,
    /// where the offset is set once; a seat a frame at a time past its slack
    /// is the ordinary case, and the numbering has to accumulate there -
    /// a drop that overwrote the count instead of adding to it would resolve
    /// the cursor that many messages high and answer a client the newest
    /// window rather than the page it asked for.
    #[test]
    fn a_cursor_keeps_its_numbering_across_an_append_driven_drop() {
        let held = Held::new(Conversation::new(
            a_long_history(CONVERSATION_CAP + CONVERSATION_SLACK),
            0,
            0,
        ));
        let dropped_at_seed = held.lock().dropped();
        assert!(dropped_at_seed > 0, "precondition: the seed was over the cap");

        // The page above the newest one, taken while the seat holds what the
        // seed left it.
        let cursor = newest_page(&held, 2).cursor.expect("a page above the newest one");
        let above_before = held.read(|held| {
            crate::transport::wire::page(
                held.messages(),
                held.rendered(),
                held.dropped(),
                held.dropped_thinking(),
                None,
                4,
            )
        });

        // Frames until the appends spend the slack and a second drop runs.
        // A couple past the slack, because the seed's own drop is measured to
        // the turn it lands on and so can leave the held list a frame or two
        // further under the cap.
        for at in 0..=CONVERSATION_SLACK + 2 {
            held.lock().append(a_frame(&format!("later {at}")));
        }
        assert!(
            held.lock().dropped() > dropped_at_seed,
            "precondition: the appends outgrew the cap's slack and a drop ran",
        );

        let above = held.read(|held| {
            crate::transport::wire::page(
                held.messages(),
                held.rendered(),
                held.dropped(),
                held.dropped_thinking(),
                Some(&cursor),
                2,
            )
        });
        assert_eq!(
            turn_texts(&above),
            turn_texts(&above_before)[..2].to_vec(),
            "the page above a cursor is the page above the turn it named, drop or no drop",
        );
    }

    /// **A cursor outlives the drop it was written before.** It names a
    /// message in the conversation's own numbering, so the page above it is
    /// still the page above it - and a cursor the drop has passed is answered
    /// with the floor, which is what the client holding it can actually read,
    /// rather than with whatever now sits at that index in the held list.
    #[test]
    fn a_cursor_survives_a_drop_and_stops_at_the_floor() {
        let conversation =
            Conversation::new(a_long_history(CONVERSATION_CAP + CONVERSATION_SLACK), 0, 0);
        let held = Held::new(conversation);
        let dropped = held.lock().dropped();
        assert!(dropped > 0, "precondition: the seed was over the cap");

        // The newest page, and the cursor it hands back for the page above it.
        let newest = held.read(|held| {
            crate::transport::wire::page(
                held.messages(),
                held.rendered(),
                held.dropped(),
                held.dropped_thinking(),
                None,
                2,
            )
        });
        let cursor = newest.cursor.expect("there is a page above the newest one");

        let above = held.read(|held| {
            crate::transport::wire::page(
                held.messages(),
                held.rendered(),
                held.dropped(),
                held.dropped_thinking(),
                Some(&cursor),
                2,
            )
        });
        let carried = held.read(|held| {
            crate::transport::wire::page(
                held.messages(),
                held.rendered(),
                held.dropped(),
                held.dropped_thinking(),
                None,
                4,
            )
        });
        assert_eq!(
            turn_texts(&above),
            turn_texts(&carried)[..2].to_vec(),
            "the cursor names the turn it was handed for, and the page above it is that page's \
             own",
        );

        // A client whose oldest turn is below the floor is asking for what is
        // above a conversation this seat no longer holds: the page above it
        // is empty, and its `None` is what stops the walk.
        let floor = held.read(|held| {
            crate::transport::wire::page(
                held.messages(),
                held.rendered(),
                held.dropped(),
                held.dropped_thinking(),
                Some(&dropped.saturating_sub(1).to_string()),
                2,
            )
        });
        assert!(
            floor.turns.is_empty(),
            "a cursor the drop passed is answered with nothing above it: {:?}",
            turn_texts(&floor),
        );
        assert!(
            floor.cursor.is_none(),
            "and with no page above it to ask for: the turn it named is not held any more",
        );
    }

    /// A `ConversationEvictor` that records which seats it was asked to drop,
    /// so a test can see the held copy and the ring go together.
    #[derive(Default)]
    struct RecordingEvictor {
        evicted: Mutex<Vec<SessionSlot>>,
        ring_bytes: Mutex<HashMap<SessionSlot, usize>>,
    }

    impl RecordingEvictor {
        fn evicted(&self) -> Vec<SessionSlot> {
            self.evicted.lock().unwrap_or_else(PoisonError::into_inner).clone()
        }

        fn set_ring_bytes(&self, slot: &SessionSlot, bytes: usize) {
            self.ring_bytes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(slot.clone(), bytes);
        }
    }

    impl ConversationEvictor for RecordingEvictor {
        fn evict_ring(&self, slot: &SessionSlot) {
            self.evicted.lock().unwrap_or_else(PoisonError::into_inner).push(slot.clone());
            self.ring_bytes.lock().unwrap_or_else(PoisonError::into_inner).remove(slot);
        }

        fn total_ring_bytes(&self) -> usize {
            self.ring_bytes.lock().unwrap_or_else(PoisonError::into_inner).values().sum()
        }

        fn ring_bytes(&self, slot: &SessionSlot) -> usize {
            self.ring_bytes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(slot)
                .copied()
                .unwrap_or(0)
        }

        fn epoch_opened_with_rows(&self, _slot: &SessionSlot) -> bool {
            false
        }
    }

    fn a_connect_for(slot: &SessionSlot, history: Vec<Message>) -> SessionUpdate {
        SessionUpdate::Connected {
            key: slot.clone(),
            session_id: SessionId::new("5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45"),
            cwd: "/tmp".to_owned(),
            current_model: a_model(),
            available_models: Vec::new(),
            mode: None,
            history,
            dropped: 0,
            compaction_count: 0,
        }
    }

    fn a_chat_for(slot: &SessionSlot, text: &str) -> SessionUpdate {
        SessionUpdate::ChatAppended { key: slot.clone(), msg: a_frame(text), source: None }
    }

    /// One seat's copy weighs this much, measured rather than assumed.
    fn a_seat_weight() -> usize {
        let history: Vec<Message> = (0..40).map(|i| a_frame(&format!("message {i}"))).collect();
        let weight = Conversation::new(history, 0, 0).bytes();
        assert!(weight > 0, "a seat with forty messages weighs something");
        weight
    }

    /// **The total budget bounds the sum across seats, and the oldest goes
    /// first.** The order is the assertion: whichever comparator a walk uses,
    /// a fourth seat over a three-seat budget must take the oldest and leave
    /// the middle.
    #[test]
    fn the_total_budget_evicts_the_least_recently_touched_seat() {
        let history =
            || -> Vec<Message> { (0..40).map(|i| a_frame(&format!("message {i}"))).collect() };
        let seat = |project: &str| SessionSlot::orchestrator("TestOrg", project);
        let weight = a_seat_weight();
        let budget = weight * 3 + weight / 2;

        let seat_a = seat("proj-a");
        let seat_b = seat("proj-b");
        let seat_c = seat("proj-c");
        let seat_d = seat("proj-d");
        let conversations = Conversations::with_budget(budget, None);
        conversations.apply(&a_connect_for(&seat_a, history()), None);
        conversations.apply(&a_connect_for(&seat_b, history()), None);
        conversations.apply(&a_connect_for(&seat_c, history()), None);
        assert_eq!(conversations.len(), 3, "three copies fit the budget");
        conversations.apply(&a_connect_for(&seat_d, history()), None);
        assert_eq!(conversations.len(), 3, "the fourth evicts exactly one");
        assert!(conversations.get(&seat_a).is_none(), "the oldest seat is the one that goes");
        assert!(conversations.get(&seat_b).is_some(), "the middle seat survives");
        assert!(conversations.get(&seat_c).is_some(), "and the newest of the first three");
        assert!(conversations.get(&seat_d).is_some(), "the seat being served survives");
        assert!(
            conversations.total_retained_bytes() <= budget,
            "the total lands under the budget: {} <= {budget}",
            conversations.total_retained_bytes(),
        );
    }

    /// **A discarded copy's bytes leave the held total, and its dispatch
    /// store goes with it.** Dropping a seat's copy after a fold panic must
    /// subtract what it weighed, or the total drifts above the budget and
    /// evicts healthy seats to pay for a copy that no longer exists.
    #[test]
    fn discard_under_fill_subtracts_the_discarded_copys_bytes() {
        let conversations = Conversations::with_budget(usize::MAX, None);
        let seat = a_seat();
        let copy = Conversation::new(vec![a_frame("held")], 0, 0);
        let bytes = copy.bytes();
        assert!(bytes > 0, "the copy weighs something");
        let held = conversations.insert(&seat, copy);
        assert_eq!(conversations.total_retained_bytes(), held.bytes());
        conversations.dispatch_append(
            &seat,
            "dispatch-a",
            &a_parented_frame("dispatch-a", "a-1", "child"),
        );
        assert!(
            conversations.dispatch_snapshot(&seat, "dispatch-a").is_some(),
            "precondition: the seat holds a dispatch store",
        );
        assert!(
            conversations.total_retained_bytes() > held.bytes(),
            "the store is charged into the held total",
        );
        let fill = conversations.fill_lock(&seat);
        let _filling = fill.lock().unwrap_or_else(PoisonError::into_inner);
        conversations.discard_under_fill(&seat);
        assert!(conversations.get(&seat).is_none(), "the copy is dropped");
        assert!(
            conversations.dispatch_snapshot(&seat, "dispatch-a").is_none(),
            "and its dispatch store is cleared with it",
        );
        assert_eq!(conversations.total_retained_bytes(), 0, "the bytes leave the held total");
    }

    /// **A poisoned fill lock does not make a seat unevictable.** The fill
    /// lock is poisoned only when its previous holder panicked, which leaves
    /// the mutex free: treating poison as busy would skip the seat on every
    /// budget pass and keep its copy for the process's life.
    #[test]
    fn a_poisoned_fill_lock_still_evicts_the_seat() {
        let history =
            || -> Vec<Message> { (0..40).map(|i| a_frame(&format!("message {i}"))).collect() };
        let weight = Conversation::new(history(), 0, 0).bytes();
        let conversations = Conversations::with_budget(weight, None);
        let seat_a = SessionSlot::orchestrator("TestOrg", "proj-a");
        let seat_b = SessionSlot::orchestrator("TestOrg", "proj-b");
        conversations.apply(&a_connect_for(&seat_a, history()), None);
        let fill = conversations.fill_lock(&seat_a);
        let poisoner = std::thread::spawn(move || {
            let _guard = fill.lock().unwrap_or_else(PoisonError::into_inner);
            panic!("poison the seat's fill lock");
        });
        assert!(poisoner.join().is_err(), "precondition: the fill lock is poisoned");

        conversations.apply(&a_connect_for(&seat_b, history()), None);
        assert!(
            conversations.get(&seat_a).is_none(),
            "the poisoned-lock seat is evicted rather than skipped",
        );
        assert!(conversations.get(&seat_b).is_some(), "and the seat being served survives");
        assert!(
            conversations.total_retained_bytes() <= conversations.budget_bytes(),
            "the budget is met",
        );
    }

    /// **The per-message charge is what carries a seat over a budget its wire
    /// would fit.** The scratch measurement's lowered-budget eviction in
    /// miniature: at a budget the two seats' raw wire bytes exactly fill, the
    /// charged copies do not, and the older seat goes. A wire-only count would
    /// have kept both, which is the undercount this denomination removes.
    #[test]
    fn the_per_message_charge_evicts_a_seat_whose_wire_fits_the_budget() {
        let history =
            || -> Vec<Message> { vec![a_frame(&"x".repeat(8_000)), a_frame("a second row")] };
        let raw = |messages: &[Message]| -> usize {
            messages
                .iter()
                .map(|message| serde_json::to_vec(message).expect("a frame encodes").len())
                .sum()
        };

        let first = history();
        let second = history();
        let raw_total = raw(&first) + raw(&second);
        let charged_one = Conversation::new(first.clone(), 0, 0).bytes();
        let charged_total = charged_one + Conversation::new(second.clone(), 0, 0).bytes();
        let budget = raw_total;
        assert!(charged_one < budget, "precondition: one charged copy fits the wire-sized budget");
        assert!(
            charged_total > budget,
            "precondition: the charged pair crosses it: {charged_total} > {budget}",
        );

        let seat_a = SessionSlot::orchestrator("TestOrg", "proj-a");
        let seat_b = SessionSlot::orchestrator("TestOrg", "proj-b");
        let conversations = Conversations::with_budget(budget, None);
        conversations.apply(&a_connect_for(&seat_a, first), None);
        assert_eq!(conversations.len(), 1, "the first copy fits");
        conversations.apply(&a_connect_for(&seat_b, second), None);
        assert_eq!(conversations.len(), 1, "the charged pair does not: one seat is evicted");
        assert!(conversations.get(&seat_a).is_none(), "the older seat is the one that goes");
        assert!(conversations.get(&seat_b).is_some(), "the seat being served survives");
    }

    /// **The rings count against the same budget, and drop with the seat.**
    /// A seat's retained memory is its held copy and its ring together; a
    /// budget that counted only the copies would let the rings hold the total
    /// over while every copy was evicted to pay for bytes it cannot touch.
    #[test]
    fn ring_bytes_count_against_the_budget_and_drop_with_the_seat() {
        let history =
            || -> Vec<Message> { (0..40).map(|i| a_frame(&format!("message {i}"))).collect() };
        let seat = |project: &str| SessionSlot::orchestrator("TestOrg", project);
        let weight = a_seat_weight();
        let ring_weight = weight / 4;
        assert!(ring_weight > 0, "a ring weighs something too");
        let budget = weight * 2 + weight / 4;

        let seat_a = seat("proj-a");
        let seat_b = seat("proj-b");
        let evictor = Arc::new(RecordingEvictor::default());
        evictor.set_ring_bytes(&seat_a, ring_weight);
        evictor.set_ring_bytes(&seat_b, ring_weight);
        let conversations = Conversations::with_budget(
            budget,
            Some(Arc::clone(&evictor) as Arc<dyn ConversationEvictor>),
        );
        conversations.apply(&a_connect_for(&seat_a, history()), None);
        assert_eq!(conversations.len(), 1, "one copy and its ring fit");
        conversations.apply(&a_connect_for(&seat_b, history()), None);
        assert_eq!(conversations.len(), 1, "the second seat's arrival evicts the older");
        assert_eq!(
            evictor.evicted(),
            vec![seat_a.clone()],
            "the older seat's ring went with its held copy",
        );
        assert!(conversations.get(&seat_b).is_some(), "the seat being served survives");
        assert_eq!(evictor.total_ring_bytes(), ring_weight, "the survivor's ring remains");
        assert!(
            conversations.total_retained_bytes() <= budget,
            "the total lands under the budget: {} <= {budget}",
            conversations.total_retained_bytes(),
        );
    }

    /// **An append is a seat growing, and the budget must see it.** A copy
    /// that grows only by appends has to move the total the moment it grows;
    /// a budget blind to that never trips in a running server, where almost
    /// everything a seat holds arrived after its connect.
    #[test]
    fn appends_grow_the_total_and_a_grown_seat_is_evicted_by_another() {
        let base =
            |n: usize| -> Vec<Message> { (0..n).map(|i| a_frame(&format!("base {i}"))).collect() };
        let extra: Vec<Message> = (0..20).map(|i| a_frame(&format!("added {i}"))).collect();
        let seat_a = SessionSlot::orchestrator("TestOrg", "proj-a");
        let seat_b = SessionSlot::orchestrator("TestOrg", "proj-b");
        let small = Conversation::new(base(5), 0, 0).bytes();
        let mut grown_copy = Conversation::new(base(5), 0, 0);
        for message in &extra {
            grown_copy.append(message.clone());
        }
        let grown = grown_copy.bytes();
        assert!(grown > small, "appends grow a copy");

        // One seat grown by its own frames, and the total follows it there.
        let conversations = Conversations::with_budget(grown + small / 2, None);
        conversations.apply(&a_connect_for(&seat_a, base(5)), None);
        let before = conversations.total_bytes();
        for message in &extra {
            conversations.apply(
                &SessionUpdate::ChatAppended {
                    key: seat_a.clone(),
                    msg: message.clone(),
                    source: None,
                },
                None,
            );
        }
        let after = conversations.total_bytes();
        assert!(after > before, "an append moves the total: {before} -> {after}");
        assert_eq!(
            after,
            conversations.get(&seat_a).expect("held").bytes(),
            "and the total is what the copy weighs",
        );

        // The grown seat is the one the budget must take when another lands.
        conversations.apply(&a_connect_for(&seat_b, base(5)), None);
        assert!(conversations.get(&seat_a).is_none(), "the grown seat is evicted by the arrival");
        assert!(conversations.get(&seat_b).is_some(), "and the arriving seat is served");

        // Never while it is the serving seat, even over budget. The budget is
        // the copy's own weight, so the next append takes it over.
        let conversations = Conversations::with_budget(after, None);
        conversations.apply(&a_connect_for(&seat_a, base(5)), None);
        for message in &extra {
            conversations.apply(
                &SessionUpdate::ChatAppended {
                    key: seat_a.clone(),
                    msg: message.clone(),
                    source: None,
                },
                None,
            );
        }
        conversations.apply(&a_chat_for(&seat_a, "one more"), None);
        assert!(
            conversations.get(&seat_a).is_some(),
            "a seat applying its own frame is never the victim",
        );
        assert!(
            conversations.total_bytes() > conversations.budget_bytes(),
            "even while it is over the budget",
        );
    }

    /// **A read is a use, and the budget counts it.** A seat just read must
    /// not be the next eviction, however long it had been idle before.
    #[test]
    fn a_read_touch_makes_its_seat_the_youngest() {
        let weight = a_seat_weight();
        let budget = weight * 2 + weight / 2;
        let seat_a = SessionSlot::orchestrator("TestOrg", "proj-a");
        let seat_b = SessionSlot::orchestrator("TestOrg", "proj-b");
        let seat_c = SessionSlot::orchestrator("TestOrg", "proj-c");
        let history =
            || -> Vec<Message> { (0..40).map(|i| a_frame(&format!("message {i}"))).collect() };
        let conversations = Conversations::with_budget(budget, None);
        conversations.apply(&a_connect_for(&seat_a, history()), None);
        conversations.apply(&a_connect_for(&seat_b, history()), None);
        assert!(conversations.get(&seat_a).is_some(), "the read finds its copy");
        conversations.apply(&a_connect_for(&seat_c, history()), None);
        assert!(conversations.get(&seat_b).is_none(), "the untouched seat is the one evicted");
        assert!(conversations.get(&seat_a).is_some(), "the seat that was read survives");
        assert!(conversations.get(&seat_c).is_some(), "the seat being served survives");
    }

    /// **The seat being served is never the victim**, even when it is the
    /// oldest: the filter is the serving seat's protection, not the touch's.
    #[test]
    fn the_serving_seat_is_never_the_victim() {
        let weight = a_seat_weight();
        let ring_weight = weight / 2;
        let budget = weight * 2 + weight / 4;
        let seat_a = SessionSlot::orchestrator("TestOrg", "proj-a");
        let seat_b = SessionSlot::orchestrator("TestOrg", "proj-b");
        let history =
            || -> Vec<Message> { (0..40).map(|i| a_frame(&format!("message {i}"))).collect() };
        let evictor = Arc::new(RecordingEvictor::default());
        let conversations = Conversations::with_budget(
            budget,
            Some(Arc::clone(&evictor) as Arc<dyn ConversationEvictor>),
        );
        conversations.apply(&a_connect_for(&seat_a, history()), None);
        conversations.apply(&a_connect_for(&seat_b, history()), None);
        assert_eq!(conversations.len(), 2, "both copies fit before the rings are counted");
        // The rings arrive with no apply to hang the eviction on, so the
        // serving seat is handed to the eviction directly, and it is the
        // OLDER one.
        evictor.set_ring_bytes(&seat_a, ring_weight);
        evictor.set_ring_bytes(&seat_b, ring_weight);
        conversations.evict_over_budget(&seat_a);
        assert!(conversations.get(&seat_a).is_some(), "the protected seat survives");
        assert!(conversations.get(&seat_b).is_none(), "the other seat pays");
    }

    /// **A read in flight holds the budget off its seat.** The read catches
    /// the seat up and then builds a record from the copy; an eviction in that
    /// window would drop what the read just rebuilt.
    #[test]
    fn a_seat_with_a_read_in_flight_is_not_evicted() {
        let weight = a_seat_weight();
        let budget = weight + weight / 2;
        let seat_a = SessionSlot::orchestrator("TestOrg", "proj-a");
        let seat_b = SessionSlot::orchestrator("TestOrg", "proj-b");
        let history =
            || -> Vec<Message> { (0..40).map(|i| a_frame(&format!("message {i}"))).collect() };
        let conversations = Conversations::with_budget(budget, None);
        conversations.apply(&a_connect_for(&seat_a, history()), None);
        let reading = conversations.reading(&seat_a);
        conversations.apply(&a_connect_for(&seat_b, history()), None);
        assert!(conversations.get(&seat_a).is_some(), "the seat being read survives the budget");
        drop(reading);
        conversations.apply(&a_connect_for(&seat_b, history()), None);
        assert!(conversations.get(&seat_a).is_none(), "and goes once the read is done");
        assert!(conversations.get(&seat_b).is_some(), "the seat being served survives");
    }

    /// **A fill in flight holds the budget off its seat.** The fill's applies
    /// must land on a copy that is still there; the eviction skips a seat
    /// whose fill lock is held rather than block the folder behind it.
    #[test]
    fn a_seat_whose_fill_is_running_is_not_evicted() {
        let weight = a_seat_weight();
        let budget = weight + weight / 2;
        let seat_a = SessionSlot::orchestrator("TestOrg", "proj-a");
        let seat_b = SessionSlot::orchestrator("TestOrg", "proj-b");
        let history =
            || -> Vec<Message> { (0..40).map(|i| a_frame(&format!("message {i}"))).collect() };
        let conversations = Conversations::with_budget(budget, None);
        conversations.apply(&a_connect_for(&seat_a, history()), None);
        let fill = conversations.fill_lock(&seat_a);
        let filling = fill.lock().unwrap_or_else(PoisonError::into_inner);
        conversations.apply(&a_connect_for(&seat_b, history()), None);
        assert!(conversations.get(&seat_a).is_some(), "the seat being filled survives the budget");
        drop(filling);
        conversations.apply(&a_connect_for(&seat_b, history()), None);
        assert!(conversations.get(&seat_a).is_none(), "and goes once its fill is done");
    }

    /// **A seat with no copy is a victim too.** Its ring is in the budget's
    /// total, so a budget that could only trade held copies would evict them
    /// all and still be over, with the ring-only seat's bytes untouched.
    #[test]
    fn a_ring_only_seat_is_evicted_by_its_own_recency() {
        let weight = a_seat_weight();
        let seat_held = SessionSlot::orchestrator("TestOrg", "proj-held");
        let seat_ring = SessionSlot::orchestrator("TestOrg", "proj-ring");
        let history =
            || -> Vec<Message> { (0..40).map(|i| a_frame(&format!("message {i}"))).collect() };
        let evictor = Arc::new(RecordingEvictor::default());
        evictor.set_ring_bytes(&seat_ring, weight);
        let conversations = Conversations::with_budget(
            weight,
            Some(Arc::clone(&evictor) as Arc<dyn ConversationEvictor>),
        );
        // The ring-only seat is seen first, at an older ordinal.
        conversations.apply(&a_chat_for(&seat_ring, "a frame with no copy"), Some(1));
        assert!(
            conversations.total_retained_bytes() <= conversations.budget_bytes(),
            "the ring alone fits the budget",
        );
        conversations.apply(&a_connect_for(&seat_held, history()), None);
        assert!(conversations.get(&seat_held).is_some(), "the seat being served survives");
        assert_eq!(
            evictor.evicted(),
            vec![seat_ring.clone()],
            "the ring-only seat's window paid for the overrun",
        );
        assert!(
            conversations.total_retained_bytes() <= conversations.budget_bytes(),
            "the total lands under the budget",
        );
    }

    // The repair-read cache's own tests. They live beside it rather than on
    // the surface: the cache is the transport's, and so is every ask it
    // answers.
    use crate::test_support::{
        SESSION_A, SESSION_B, SESSION_C, SESSION_D, logged, seed_transcript,
    };
    use forge_primitives::ConversationHistory;
    use std::path::{Path, PathBuf};

    /// A workspace, its orchestrator seat seeded with a two-message transcript
    /// under `/tmp`, the projects directory carrying it, and a read cache over
    /// the workspace.
    fn cache_fixture() -> (
        Arc<forge_workspace::Workspace>,
        tempfile::TempDir,
        SessionSlot,
        PathBuf,
        ConversationReadCache,
    ) {
        let (workspace, dir) = crate::surface::testing::workspace();
        let orchestrator = SessionSlot::orchestrator("TestOrg", "forge");
        workspace.seed_test_running_session_id(&orchestrator, SESSION_A);
        let projects = workspace.config_dir().join("projects").join(
            forge_workspace::userdata::catalog::scan::project_key_for_directory(Some("/tmp")),
        );
        std::fs::create_dir_all(&projects).expect("projects dir");
        seed_transcript(&projects, SESSION_A, 2);
        let cache = ConversationReadCache::new(Arc::clone(&workspace));
        (workspace, dir, orchestrator, projects, cache)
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
        let (_workspace, _dir, orchestrator, projects, cache) = cache_fixture();
        let sidecar_dir = projects.join(SESSION_A).join("subagents");
        std::fs::create_dir_all(&sidecar_dir).expect("sidecar dir");
        let sidecar = sidecar_dir.join("agent-one.jsonl");
        std::fs::write(&sidecar, "{\"type\":\"user\"}\n").expect("sidecar");
        // Long enough that the test states the window instead of racing it.
        cache.set_window(std::time::Duration::from_secs(60));
        let reads = || cache.test_reads();
        let repair =
            || cache.shared(&orchestrator, Path::new("")).expect("the transcript is there");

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

    /// **An entry past its window answers nothing.** The window is the bound
    /// the key cannot express: a read that outlived it must be taken again
    /// even when its files happen to be still.
    #[test]
    fn a_backdated_read_past_the_window_is_read_again() {
        let (_workspace, _dir, orchestrator, _projects, cache) = cache_fixture();
        let repair =
            || cache.shared(&orchestrator, Path::new("")).expect("the transcript is there");

        assert_eq!(repair().messages.len(), 2);
        assert_eq!(cache.test_reads(), 1);

        {
            let mut reads = cache.reads.lock().expect("the read cache is not poisoned");
            let entry = reads.get_mut(&orchestrator).expect("the read is held");
            entry.at = std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(61))
                .expect("the test clock has 61 s to give");
        }

        assert_eq!(repair().messages.len(), 2);
        assert_eq!(cache.test_reads(), 2, "an expired entry is read again");
    }

    /// **A prompt delivered between two asks is read back.** The re-key pairs
    /// transcript rows with the delivery log, so a cache keyed only by the
    /// files would serve rows under the CLI's id while the live frames drew
    /// forge's - one prompt drawn twice.
    #[test]
    fn a_delivered_prompt_between_two_asks_takes_a_fresh_read() {
        let (workspace, _dir, orchestrator, _projects, cache) = cache_fixture();
        cache.set_window(std::time::Duration::from_secs(60));
        let repair =
            || cache.shared(&orchestrator, Path::new("")).expect("the transcript is there");

        assert_eq!(repair().messages.len(), 2);
        assert_eq!(cache.test_reads(), 1);

        workspace.seed_test_delivered_prompts(&orchestrator, &[("forge_prompt_1", "steer there")]);
        assert_eq!(repair().messages.len(), 2);
        assert_eq!(cache.test_reads(), 2, "a delivery the re-key has not seen takes a fresh read");
    }

    /// **An empty read is not kept.** A transcript that could not be opened
    /// answers empty, and holding that answer would make the burst retry
    /// nothing while the file is right there.
    #[test]
    fn an_empty_read_is_not_cached() {
        let (_workspace, _dir, orchestrator, projects, cache) = cache_fixture();
        std::fs::write(projects.join(format!("{SESSION_A}.jsonl")), "").expect("empty transcript");
        cache.set_window(std::time::Duration::from_secs(60));
        let repair =
            || cache.shared(&orchestrator, Path::new("")).expect("the transcript is there");

        assert!(repair().messages.is_empty());
        assert!(repair().messages.is_empty());
        assert_eq!(cache.test_reads(), 2, "an empty answer is taken again");
    }

    /// **A read past the cache's bound is taken every ask**, not held: the
    /// largest seats keep the per-ask read, and the bound is stated rather
    /// than silently skipped.
    #[test]
    fn a_read_past_the_cache_bound_is_not_kept() {
        let (_workspace, _dir, orchestrator, _projects, cache) = cache_fixture();
        cache.set_window(std::time::Duration::from_secs(60));
        cache.set_cache_bytes(1);
        let repair =
            || cache.shared(&orchestrator, Path::new("")).expect("the transcript is there");

        assert_eq!(repair().messages.len(), 2);
        assert_eq!(repair().messages.len(), 2);
        assert_eq!(
            cache.test_reads(),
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

    /// **The shipped window is never zero.** Every other test drives its own
    /// window, so a shipped constant of zero would let the per-ask hot loop
    /// back in with this whole suite green.
    #[test]
    fn the_shipped_read_window_holds_a_burst() {
        use std::sync::atomic::Ordering;

        let (workspace, _dir) = crate::surface::testing::workspace();
        let cache = ConversationReadCache::new(Arc::clone(&workspace));
        let shipped = u64::try_from(CONVERSATION_READ_WINDOW.as_millis()).unwrap_or(u64::MAX);

        assert!(shipped > 0, "a zero window serves the per-ask read the cache exists to stop");
        assert_eq!(
            cache.window_ms.load(Ordering::Relaxed),
            shipped,
            "the cache's field starts at the shipped window",
        );
    }

    /// **Two asks that miss together share one flight's parse.** Both park on
    /// a gate between their miss and the flight, so neither can win by being
    /// first: the leader parses and the follower finds the leader's read.
    /// **A flight-less loser parses**, so removing the per-seat lock makes
    /// this test read twice.
    #[test]
    fn two_asks_that_miss_together_parse_once() {
        let (_workspace, _dir, orchestrator, _projects, cache) = cache_fixture();
        cache.set_window(std::time::Duration::from_secs(60));
        // One generation wide enough for both asks and the test.
        let parked = Arc::new(std::sync::Barrier::new(3));
        let resume = Arc::new(std::sync::Barrier::new(3));
        cache.seed_gate(ConversationReadGate {
            passes: 2,
            parked: Arc::clone(&parked),
            resume: Arc::clone(&resume),
        });

        std::thread::scope(|scope| {
            let asks: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        cache.shared(&orchestrator, Path::new("")).map(|read| read.messages.len())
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
            cache.test_reads(),
            1,
            "two asks that both missed the cache must share the one flight's parse",
        );
        assert!(
            cache.flights.lock().expect("the flight map is not poisoned").is_empty(),
            "the burst left no flight behind",
        );
    }

    /// **An ask takes its key again after waiting, not the one it held
    /// before.** The transcript changes between the ask's pre-flight key and
    /// its post-wait key; the kept read must be keyed by the file as it is
    /// now, or the next ask re-parses a file it already read.
    #[test]
    fn a_read_re_resolves_its_key_after_waiting() {
        let (workspace, _dir, orchestrator, projects, cache) = cache_fixture();
        cache.set_window(std::time::Duration::from_secs(60));
        let parked = Arc::new(std::sync::Barrier::new(2));
        let resume = Arc::new(std::sync::Barrier::new(2));
        cache.seed_gate(ConversationReadGate {
            passes: 1,
            parked: Arc::clone(&parked),
            resume: Arc::clone(&resume),
        });

        std::thread::scope(|scope| {
            let ask = scope.spawn(|| {
                cache.shared(&orchestrator, Path::new("")).map(|read| read.messages.len())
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
            let reads = cache.reads.lock().expect("the read cache is not poisoned");
            assert_eq!(
                reads.get(&orchestrator).expect("the read is held").revision,
                now,
                "the kept read is keyed by the post-wait file, not the pre-flight one",
            );
        }
        assert_eq!(
            cache.shared(&orchestrator, Path::new("")).map(|read| read.messages.len()),
            Some(3),
        );
        assert_eq!(
            cache.test_reads(),
            1,
            "the next ask hits the read the first one kept under the post-wait key",
        );
        assert!(
            cache.flights.lock().expect("the flight map is not poisoned").is_empty(),
            "no flight is left behind",
        );
    }

    /// **A revision is a fingerprint, so the cwd is part of the key.** Two
    /// projects can hold same-length transcripts with the same mtime; a seat
    /// whose cwd moves to the second must read it, not be served the first
    /// file's rows for the window.
    #[test]
    fn a_read_from_another_directory_is_not_served_the_first_ones_rows() {
        let (workspace, _dir, orchestrator, _projects, cache) = cache_fixture();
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

        cache.set_window(std::time::Duration::from_secs(60));
        let speaks = |read: &ConversationHistory, text: &str| {
            read.messages.iter().any(|message| format!("{message:?}").contains(text))
        };

        let first = cache.shared(&orchestrator, Path::new("/tmp/alpha")).expect("alpha");
        assert!(speaks(&first, "row A"));
        let second = cache.shared(&orchestrator, Path::new("/tmp/beta")).expect("beta");
        assert!(
            speaks(&second, "row B") && !speaks(&second, "row A"),
            "a same-fingerprint transcript in another directory is read, not shared",
        );
        assert_eq!(cache.test_reads(), 2, "the moved cwd took its own read");
    }

    /// **A replaced read reports the miss that replaced it.** The pre-flight
    /// lookup drops a stale entry, so the post-wait lookup finds nothing;
    /// the record must still say the files moved and how old the read was,
    /// not "no held read".
    #[test]
    fn a_replaced_read_is_logged_with_its_miss() {
        let (_workspace, _dir, orchestrator, projects, cache) = cache_fixture();
        cache.set_window(std::time::Duration::from_secs(60));
        let _ = cache.shared(&orchestrator, Path::new(""));
        assert_eq!(cache.test_reads(), 1);

        // Age the held read past the resolution of the log's age, then move
        // the transcript so the next ask's pre-flight lookup sees a mismatch.
        {
            let mut reads = cache.reads.lock().expect("the read cache is not poisoned");
            reads.get_mut(&orchestrator).expect("the read is held").at = std::time::Instant::now()
                .checked_sub(std::time::Duration::from_millis(50))
                .expect("the test clock has time to give");
        }
        seed_transcript(&projects, SESSION_A, 3);

        let events = logged(|| {
            let _ = cache.shared(&orchestrator, Path::new(""));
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
        let (workspace, _dir, orchestrator, projects, cache) = cache_fixture();
        let one = SessionSlot::thread("TestOrg", "forge", "one");
        let two = SessionSlot::thread("TestOrg", "forge", "two");
        workspace.seed_test_running_session_id(&one, SESSION_B);
        workspace.seed_test_running_session_id(&two, SESSION_C);
        seed_transcript(&projects, SESSION_B, 2);
        seed_transcript(&projects, SESSION_C, 2);
        cache.set_window(std::time::Duration::from_secs(60));
        let cwd = Path::new("/tmp");
        assert_eq!(
            cache.shared(&orchestrator, cwd).expect("the orchestrator reads").messages.len(),
            2
        );
        assert_eq!(cache.shared(&one, cwd).expect("one reads").messages.len(), 2);
        let charge = {
            let reads = cache.reads.lock().expect("the read cache is not poisoned");
            let charge = reads.get(&orchestrator).expect("the orchestrator's read is held").charge;
            assert_eq!(
                reads.get(&one).expect("one's read is held").charge,
                charge,
                "the three transcripts are the same size, so their charges match",
            );
            charge
        };

        // Exactly two reads fit; the third must shed the oldest held read.
        cache.set_cache_bytes(charge.saturating_mul(2));
        let events = logged(|| {
            assert_eq!(cache.shared(&two, cwd).expect("two reads").messages.len(), 2);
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
        let held: Vec<SessionSlot> =
            cache.reads.lock().expect("the read cache is not poisoned").keys().cloned().collect();

        assert!(!held.contains(&orchestrator), "the read evicted for room is gone: {held:?}");
        assert!(held.contains(&one) && held.contains(&two), "the two newest are kept: {held:?}");
    }

    /// **Every seat the bound sheds is named, in eviction order.** One
    /// insert that must shed three joins their names, so a seat dropped from
    /// the record ships red.
    #[test]
    fn the_cache_record_lists_every_seat_it_sheds() {
        let (workspace, _dir, orchestrator, projects, cache) = cache_fixture();
        let one = SessionSlot::thread("TestOrg", "forge", "one");
        let two = SessionSlot::thread("TestOrg", "forge", "two");
        let four = SessionSlot::thread("TestOrg", "forge", "four");
        workspace.seed_test_running_session_id(&one, SESSION_B);
        workspace.seed_test_running_session_id(&two, SESSION_C);
        workspace.seed_test_running_session_id(&four, SESSION_D);
        for session in [SESSION_B, SESSION_C, SESSION_D] {
            seed_transcript(&projects, session, 2);
        }
        cache.set_window(std::time::Duration::from_secs(60));
        let cwd = Path::new("/tmp");
        let _ = cache.shared(&orchestrator, cwd).expect("the orchestrator reads");
        let _ = cache.shared(&one, cwd).expect("one reads");
        let _ = cache.shared(&two, cwd).expect("two reads");
        let charge = cache
            .reads
            .lock()
            .expect("the read cache is not poisoned")
            .get(&orchestrator)
            .expect("the orchestrator's read is held")
            .charge;

        // Exactly one read fits: the fourth must shed all three, oldest first.
        cache.set_cache_bytes(charge);
        let events = logged(|| {
            let _ = cache.shared(&four, cwd).expect("four reads");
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
        let (workspace, _dir, orchestrator, _projects, cache) = cache_fixture();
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

        cache.set_window(std::time::Duration::from_secs(60));

        cache.set_cache_bytes(parsed.saturating_add(overhead / 2));
        assert_eq!(cache.shared(&orchestrator, Path::new("")).expect("reads").messages.len(), 2,);
        assert!(
            cache.reads.lock().expect("the read cache is not poisoned").is_empty(),
            "a read over wire-plus-overhead is not kept",
        );

        cache.set_cache_bytes(parsed.saturating_add(overhead));
        assert_eq!(cache.shared(&orchestrator, Path::new("")).expect("reads").messages.len(), 2,);
        assert_eq!(cache.test_reads(), 2);
        assert_eq!(cache.shared(&orchestrator, Path::new("")).expect("reads").messages.len(), 2,);
        assert_eq!(
            cache.test_reads(),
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
        let (_workspace, _dir, orchestrator, projects, cache) = cache_fixture();
        let transcript = projects.join(format!("{SESSION_A}.jsonl"));
        let transcript_len = std::fs::metadata(&transcript).expect("the transcript").len();
        let sidecars = projects.join(SESSION_A).join("subagents");
        std::fs::create_dir_all(&sidecars).expect("sidecars dir");
        let body = sidecars.join("agent-one.jsonl");
        std::fs::write(&body, vec![b'x'; 500]).expect("a known-size body");
        let overhead = u64::try_from(forge_workspace::conversation_window::MESSAGE_OVERHEAD_BYTES)
            .unwrap_or(u64::MAX)
            .saturating_mul(2);

        cache.set_window(std::time::Duration::from_secs(60));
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
            let _ = cache.shared(&orchestrator, Path::new(""));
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
            let _ = cache.shared(&orchestrator, Path::new(""));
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
        let (workspace, _dir, orchestrator, projects, cache) = cache_fixture();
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

        cache.set_window(std::time::Duration::from_secs(60));
        let bound = 64 * 1024 * 1024;
        let events = logged(|| {
            // Over the bound first: the read is refused and says why.
            cache.set_cache_bytes(1);
            let _ = cache.shared(&orchestrator, Path::new(""));
            // Then under it: the next read is held and says what it knew.
            cache.set_cache_bytes(bound);
            let _ = cache.shared(&orchestrator, Path::new(""));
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
            let _ = cache.shared(&orchestrator, Path::new(""));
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
            let _ = cache.shared(&orchestrator, Path::new(""));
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
        let (_workspace, _dir, orchestrator, projects, cache) = cache_fixture();
        cache.set_window(std::time::Duration::from_secs(60));
        assert_eq!(
            cache.shared(&orchestrator, Path::new("")).expect("the transcript").messages.len(),
            2,
        );
        assert!(
            cache.reads.lock().expect("the read cache is not poisoned").contains_key(&orchestrator),
            "the read is held",
        );

        std::fs::remove_file(projects.join(format!("{SESSION_A}.jsonl")))
            .expect("the transcript is removed");
        let read = cache.shared(&orchestrator, Path::new("")).expect("an empty read");
        assert!(read.messages.is_empty(), "a vanished transcript reads empty");
        assert!(
            !cache
                .reads
                .lock()
                .expect("the read cache is not poisoned")
                .contains_key(&orchestrator),
            "the no-file ask dropped the held read rather than leaving it for the next sweep",
        );
    }

    /// **The shipped cache bound holds two measured seats.** Every other test
    /// drives its own bound, so a revert to 64 MiB would leave the suite green
    /// while the second measured seat no longer fits.
    #[test]
    fn the_shipped_cache_bound_holds_two_measured_seats() {
        use std::sync::atomic::Ordering;

        let (workspace, _dir) = crate::surface::testing::workspace();
        let cache = ConversationReadCache::new(Arc::clone(&workspace));

        // One live seat's read charged about 54.1 MB, so a bound at or under
        // twice that leaves no room for the second seat's burst.
        const {
            assert!(
                CONVERSATION_READ_CACHE_BYTES > 2 * 54_100_000,
                "the shipped bound holds two measured seats",
            );
        }
        assert_eq!(
            cache.cache_bytes.load(Ordering::Relaxed),
            CONVERSATION_READ_CACHE_BYTES,
            "the cache's field starts at the shipped bound",
        );
    }

    /// A parented user frame under `dispatch`, carrying a uuid of its own.
    fn a_parented_frame(dispatch: &str, uuid: &str, text: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": text},
            "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
            "uuid": uuid,
            "parent_tool_use_id": dispatch,
        }))
        .expect("a parented user frame")
    }

    /// A `ChatAppended` carrying a parented frame for `dispatch`.
    fn a_parented_chat(
        slot: &SessionSlot,
        dispatch: &str,
        uuid: &str,
        text: &str,
    ) -> SessionUpdate {
        SessionUpdate::ChatAppended {
            key: slot.clone(),
            msg: a_parented_frame(dispatch, uuid, text),
            source: None,
        }
    }

    /// **Parented frames feed their own dispatch store and never the copy.**
    #[test]
    fn parented_frames_feed_their_own_dispatch_and_never_the_copy() {
        let held = Conversations::new();
        let seat = a_seat();
        held.insert(&seat, Conversation::new(vec![a_frame("asked")], 0, 0));
        held.apply(&a_parented_chat(&seat, "dispatch-a", "a-1", "first a"), Some(2));
        held.apply(&a_parented_chat(&seat, "dispatch-b", "b-1", "first b"), Some(3));
        held.apply(&a_parented_chat(&seat, "dispatch-a", "a-2", "second a"), Some(4));

        {
            let held_copy = held.get(&seat).expect("held");
            let copy = held_copy.lock();
            let texts: Vec<String> = copy.messages().iter().map(said).collect();
            assert_eq!(texts, vec!["asked".to_owned()], "the copy holds the main frame only");
            assert_eq!(copy.watermark(), 4, "and covers the newest parented frame's number");
        }
        let a = held.dispatch_snapshot(&seat, "dispatch-a").expect("dispatch a stored");
        let a_uuids: Vec<Option<&str>> =
            a.messages.iter().map(|message| frame_id(message)).collect();
        assert_eq!(
            a_uuids,
            vec![Some("a-1"), Some("a-2")],
            "only dispatch a's frames, oldest first"
        );
        assert!(!a.trimmed_older, "and nothing was dropped");
        let b = held.dispatch_snapshot(&seat, "dispatch-b").expect("dispatch b stored");
        let b_uuids: Vec<Option<&str>> =
            b.messages.iter().map(|message| frame_id(message)).collect();
        assert_eq!(b_uuids, vec![Some("b-1")], "dispatch b keeps its own");
        assert!(
            held.dispatch_snapshot(&seat, "dispatch-c").is_none(),
            "an absent dispatch is none"
        );
    }

    /// **A parented frame is charged into the conversation total**, and a
    /// reseed drops the store's charge with the store.
    #[test]
    fn a_parented_frame_charges_the_total_budget() {
        let held = Conversations::with_budget(usize::MAX, None);
        let seat = a_seat();
        held.insert(&seat, Conversation::new(vec![a_frame("asked")], 0, 0));
        let base = held.total_bytes();
        let frame = a_parented_frame("dispatch-a", "a-1", "child said");
        let charge = serde_json::to_vec(&frame).expect("the frame encodes").len()
            + forge_workspace::conversation_window::MESSAGE_OVERHEAD_BYTES;
        held.apply(
            &SessionUpdate::ChatAppended { key: seat.clone(), msg: frame, source: None },
            Some(2),
        );
        assert_eq!(
            held.total_bytes(),
            base + charge,
            "the store's frame is charged into the total"
        );
        assert_eq!(
            held.total_retained_bytes(),
            base + charge,
            "and the retained total sees it through the same counter",
        );
        assert_eq!(
            held.get(&seat).expect("held").lock().messages().len(),
            1,
            "the copy did not grow",
        );

        held.apply(&a_connect_for(&seat, vec![a_frame("fresh")]), None);
        assert!(
            held.dispatch_snapshot(&seat, "dispatch-a").is_none(),
            "the reseed cleared the store"
        );
        assert_eq!(
            held.total_bytes(),
            held.get(&seat).expect("held").bytes(),
            "and its charge left the total with it",
        );
    }

    /// **Both dispatch ceilings drop the oldest frames and mark the trim**,
    /// and a dispatch trimmed to nothing behaves as absent.
    #[test]
    fn dispatch_caps_keep_the_newest_and_mark_trimmed_older() {
        let seat = a_seat();
        let frame = |uuid: &str| a_parented_frame("dispatch-a", uuid, "payload");
        let charge = dispatch_frame_charge(&frame("x"));

        // Per-dispatch count: three kept, the oldest dropped and marked.
        let counted = Conversations::new();
        for at in 0..4 {
            let uuid = at.to_string();
            counted.dispatch_append_with(
                &seat,
                "dispatch-a",
                &frame(&uuid),
                3,
                usize::MAX,
                usize::MAX,
            );
        }
        let snapshot = counted.dispatch_snapshot(&seat, "dispatch-a").expect("stored");
        let uuids: Vec<Option<&str>> =
            snapshot.messages.iter().map(|message| frame_id(message)).collect();
        assert_eq!(uuids, vec![Some("1"), Some("2"), Some("3")], "the newest three kept");
        assert!(snapshot.trimmed_older, "and the count cap marked the trim");

        // Per-dispatch bytes: two frames fit, the third pushes the oldest out.
        let by_bytes = Conversations::new();
        for at in 0..3 {
            let uuid = at.to_string();
            by_bytes.dispatch_append_with(
                &seat,
                "dispatch-a",
                &frame(&uuid),
                10,
                charge * 2,
                usize::MAX,
            );
        }
        let snapshot = by_bytes.dispatch_snapshot(&seat, "dispatch-a").expect("stored");
        let uuids: Vec<Option<&str>> =
            snapshot.messages.iter().map(|message| frame_id(message)).collect();
        assert_eq!(uuids, vec![Some("1"), Some("2")], "the byte ceiling keeps the newest two");
        assert!(snapshot.trimmed_older, "and marks the trim");

        // One frame over the whole byte ceiling is dropped entirely.
        let emptied = Conversations::new();
        emptied.dispatch_append_with(&seat, "dispatch-a", &frame("x"), 10, charge - 1, usize::MAX);
        assert!(
            emptied.dispatch_snapshot(&seat, "dispatch-a").is_none(),
            "an emptied dispatch behaves as absent",
        );
        assert_eq!(emptied.total_bytes(), 0, "and charges nothing");

        // Per-seat: both dispatches fit their own ceilings, together over the
        // seat's - the oldest frame goes from the dispatch holding the most
        // charged bytes until the seat is under.
        let packed = Conversations::new();
        let packed_charge = dispatch_frame_charge(&frame("a0"));
        for at in 0..2 {
            let a = format!("a{at}");
            let b = format!("b{at}");
            packed.dispatch_append_with(
                &seat,
                "dispatch-a",
                &frame(&a),
                10,
                packed_charge * 4,
                packed_charge * 3,
            );
            packed.dispatch_append_with(
                &seat,
                "dispatch-b",
                &frame(&b),
                10,
                packed_charge * 4,
                packed_charge * 3,
            );
        }
        let a = packed.dispatch_snapshot(&seat, "dispatch-a").expect("a stored");
        let b = packed.dispatch_snapshot(&seat, "dispatch-b").expect("b stored");
        assert_eq!(
            a.messages.len() + b.messages.len(),
            3,
            "four frames became three under the seat's ceiling",
        );
        assert_eq!(
            packed.total_bytes(),
            3 * packed_charge,
            "and the seat's charge is the three frames kept",
        );
        assert_eq!(frame_id(a.messages.last().expect("a keeps one")), Some("a1"));
        assert_eq!(frame_id(b.messages.last().expect("b keeps one")), Some("b1"));
        assert_eq!(
            usize::from(a.trimmed_older) + usize::from(b.trimmed_older),
            1,
            "exactly one dispatch lost its oldest frame and is marked",
        );
        assert_eq!(a.messages.len(), 2, "the dispatch with nothing dropped keeps both");
        assert_eq!(frame_id(&a.messages[0]), Some("a0"), "and its oldest is intact");
    }

    /// **An over-budget eviction drops the seat's copy and its dispatch
    /// store together**, and the store's charge leaves the total with them.
    #[test]
    fn evicting_a_seat_drops_its_copy_and_dispatch_store_together() {
        let history =
            || -> Vec<Message> { (0..40).map(|i| a_frame(&format!("message {i}"))).collect() };
        let weight = Conversation::new(history(), 0, 0).bytes();
        let seat_a = SessionSlot::orchestrator("TestOrg", "proj-a");
        let seat_b = SessionSlot::orchestrator("TestOrg", "proj-b");
        let conversations = Conversations::with_budget(weight * 2, None);
        conversations.apply(&a_connect_for(&seat_a, history()), None);
        let store_frame = a_parented_frame("dispatch-a", "a-1", "child");
        conversations.apply(
            &SessionUpdate::ChatAppended { key: seat_a.clone(), msg: store_frame, source: None },
            Some(99),
        );
        assert!(
            conversations.dispatch_snapshot(&seat_a, "dispatch-a").is_some(),
            "precondition: the first seat holds a dispatch store",
        );
        // The second seat's arrival pushes the total over; the serving seat
        // stays and the older seat - copy, store and all - is evicted.
        conversations.apply(&a_connect_for(&seat_b, history()), None);
        assert!(conversations.get(&seat_a).is_none(), "the older seat's copy is evicted");
        assert!(
            conversations.dispatch_snapshot(&seat_a, "dispatch-a").is_none(),
            "and its dispatch store goes with the copy",
        );
        assert_eq!(
            conversations.total_bytes(),
            weight,
            "the evicted copy's and its store's charges both left the total",
        );
        assert!(conversations.total_retained_bytes() <= conversations.budget_bytes());
    }

    /// **The fold seam a rebuilt copy replays through routes a parented frame
    /// to the dispatch store and still covers its seq.**
    #[test]
    fn a_rebuilt_copy_replays_through_the_seam_and_stores_a_parented_frame() {
        let held = Conversations::new();
        let seat = a_seat();
        let mut conversation = Conversation::tail();
        let frames = [
            forge_workspace::SeatUpdate {
                seq: Some(4),
                epoch: 2,
                update: Arc::new(a_chat_for(&seat, "main row")),
            },
            forge_workspace::SeatUpdate {
                seq: Some(5),
                epoch: 2,
                update: Arc::new(a_parented_chat(&seat, "dispatch-a", "d-1", "child")),
            },
        ];
        for frame in &frames {
            held.fold_rebuilt_frame(&seat, &mut conversation, frame);
        }
        let texts: Vec<String> = conversation.messages().iter().map(said).collect();
        assert_eq!(texts, vec!["main row".to_owned()], "the rebuilt copy holds no parented frame");
        assert_eq!(conversation.watermark(), 5, "and covers the newest frame's seq");
        let snapshot = held.dispatch_snapshot(&seat, "dispatch-a").expect("stored");
        assert_eq!(snapshot.messages.len(), 1);
        assert_eq!(frame_id(&snapshot.messages[0]), Some("d-1"));
    }

    /// A main-thread assistant frame whose `Agent` call is `dispatch`.
    fn a_dispatch_start(dispatch: &str, uuid: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "assistant",
            "message": {
                "id": format!("m-{uuid}"),
                "role": "assistant",
                "model": "claude-opus-5",
                "content": [{
                    "type": "tool_use",
                    "id": dispatch,
                    "name": "Agent",
                    "input": {"prompt": "explore"},
                }],
            },
            "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
            "uuid": uuid,
        }))
        .expect("a dispatch-start assistant frame")
    }

    /// A main-thread `task_started` frame naming `dispatch` as its call.
    fn a_task_started_frame(dispatch: &str, uuid: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "task_started",
            "task_id": "t-1",
            "description": "explore",
            "uuid": uuid,
            "session_id": "s",
            "tool_use_id": dispatch,
            "task_type": "Explore",
        }))
        .expect("a task_started frame")
    }

    /// A main-thread `task_progress` frame naming `dispatch` as its call.
    fn a_task_progress_frame(dispatch: &str, uuid: &str, description: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "task_progress",
            "task_id": "t-1",
            "description": description,
            "usage": {"total_tokens": 10, "tool_uses": 1, "duration_ms": 5},
            "uuid": uuid,
            "session_id": "s",
            "tool_use_id": dispatch,
        }))
        .expect("a task_progress frame")
    }

    /// A main-thread `task_notification` frame naming `dispatch` as its call.
    fn a_task_notification_frame(dispatch: &str, uuid: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "task_notification",
            "task_id": "t-1",
            "status": "completed",
            "output_file": "/tmp/t-1.out",
            "summary": "done",
            "uuid": uuid,
            "session_id": "s",
            "tool_use_id": dispatch,
        }))
        .expect("a task_notification frame")
    }

    /// Apply one main-thread frame for `slot`.
    fn apply_main(held: &Conversations, seat: &SessionSlot, msg: Message, seq: u64) {
        held.apply(
            &SessionUpdate::ChatAppended { key: seat.clone(), msg, source: None },
            Some(seq),
        );
    }

    /// The uuid any frame carries on the wire (typed `uuid` or in extras).
    fn msg_uuid(message: &Message) -> Option<String> {
        serde_json::to_value(message)
            .ok()
            .and_then(|value| value["uuid"].as_str().map(str::to_owned))
    }

    /// **Repeated task_progress own frames coalesce to the newest**: the
    /// dispatch keeps its witness and one progress frame, so its own count
    /// and charge stay bounded however long the dispatch runs.
    #[test]
    fn repeated_task_progress_own_frames_coalesce_to_the_newest() {
        let held = Conversations::new();
        let seat = a_seat();
        held.insert(&seat, Conversation::new(vec![a_frame("asked")], 0, 0));
        let start = a_dispatch_start("dispatch-a", "call-a");
        let start_charge = dispatch_frame_charge(&start);
        apply_main(&held, &seat, start, 2);
        let mut seq = 3;
        for at in 0..200 {
            let progress =
                a_task_progress_frame("dispatch-a", &format!("p{at:04}"), &"x".repeat(200));
            apply_main(&held, &seat, progress, seq);
            seq += 1;
        }
        let newest = a_task_progress_frame("dispatch-a", "p0199", &"x".repeat(200));
        let newest_charge = dispatch_frame_charge(&newest);
        let copy_bytes = held.get(&seat).expect("held").lock().bytes();
        let snapshot = held.dispatch_snapshot(&seat, "dispatch-a").expect("dispatch stored");
        assert_eq!(snapshot.own.len(), 2, "only the witness and the newest progress stay");
        assert_eq!(msg_uuid(&snapshot.own[0]).as_deref(), Some("call-a"));
        assert_eq!(msg_uuid(&snapshot.own[1]).as_deref(), Some("p0199"));
        assert_eq!(
            held.total_bytes() - copy_bytes,
            start_charge + newest_charge,
            "the store holds only the witness and newest progress charges",
        );

        apply_main(&held, &seat, a_task_started_frame("dispatch-a", "ts-1"), seq);
        seq += 1;
        apply_main(&held, &seat, a_task_notification_frame("dispatch-a", "tn-1"), seq);
        seq += 1;
        apply_main(&held, &seat, a_task_notification_frame("dispatch-a", "tn-2"), seq);
        let snapshot = held.dispatch_snapshot(&seat, "dispatch-a").expect("dispatch stored");
        assert_eq!(snapshot.own.len(), 4, "witness plus one newest frame per kind");
        let ids: Vec<Option<String>> = snapshot.own.iter().map(|frame| msg_uuid(frame)).collect();
        assert_eq!(
            ids,
            vec![
                Some("call-a".to_owned()),
                Some("p0199".to_owned()),
                Some("ts-1".to_owned()),
                Some("tn-2".to_owned()),
            ]
        );
    }

    /// **Within a dispatch, trim drops its oldest parented frames first
    /// (marking coverage trimmed), then the oldest non-witness own frames
    /// once no parented frame is left (keeping the newest), and never the
    /// call-frame witness**, so a dispatch's charge stays inside the
    /// dispatch and seat byte caps. Parented frames go first because the
    /// sidecar can serve them again on fall-through, while the task lifecycle
    /// own frames are not in it.
    #[test]
    fn dispatch_trim_drops_oldest_own_frames_and_keeps_the_witness() {
        let held = Conversations::new();
        let seat = a_seat();
        held.insert(&seat, Conversation::new(vec![a_frame("asked")], 0, 0));
        for (msg_seq, msg) in (2..).zip([
            a_dispatch_start("dispatch-a", "call-a"),
            a_task_started_frame("dispatch-a", "ts-1"),
            a_task_progress_frame("dispatch-a", "p-1", "explore"),
            a_task_notification_frame("dispatch-a", "tn-1"),
        ]) {
            apply_main(&held, &seat, msg, msg_seq);
        }
        held.dispatch_append_with(
            &seat,
            "dispatch-a",
            &a_parented_frame("dispatch-a", "m-1", "live"),
            2,
            usize::MAX,
            usize::MAX,
        );
        let snapshot = held.dispatch_snapshot(&seat, "dispatch-a").expect("dispatch stored");
        assert_eq!(snapshot.own.len(), 2, "trim kept the witness and the newest own frame");
        let ids: Vec<Option<String>> = snapshot.own.iter().map(|frame| msg_uuid(frame)).collect();
        assert_eq!(ids, vec![Some("call-a".to_owned()), Some("tn-1".to_owned())]);
        assert!(snapshot.trimmed_older, "the parented row was dropped and marked");

        // A byte cap under even the witness keeps the witness: it is never a
        // trim victim.
        let witness_only = Conversations::new();
        witness_only.insert(&seat, Conversation::new(vec![a_frame("asked")], 0, 0));
        apply_main(&witness_only, &seat, a_dispatch_start("dispatch-b", "call-b"), 2);
        apply_main(&witness_only, &seat, a_task_started_frame("dispatch-b", "ts-b"), 3);
        witness_only.dispatch_append_with(
            &seat,
            "dispatch-b",
            &a_parented_frame("dispatch-b", "m-b", "live"),
            1,
            1,
            usize::MAX,
        );
        let snapshot = witness_only.dispatch_snapshot(&seat, "dispatch-b").expect("stored");
        assert_eq!(snapshot.own.len(), 1, "only the witness remains under a tiny byte cap");
        assert_eq!(msg_uuid(&snapshot.own[0]).as_deref(), Some("call-b"));
    }

    /// **An unwitnessed entry trimmed to empty leaves the store map** with no
    /// charge or total left behind.
    #[test]
    fn an_unwitnessed_entry_trimmed_to_empty_leaves_the_store() {
        let held = Conversations::new();
        let seat = a_seat();
        held.insert(&seat, Conversation::new(vec![a_frame("asked")], 0, 0));
        held.dispatch_append_with(
            &seat,
            "dispatch-gone",
            &a_parented_frame("dispatch-gone", "g-1", "dropped"),
            0,
            usize::MAX,
            usize::MAX,
        );
        let entries = held
            .dispatches
            .lock()
            .expect("the dispatch store")
            .get(&seat)
            .expect("the seat's store")
            .by_dispatch
            .len();
        assert_eq!(entries, 0, "a trimmed-to-empty entry leaves the map");
        let copy_bytes = held.get(&seat).expect("held").lock().bytes();
        assert_eq!(held.total_bytes() - copy_bytes, 0, "and leaves no charge behind");
    }

    /// **The per-seat ceiling reaches an entry holding only own frames** and
    /// trims its non-witness frames, never stalling on witness-only entries.
    #[test]
    fn dispatch_seat_cap_trims_own_only_entries_without_dropping_witnesses() {
        let held = Conversations::new();
        let seat = a_seat();
        held.insert(&seat, Conversation::new(vec![a_frame("asked")], 0, 0));
        let mut seq = 2;
        for dispatch in ["dispatch-a", "dispatch-b"] {
            let call_id = format!("call-{dispatch}");
            apply_main(&held, &seat, a_dispatch_start(dispatch, &call_id), seq);
            seq += 1;
            apply_main(
                &held,
                &seat,
                a_task_started_frame(dispatch, &format!("ts-{dispatch}")),
                seq,
            );
            seq += 1;
            apply_main(
                &held,
                &seat,
                a_task_progress_frame(dispatch, &format!("p-{dispatch}"), "explore"),
                seq,
            );
            seq += 1;
            apply_main(
                &held,
                &seat,
                a_task_notification_frame(dispatch, &format!("tn-{dispatch}")),
                seq,
            );
            seq += 1;
        }
        let witness_charge = dispatch_frame_charge(&a_dispatch_start("dispatch-a", "call-a"));
        let task_charge = dispatch_frame_charge(&a_task_started_frame("dispatch-a", "ts-a"));
        let seat_cap = witness_charge.saturating_mul(2).saturating_add(task_charge);
        held.dispatch_append_with(
            &seat,
            "dispatch-c",
            &a_parented_frame("dispatch-c", "m-c", "live"),
            10,
            usize::MAX,
            seat_cap,
        );
        let copy_bytes = held.get(&seat).expect("held").lock().bytes();
        assert!(
            held.total_bytes() - copy_bytes <= seat_cap,
            "the seat's dispatch charge is under its ceiling",
        );
        let mut kept_own = 0usize;
        for dispatch in ["dispatch-a", "dispatch-b"] {
            let snapshot = held.dispatch_snapshot(&seat, dispatch).expect("stored");
            kept_own += snapshot.own.len();
            let witness = format!("call-{dispatch}");
            assert_eq!(
                msg_uuid(&snapshot.own[0]).as_deref(),
                Some(witness.as_str()),
                "the witness survives on {dispatch}",
            );
        }
        assert!(
            kept_own < 8,
            "the per-seat cap trimmed non-witness own frames from the own-only entries",
        );
    }

    /// **Witness-only entries evict whole once nothing is droppable, heaviest
    /// first**, subtracting their charge from the store and the total budget;
    /// a later parented frame recreates the evicted entry unwitnessed.
    #[test]
    fn witness_only_store_entries_evict_heaviest_whole_and_recreate_unwitnessed() {
        let held = Conversations::new();
        let seat = a_seat();
        held.insert(&seat, Conversation::new(vec![a_frame("asked")], 0, 0));
        let heavy: Message = serde_json::from_value(serde_json::json!({
            "type": "assistant",
            "message": {
                "id": "m-heavy",
                "role": "assistant",
                "model": "claude-opus-5",
                "content": [{
                    "type": "tool_use",
                    "id": "dispatch-heavy",
                    "name": "Agent",
                    "input": {"prompt": "x".repeat(600)},
                }],
            },
            "session_id": "s1",
            "uuid": "call-heavy",
        }))
        .expect("the heavy call frame");
        let light = a_dispatch_start("dispatch-light", "call-light");
        let heavy_charge = dispatch_frame_charge(&heavy);
        let light_charge = dispatch_frame_charge(&light);
        assert!(heavy_charge > light_charge, "precondition: the heavy witness is heavier");
        apply_main(&held, &seat, heavy, 2);
        apply_main(&held, &seat, light, 3);
        let copy_bytes = held.get(&seat).expect("held").lock().bytes();
        assert_eq!(
            held.total_bytes() - copy_bytes,
            heavy_charge + light_charge,
            "precondition: both witness-only entries are charged",
        );

        // A zero-count trigger entry drops its own frame and then trims the
        // witness-only entries to the seat cap, keeping the lighter witness.
        held.dispatch_append_with(
            &seat,
            "trigger",
            &a_parented_frame("trigger", "t-1", "trigger"),
            0,
            usize::MAX,
            light_charge,
        );
        let copy_bytes = held.get(&seat).expect("held").lock().bytes();
        assert_eq!(
            held.total_bytes() - copy_bytes,
            light_charge,
            "the evicted entry's charge left the store and the total budget",
        );
        assert!(
            held.dispatch_snapshot(&seat, "dispatch-heavy").is_none(),
            "the heaviest witness-only entry evicted whole",
        );
        let kept =
            held.dispatch_snapshot(&seat, "dispatch-light").expect("the lighter entry stays");
        assert!(kept.witnessed_start, "the kept entry is still witnessed");
        assert_eq!(msg_uuid(&kept.own[0]).as_deref(), Some("call-light"));

        // A later parented frame recreates the evicted entry unwitnessed.
        let later = a_parented_frame("dispatch-heavy", "h-1", "after eviction");
        held.dispatch_append(&seat, "dispatch-heavy", &later);
        let rebuilt =
            held.dispatch_snapshot(&seat, "dispatch-heavy").expect("a later frame re-creates it");
        assert!(!rebuilt.witnessed_start, "the re-created entry is unwitnessed");
        assert!(rebuilt.own.is_empty(), "and carries no own frames");
        assert_eq!(rebuilt.messages.len(), 1);
        assert_eq!(frame_id(&rebuilt.messages[0]), Some("h-1"));
        let copy_bytes = held.get(&seat).expect("held").lock().bytes();
        assert_eq!(
            held.total_bytes() - copy_bytes,
            light_charge + dispatch_frame_charge(&later),
            "the re-created entry is charged beside the kept witness",
        );
    }

    /// **A repeated call frame replaces the held witness without growing the
    /// own list or the charge**: the entry still holds one witness at the
    /// same charge.
    #[test]
    fn a_repeated_witness_call_frame_replaces_the_held_one_without_growing_the_charge() {
        let held = Conversations::new();
        let seat = a_seat();
        held.insert(&seat, Conversation::new(vec![a_frame("asked")], 0, 0));
        let start = a_dispatch_start("dispatch-a", "call-a");
        let charge = dispatch_frame_charge(&start);
        apply_main(&held, &seat, start.clone(), 2);
        let one = held.dispatch_snapshot(&seat, "dispatch-a").expect("stored");
        assert_eq!(one.own.len(), 1, "the witness is held");
        assert_eq!(msg_uuid(&one.own[0]).as_deref(), Some("call-a"));
        let copy_bytes = held.get(&seat).expect("held").lock().bytes();
        assert_eq!(held.total_bytes() - copy_bytes, charge, "the witness is charged once");

        apply_main(&held, &seat, start, 3);
        let two = held.dispatch_snapshot(&seat, "dispatch-a").expect("stored");
        assert_eq!(two.own.len(), 1, "a repeated witness replaces the held one");
        assert_eq!(msg_uuid(&two.own[0]).as_deref(), Some("call-a"));
        let copy_bytes = held.get(&seat).expect("held").lock().bytes();
        assert_eq!(
            held.total_bytes() - copy_bytes,
            charge,
            "the replacement leaves the charge unchanged",
        );
    }

    /// **A dispatch's own call frame witnesses its start**, so a store that
    /// saw it is covered; a store born mid-dispatch never witnessed one.
    #[test]
    fn a_dispatch_call_frame_witnesses_its_stores_start() {
        let held = Conversations::new();
        let seat = a_seat();
        held.insert(&seat, Conversation::new(vec![a_frame("asked")], 0, 0));
        let start = SessionUpdate::ChatAppended {
            key: seat.clone(),
            msg: a_dispatch_start("dispatch-a", "call-a"),
            source: None,
        };
        held.apply(&start, Some(2));
        held.apply(&a_parented_chat(&seat, "dispatch-a", "a-1", "first a"), Some(3));
        held.apply(&a_parented_chat(&seat, "dispatch-b", "b-1", "child b"), Some(4));

        let witnessed = held.dispatch_snapshot(&seat, "dispatch-a").expect("dispatch a stored");
        assert!(witnessed.witnessed_start, "the call frame witnesses dispatch a's start");
        let unwitnessed = held.dispatch_snapshot(&seat, "dispatch-b").expect("dispatch b stored");
        assert!(!unwitnessed.witnessed_start, "dispatch b was born mid-stream");
    }

    /// **A task lifecycle frame naming a dispatch that was never opened is
    /// neither stored nor charged**: its membership is checked before the
    /// store pays to serialise or clone it.
    #[test]
    fn a_task_frame_for_an_unopened_dispatch_stores_and_charges_nothing() {
        let held = Conversations::new();
        let seat = a_seat();
        held.insert(&seat, Conversation::new(vec![a_frame("asked")], 0, 0));
        let frame: Message = serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "task_started",
            "task_id": "t-bg",
            "description": "backgrounded command",
            "uuid": "bg-1",
            "session_id": "s",
            "tool_use_id": "toolu_bash",
            "task_type": "Bash",
        }))
        .expect("a task_started frame");
        held.apply(
            &SessionUpdate::ChatAppended { key: seat.clone(), msg: frame, source: None },
            Some(2),
        );
        assert!(
            held.dispatch_snapshot(&seat, "toolu_bash").is_none(),
            "the task frame opens no dispatch entry",
        );
        assert_eq!(
            held.total_bytes(),
            held.get(&seat).expect("held").lock().bytes(),
            "and charges no store bytes beyond the copy's own row",
        );
    }

    /// **A parented Task/Agent call frame is also the nested dispatch's own
    /// call frame and witnesses its start**, while it stays a parented frame
    /// in the outer dispatch's store.
    #[test]
    fn a_parented_dispatch_call_witnesses_the_nested_dispatches_start() {
        let held = Conversations::new();
        let seat = a_seat();
        held.insert(&seat, Conversation::new(vec![a_frame("asked")], 0, 0));
        let nested = serde_json::from_value(serde_json::json!({
            "type": "assistant",
            "message": {
                "id": "m-nested-call",
                "role": "assistant",
                "model": "claude-opus-5",
                "content": [{
                    "type": "tool_use",
                    "id": "toolu_nested",
                    "name": "Agent",
                    "input": {"prompt": "nested"},
                }],
            },
            "session_id": "5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45",
            "uuid": "nested-call",
            "parent_tool_use_id": "dispatch-outer",
        }))
        .expect("a parented nested call frame");
        held.apply(
            &SessionUpdate::ChatAppended { key: seat.clone(), msg: nested, source: None },
            Some(2),
        );
        held.apply(&a_parented_chat(&seat, "toolu_nested", "n-1", "inner row"), Some(3));

        let outer = held.dispatch_snapshot(&seat, "dispatch-outer").expect("outer stored");
        assert_eq!(outer.messages.len(), 1, "the call frame belongs to the outer store too");
        assert_eq!(frame_id(&outer.messages[0]), Some("nested-call"));
        let inner = held.dispatch_snapshot(&seat, "toolu_nested").expect("nested stored");
        assert!(inner.witnessed_start, "the parented call frame witnesses the nested start");
        assert_eq!(inner.own.len(), 1, "and is the nested dispatch's own call frame");
        assert_eq!(frame_id(&inner.own[0]), Some("nested-call"));
        let inner_uuids: Vec<Option<&str>> =
            inner.messages.iter().map(|message| frame_id(message)).collect();
        assert_eq!(inner_uuids, vec![Some("n-1")], "the nested store keeps its own rows");
    }

    /// **Replace leaves the dispatch store standing for every occupant**; the
    /// fill and clear seams clear it before their replay or drop, so a
    /// replaced copy's store is rebuilt by its own seam.
    #[test]
    fn replace_leaves_the_dispatch_store_to_the_rebuilding_seam() {
        let held = Conversations::new();
        let seat = a_seat();
        let old = SessionId::from("5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45");
        let new = SessionId::from("6c2d3e4f-5061-4b72-8839-ad1e2f3a4b56");
        let mut first = Conversation::new(vec![a_frame("old copy")], 0, 0);
        first.set_occupant(Some(old.clone()));
        held.insert(&seat, first);
        held.dispatch_append(&seat, "dispatch-a", &a_parented_frame("dispatch-a", "a-1", "child"));

        let mut same = Conversation::new(vec![a_frame("rebuilt copy")], 0, 0);
        same.set_occupant(Some(old));
        held.replace(&seat, same);
        assert!(
            held.dispatch_snapshot(&seat, "dispatch-a").is_some(),
            "a same-occupant replacement keeps the store",
        );

        let mut next = Conversation::new(vec![a_frame("new occupant")], 0, 0);
        next.set_occupant(Some(new));
        held.replace(&seat, next);
        assert!(
            held.dispatch_snapshot(&seat, "dispatch-a").is_some(),
            "replace never clears the store: the rebuilding seam clears before its replay",
        );
        assert_eq!(
            held.total_bytes(),
            held.get(&seat).expect("held").lock().bytes()
                + crate::transport::conversation::dispatch_frame_charge(&a_parented_frame(
                    "dispatch-a",
                    "a-1",
                    "child"
                )),
            "and the store's charge stays in the total beside the copy",
        );
        held.dispatch_clear(&seat);
        assert!(held.dispatch_snapshot(&seat, "dispatch-a").is_none());
        assert_eq!(
            held.total_bytes(),
            held.get(&seat).expect("held").lock().bytes(),
            "the clearing seam takes the store's charge off the total",
        );
    }
}
