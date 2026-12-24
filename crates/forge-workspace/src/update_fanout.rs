//! Fan-out for the workspace's [`SessionUpdate`] stream.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::mpsc;

use forge_primitives::Message;

use crate::SessionSlot;
use crate::protocol::SessionUpdate;

/// One frame on the stream: the update, and the number the seat's own
/// counter minted for it.
///
/// **The number is what makes a miss detectable.** Every numbered frame the
/// workspace emits for a seat is numbered on that seat's counter - whichever
/// site emitted it - so a client that reads 5 and then 7 knows exactly one
/// frame went missing and can ask for it. `seq` is `None` for a frame
/// belonging to no seat and for an unsequenced frame: a take's frame and a
/// `VoiceAudio` clip carry none because a take rides the connection's
/// `dictate` subject, never a seat subscription, and a voice clip orders
/// itself by its inner clip `seq`, so neither consumes a seat number.
#[derive(Clone, Debug)]
pub struct SeatUpdate {
    pub seq: Option<u64>,
    /// The epoch of the seat's stream this frame was minted in.
    ///
    /// Bumped each time a `Connected` or `SessionReplaced` seal opens a new
    /// run, at the mint, so a frame identifies its own epoch rather than a
    /// reader inferring one from the seals it happened to observe. `0` for a
    /// frame belonging to no seat and for a take's frames.
    pub epoch: u64,
    /// **Shared rather than owned, so one delivery is one pointer.** A frame
    /// goes to every subscriber of the fleet, and each of them filters it
    /// afterwards - so a deep clone per subscriber paid for a payload most of
    /// them drop. The ring holds the same pointer.
    pub update: Arc<SessionUpdate>,
}

/// How a fill chooses the front of the window it serves.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SeatWindowFront {
    /// Serve the range asked for; the window may be short and the caller's
    /// coverage check (`frames.len() < needed`) refuses it.
    Never,
    /// Serve the range asked for, falling back to the ring's front only when
    /// that range is short.
    WhenShort,
    /// Serve from the ring's front; `None` when there is no front at or below
    /// the wanted number (the caller then seeds from the transcript).
    First,
}

/// The window one seat's fill is answered from, measured in one snapshot.
///
/// `fill_window` answers `None` only when `First` finds no usable front; every
/// other variant answers a window, and callers must compare `frames.len()`
/// against `needed` to refuse a short range.
#[derive(Clone, Debug)]
pub struct SeatFillWindow {
    /// The number the served window starts at.
    pub from: u64,
    /// The ringed frames in `from..=want`, oldest first.
    pub frames: Vec<SeatUpdate>,
    /// How many numbers in `from..=want` the window must account for,
    /// leaving out the unringed ones no window can hold.
    pub needed: u64,
}

/// Drops a seat's retained ring when the transport evicts its conversation.
///
/// **The two are one seat's retained memory, so they go together.** A seat's
/// held copy and its repair ring both hold frames for the same seat, and a
/// budget that drops one without the other leaves the seat half-evicted: a
/// cold read that finds no held copy still finds a ring, and a repair that
/// finds no ring still finds a held copy. The transport owns the budget and
/// the eviction; the workspace owns the ring, so the seam lives beside the
/// ring it drops.
pub trait ConversationEvictor: Send + Sync {
    /// Drop whatever retained memory this seat's ring holds.
    fn evict_ring(&self, slot: &SessionSlot);

    /// What all the rings weigh in total, for the budget's accounting.
    ///
    /// **The budget covers both maps, not just the held copies.** A seat's
    /// held conversation and its frame ring are one seat's retained memory;
    /// counting only the held copy would let the rings grow past the budget
    /// while the held copies stay under it.
    fn total_ring_bytes(&self) -> usize;

    /// What this seat's ring weighs, `0` for a seat with none.
    ///
    /// **What tells a victim from a byte count.** The total says the budget is
    /// over; this says which seats the overrun is in, so the eviction can drop
    /// the rings of seats that hold no copy - bytes the held map cannot trade
    /// for.
    fn ring_bytes(&self, slot: &SessionSlot) -> usize;

    /// Whether the seat's latest epoch-opening seal carried rows, which its
    /// ring cannot hold: what tells a recovery the ring cannot rebuild it.
    fn epoch_opened_with_rows(&self, slot: &SessionSlot) -> bool;
}

/// How many frames one seat's stream keeps for repair.
///
/// **Sized from the window a client is served from**, like the conversation
/// copy the transport holds: it is the stretch a repair is answered from
/// memory, and what falls past it is the transcript's own read. A ring is shed
/// whole at an occupant change - the numbers start over, so the frames before
/// one are unreachable.
const SEAT_RING: usize = crate::conversation_window::CONVERSATION_CAP;

/// The byte ceiling on one seat's ring: the same 64 MiB the conversation copy
/// beside it keeps ([`crate::conversation_window::CONVERSATION_CAP_BYTES`]),
/// charged in the same denomination - wire bytes plus the per-message overhead
/// the copy pays ([`crate::conversation_window::MESSAGE_OVERHEAD_BYTES`]), and
/// the ring frame's own envelope ([`RING_FRAME_ENVELOPE_BYTES`]).
///
/// **A ring exists to fill a copy that is behind**, so a ring allowed to weigh
/// more than the copy it repairs bounds nothing a reader feels. The count alone
/// left a released seat (a despawned thread, an orchestrator closed for the day) pinning
/// up to the full frame count for the process's life, and one
/// `FileIndexChanged` frame holds a whole tree's index: at a hundred thousand
/// files that is 15 MB per retained frame.
const SEAT_RING_BYTES: usize = crate::conversation_window::CONVERSATION_CAP_BYTES;

/// Whether the frame is kept in its seat's ring for repair.
///
/// **The frames that open or close an epoch stay out.** They carry the count
/// of the run they end - and the history the epoch hands over - so a ring that
/// kept one would report a front number the new run cannot answer for.
fn ringed(update: &SessionUpdate) -> bool {
    !matches!(
        update,
        SessionUpdate::Connected { .. }
            | SessionUpdate::SessionReplaced { .. }
            | SessionUpdate::Releasing { .. }
    )
}

/// The envelope a ringed frame carries beyond its JSON: its tag, slot, seq and
/// span.
///
/// **The one place the budget's two halves differ.** A ring holds
/// `SessionUpdate` frames rather than `Message`s, so it pays this beside the
/// fixed per-message charge the held copy pays
/// ([`crate::conversation_window::MESSAGE_OVERHEAD_BYTES`]).
const RING_FRAME_ENVELOPE_BYTES: usize = 256;

/// What a frame costs against [`SEAT_RING_BYTES`]: the bytes its own JSON
/// would write, [`RING_FRAME_ENVELOPE_BYTES`], and the fixed per-message charge
/// the held copy beside it pays
/// ([`crate::conversation_window::MESSAGE_OVERHEAD_BYTES`]). A ring and a copy
/// are one seat's retained memory, so the budget that sums them counts them in
/// one denomination.
///
/// **Measured, not hand-listed.** A walk over the fields that can grow charged
/// only the variants it named: a frame outside that list, and a field added to
/// one inside it, cost a fixed weight however large it was - so a new field
/// silently under-charged the ceiling that exists to bound memory. The count is
/// taken through a sink that keeps nothing, so the number is the memory
/// without a second copy of it.
fn frame_bytes(update: &SessionUpdate) -> usize {
    let overhead = crate::conversation_window::MESSAGE_OVERHEAD_BYTES;
    let mut count = ByteCount(0);
    match serde_json::to_writer(&mut count, update) {
        Ok(()) => count.0.saturating_add(RING_FRAME_ENVELOPE_BYTES).saturating_add(overhead),
        // A payload that cannot serialise is a defect the wire would show
        // anyway; charge it the envelope rather than nothing. **It cannot
        // happen today**: `ByteCount` returns `Ok` from every write
        // unconditionally, and no reachable `Serialize` impl returns `Err` -
        // a ringed `ChatAppended` carries a `Message`, whose impl is
        // hand-written - so this is a recorded guard rather than a live path,
        // and an arm that fired would undercount one ring, not panic the
        // fanout.
        Err(_) => RING_FRAME_ENVELOPE_BYTES.saturating_add(overhead),
    }
}

/// A `Write` that keeps the number of bytes written and nothing else.
struct ByteCount(usize);

impl std::io::Write for ByteCount {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// One frame in a seat's ring, with the weight it was charged when it was
/// minted: eviction subtracts that rather than weighing the frame again
/// under the fan-out's lock.
struct Kept {
    frame: SeatUpdate,
    bytes: usize,
}

/// Keep one unringed number, bounded to a ring's frame count - the stretch
/// beyond which no window a fill could serve reaches.
fn remember(numbers: &mut VecDeque<u64>, seq: u64, cap: usize) {
    numbers.push_back(seq);
    while numbers.len() > cap {
        numbers.pop_front();
    }
}

/// What a subscriber can do with what it is sent.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubscriberRole {
    /// Renders the workspace's prompts and answers them. The answering
    /// view's role, and the one [`UpdateFanout::send_answering`] reports
    /// on.
    ///
    /// **It no longer decides whether an ask can park.** Permission,
    /// question and tool asks park for every subscriber, and a client that
    /// attaches later reads them from `pending_asks`. The one raise the
    /// report still decides is the browser and terminal hand-off, which
    /// fails closed when no view can draw it.
    Answering,
    /// Reads the stream only - a logger, a mirror, a page with no dock. A
    /// frame reaches it the same way; only the answering send's report
    /// tells the two apart.
    Observing,
}

/// One subscriber's end of the fan-out.
///
/// **The channel is unbounded, and what bounds it instead is the connection.**
/// A bounded channel forces the sender to choose between blocking - which
/// would hold every seat's stream behind one slow reader, under this fan-out's
/// own lock - and dropping a frame, which rule 25 forbids. So the sender never
/// waits, and the receiving connection drains continuously: a socket that
/// stops accepting its frames is cut at `WRITE_BOUND` (60 s), so a subscriber
/// that keeps up holds a batch's worth and one that does not is disconnected
/// rather than queued against forever. The per-frame weight is a pointer now,
/// shared with the ring below rather than copied per subscriber.
struct Registration {
    tx: mpsc::UnboundedSender<SeatUpdate>,
    role: SubscriberRole,
}

struct Shared {
    subscribers: Vec<Registration>,
    /// Where each seat's stream has got to: the number its newest frame was
    /// minted under. Absent for a seat that has not emitted yet, and for one
    /// whose last frame opened a new epoch.
    ///
    /// **Per seat, keyed by the frame's own slot**, so a frame for one seat
    /// can neither advance another's counter nor leave a hole in it.
    sequences: HashMap<SessionSlot, u64>,
    /// Each seat's stream epoch: bumped at every `Connected` or
    /// `SessionReplaced` mint, so the seal frame and the frames after it carry
    /// the new epoch and every frame before carries the old one. Never reset:
    /// an epoch names one stream's run even after its ring is evicted.
    epochs: HashMap<SessionSlot, u64>,
    /// The newest frames each seat's stream has emitted, oldest first, for a
    /// client that read a gap in the numbers and asks for what it missed.
    ///
    /// Held here rather than on the session task because here is where every
    /// frame of the seat crosses, whichever site emitted it - and the number a
    /// repair hands back is the one minted here.
    rings: HashMap<SessionSlot, VecDeque<Kept>>,
    /// What each seat's ring weighs, beside the frames themselves, so the
    /// byte ceiling is a running total rather than a walk of the ring.
    ring_bytes: HashMap<SessionSlot, usize>,
    /// The numbers each seat has minted that the ring does NOT hold: the
    /// frames that close an epoch. A reader measuring whether a copy covers a
    /// stretch needs them, because a window can never serve them and a gap
    /// holding only one of them costs the copy nothing.
    ///
    /// **Per epoch, not per seat.** An occupant change mints from 1 again, so
    /// the numbers a seal's epoch carried are re-minted by the run after it -
    /// and the record of them goes with the ring. Bounded to a ring's frame
    /// count: a number older than that lies beyond any window a fill could
    /// serve, where the count it underwrites is a refusal rather than a hole.
    unringed: HashMap<SessionSlot, VecDeque<u64>>,
    /// The compaction count each seat's epoch opened with, and the number of
    /// every boundary minted since.
    ///
    /// **What a copy rebuilt from a window cannot count for itself.** The
    /// window holds only the boundaries after its front, so a copy built from
    /// it would report a count short by every compaction older than the
    /// window - and a copy seeded with the running total would count its own
    /// boundaries a second time as it applies them. The fanout sees each
    /// frame exactly once, at the mint, so it keeps the seal's count and each
    /// boundary's number; a rebuild asks for the count BEFORE its front and
    /// lets the applies count the rest. A seal replaces both.
    compaction_base: HashMap<SessionSlot, u32>,
    compaction_seqs: HashMap<SessionSlot, Vec<u64>>,
    /// The seats whose latest epoch-opening seal carried rows.
    ///
    /// **A seal's history is not in the ring**, so a reader filling a copy
    /// from the window cannot rebuild what the epoch opened on (#2446). An
    /// empty-history seal opens its epoch with nothing to miss, so each mint
    /// REPLACES this rather than adding to it. The value standing between an
    /// occupant change and its seal's mint is the previous seal's, which is
    /// what notices that gap.
    sealed_with_rows: HashSet<SessionSlot>,
    /// How many frames a ring keeps. [`SEAT_RING`] in production; a test
    /// drives it down so the transcript fallback is reachable without
    /// emitting thousands of frames.
    ring_cap: usize,
    /// How many bytes a ring keeps. [`SEAT_RING_BYTES`] in production; a test
    /// drives it down so the ceiling is reachable without a giant tree.
    ring_cap_bytes: usize,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            subscribers: Vec::new(),
            sequences: HashMap::new(),
            epochs: HashMap::new(),
            rings: HashMap::new(),
            ring_bytes: HashMap::new(),
            unringed: HashMap::new(),
            compaction_base: HashMap::new(),
            compaction_seqs: HashMap::new(),
            sealed_with_rows: HashSet::new(),
            ring_cap: SEAT_RING,
            ring_cap_bytes: SEAT_RING_BYTES,
        }
    }
}

impl Shared {
    /// Number `update` on its seat's counter, or leave it unnumbered when it
    /// belongs to no seat or is unsequenced (a take frame or a voice clip).
    ///
    /// **An occupant change closes its epoch.** `Connected` and
    /// `SessionReplaced` are numbered on the run they end and the seat's
    /// counter starts over, so the frame after one opens the new epoch at 1:
    /// the client learns the occupant from that frame itself and wipes to
    /// expect 1, never a gap.
    ///
    /// **One lock serializes numbering and delivery.** [`UpdateFanout::deliver`]
    /// mints and fans out under the same guard, so the numbers a seat's
    /// subscribers receive are in the order they were minted. Lifting the mint
    /// out of that guard - or fanning out around it - reorders a seat's stream
    /// against its own numbers.
    fn numbered(&mut self, update: SessionUpdate, charge: usize) -> SeatUpdate {
        // **An unsequenced frame rides unnumbered**, like a slotless one: a
        // take rides the connection's `dictate` subject and never a seat
        // subscription, so a number would leave a hole in the seat's stream
        // that no frame fills, and the frame would be kept in the seat's ring
        // for a repair to hand to a connection that did not start the take. A
        // voice clip rides the seat's subject but orders itself by its inner
        // clip `seq`, so an outer number would leave a hole any subscriber
        // that missed the clip asks to repair, and the clip would sit in the
        // ring. [`SessionUpdate::is_unsequenced`] lists the seat-bearing
        // unsequenced frames; the `slot()` branch below leaves the slotless
        // ones unnumbered, and the take family's routing is
        // [`SessionUpdate::take_initiator`]'s.
        if update.is_unsequenced() {
            return SeatUpdate { seq: None, epoch: 0, update: Arc::new(update) };
        }
        let Some(slot) = update.slot().cloned() else {
            return SeatUpdate { seq: None, epoch: 0, update: Arc::new(update) };
        };
        let seq = self.next_seq(&slot);
        let epoch_frame = !ringed(&update);
        let opening_epoch = matches!(
            &update,
            SessionUpdate::Connected { .. } | SessionUpdate::SessionReplaced { .. }
        );
        let epoch = {
            let current = self.epochs.entry(slot.clone()).or_insert(0);
            if opening_epoch {
                *current = current.saturating_add(1);
            }
            *current
        };
        if opening_epoch {
            self.sequences.remove(&slot);
            // **A new occupant starts counting again**, so the frames before
            // it belong to a stream no client holds any more - and a repair
            // that could reach into them would splice two conversations. The
            // unringed numbers are the same: the run after a seal mints them
            // again, and a stale one would cover a gap the new run opened.
            self.rings.remove(&slot);
            self.ring_bytes.remove(&slot);
            self.unringed.remove(&slot);
            // **The mark describes the LATEST seal, so each mint replaces
            // it.** Only a seal that carried rows leaves a gap the ring cannot
            // fill, and a later blank epoch must not inherit the previous
            // one's mark: its ring was cleared at this mint, so a fill holds
            // its whole history. Before the mint the value is still the
            // previous seal's, which is what notices the header-move window.
            let (carried, compactions) = match &update {
                SessionUpdate::Connected { history, compaction_count, .. }
                | SessionUpdate::SessionReplaced { history, compaction_count, .. } => {
                    (!history.is_empty(), *compaction_count)
                }
                _ => (false, 0),
            };
            if carried {
                self.sealed_with_rows.insert(slot.clone());
            } else {
                self.sealed_with_rows.remove(&slot);
            }
            // **A seal states the count its epoch opens with**, and replaces
            // the boundary numbers the previous run carried: its numbers are
            // minted again by the run after it.
            self.compaction_base.insert(slot.clone(), compactions);
            self.compaction_seqs.remove(&slot);
        } else if matches!(update, SessionUpdate::Releasing { .. }) {
            // **The counter still advances** - the frame carries a number like
            // any other, and leaving the counter behind mints that number
            // again for the frame after it, which a client reads as one
            // already drawn.
            //
            // **The ring stays.** A seat a connection re-opens after its
            // session ended is answered from its record, and that read can be
            // behind frames this release ends; shedding the ring would refuse
            // it with a hole no window could fill. It is shed at the next
            // occupant's seal, which is where the numbers start over.
            self.sequences.insert(slot.clone(), seq);
            remember(self.unringed.entry(slot.clone()).or_default(), seq, self.ring_cap);
        } else {
            self.sequences.insert(slot.clone(), seq);
            // **A boundary inside the run is remembered by its number**, so a
            // copy rebuilt from a window can be seeded with the count BEFORE
            // the window's front and let its own applies count the rest.
            if let SessionUpdate::ChatAppended { msg: Message::CompactBoundary { .. }, .. } =
                &update
            {
                self.compaction_seqs.entry(slot.clone()).or_default().push(seq);
            }
        }
        let frame = SeatUpdate { seq: Some(seq), epoch, update: Arc::new(update) };
        if !epoch_frame {
            let ring = self.rings.entry(slot.clone()).or_default();
            ring.push_back(Kept { frame: frame.clone(), bytes: charge });
            let bytes = self.ring_bytes.entry(slot).or_default();
            *bytes = bytes.saturating_add(charge);
            // Two ceilings, one cut: a giant index frame must not survive on
            // the count alone, and a long run of small frames must not survive
            // on the byte ceiling alone.
            while ring.len() > 1 && (ring.len() > self.ring_cap || *bytes > self.ring_cap_bytes) {
                let Some(old) = ring.pop_front() else {
                    break;
                };
                *bytes = bytes.saturating_sub(old.bytes);
            }
        }
        frame
    }

    /// The frames of `slot`'s ring that carry the numbers in `from..=to`,
    /// oldest first.
    fn frames_between(&self, slot: &SessionSlot, from: u64, to: u64) -> Vec<SeatUpdate> {
        self.rings
            .get(slot)
            .map(|ring| {
                ring.iter()
                    .map(|kept| &kept.frame)
                    .filter(|frame| frame.seq.is_some_and(|seq| (from..=to).contains(&seq)))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The oldest number `slot`'s ring still holds, `None` for a seat that
    /// has emitted nothing.
    fn oldest_kept(&self, slot: &SessionSlot) -> Option<u64> {
        self.rings.get(slot).and_then(|ring| ring.front()).and_then(|kept| kept.frame.seq)
    }

    /// How many of the numbers in `from..=to` on `slot`'s stream the ring
    /// holds no frame for.
    fn unringed_between(&self, slot: &SessionSlot, from: u64, to: u64) -> u64 {
        let Some(numbers) = self.unringed.get(slot) else {
            return 0;
        };
        u64::try_from(numbers.iter().filter(|number| (from..=to).contains(number)).count())
            .unwrap_or(u64::MAX)
    }

    /// The frames, unringed count and coverage of one `from..=want` range.
    fn fill_range(&self, slot: &SessionSlot, from: u64, want: u64) -> SeatFillWindow {
        let (start, count) = self.ring_span(slot, from, want);
        let frames = self.ring_frames_at(slot, start, count);
        let unringed = self.unringed_between(slot, from, want);
        let needed = want.saturating_sub(from).saturating_add(1).saturating_sub(unringed);
        SeatFillWindow { from, frames, needed }
    }

    /// The index of the first ringed frame of `slot` numbered in `from..=to`
    /// and how many of them there are, without cloning any.
    ///
    /// **One walk, not two.** Ring frames are kept in mint order (seq
    /// ascending), so the scan breaks once a frame's number passes `to`.
    fn ring_span(&self, slot: &SessionSlot, from: u64, to: u64) -> (usize, usize) {
        let Some(ring) = self.rings.get(slot) else {
            return (0, 0);
        };
        let mut start = 0;
        let mut count = 0;
        for (index, kept) in ring.iter().enumerate() {
            let Some(seq) = kept.frame.seq else {
                continue;
            };
            if seq > to {
                break;
            }
            if seq < from {
                continue;
            }
            if count == 0 {
                start = index;
            }
            count += 1;
        }
        (start, count)
    }

    /// Clones the `count` ring frames of `slot` from `start` on, oldest first,
    /// and nothing outside that slice.
    fn ring_frames_at(&self, slot: &SessionSlot, start: usize, count: usize) -> Vec<SeatUpdate> {
        let Some(ring) = self.rings.get(slot) else {
            return Vec::new();
        };
        ring.iter().skip(start).take(count).map(|kept| kept.frame.clone()).collect()
    }

    /// The fill window for `slot` ending at `want`, measured under one lock.
    ///
    /// **One snapshot, not three reads.** The ring's front and the frames
    /// above it move together when a concurrent emit trims the ring at its
    /// cap; reading the front and the frames separately can pair an old front
    /// with a trimmed ring and report a short window the ring actually holds.
    /// The range is spanned before it is sliced, so a rebuild clones the
    /// frames once.
    fn fill_window(
        &self,
        slot: &SessionSlot,
        want: u64,
        base_from: u64,
        front_use: SeatWindowFront,
    ) -> Option<SeatFillWindow> {
        let front = self.oldest_kept(slot);
        match front_use {
            SeatWindowFront::First => {
                let from = match front {
                    Some(front) if front <= want => front,
                    _ => return None,
                };
                Some(self.fill_range(slot, from, want))
            }
            SeatWindowFront::Never => Some(self.fill_range(slot, base_from, want)),
            SeatWindowFront::WhenShort => {
                let needed_base = want
                    .saturating_sub(base_from)
                    .saturating_add(1)
                    .saturating_sub(self.unringed_between(slot, base_from, want));
                let (start, len) = self.ring_span(slot, base_from, want);
                let short = u64::try_from(len).unwrap_or(u64::MAX) < needed_base;
                if short
                    && let Some(front) = front
                    && front <= want
                {
                    return Some(self.fill_range(slot, front, want));
                }
                Some(SeatFillWindow {
                    from: base_from,
                    frames: self.ring_frames_at(slot, start, len),
                    needed: needed_base,
                })
            }
        }
    }

    /// The number `slot`'s next frame will be minted under.
    ///
    /// A seat that has emitted nothing - and one whose last frame opened a new
    /// epoch - is at 1, so this never answers 0: a client reads it as the
    /// number to expect, and 0 would have it expect a frame that cannot exist.
    fn next_seq(&self, slot: &SessionSlot) -> u64 {
        self.sequences.get(slot).copied().unwrap_or(0) + 1
    }

    /// Whether `slot`'s latest epoch-opening seal carried rows.
    fn epoch_opened_with_rows(&self, slot: &SessionSlot) -> bool {
        self.sealed_with_rows.contains(slot)
    }

    /// How many times `slot`'s stream has compacted, `0` for a seat nothing
    /// has sealed in this process.
    fn compactions_of(&self, slot: &SessionSlot) -> u32 {
        let base = self.compaction_base.get(slot).copied().unwrap_or(0);
        let boundaries = self.compaction_seqs.get(slot).map_or(0, Vec::len);
        base.saturating_add(u32::try_from(boundaries).unwrap_or(u32::MAX))
    }

    /// How many times `slot`'s stream had compacted before frame `seq`.
    ///
    /// **The seed a copy rebuilt from the window starts from.** Boundaries
    /// numbered at or above `seq` are the window's own, and the copy counts
    /// those as it applies them; counting them here too is how a rebuilt copy
    /// reported one compaction more than its stream had.
    fn compactions_before(&self, slot: &SessionSlot, seq: u64) -> u32 {
        let base = self.compaction_base.get(slot).copied().unwrap_or(0);
        let boundaries = self
            .compaction_seqs
            .get(slot)
            .map_or(0, |seqs| seqs.iter().filter(|minted| **minted < seq).count());
        base.saturating_add(u32::try_from(boundaries).unwrap_or(u32::MAX))
    }
}

/// Cloneable sender half of the workspace's fan-out to its subscribers.
///
/// Every clone shares one registry. [`Self::send`] hands the update to
/// each subscriber and drops any whose receiver has gone, so the
/// registry never keeps a dead one.
#[derive(Clone, Default)]
pub(crate) struct UpdateFanout {
    shared: Arc<Mutex<Shared>>,
}

impl UpdateFanout {
    /// Mint a subscriber stream, declaring what the caller can do with
    /// it. A stream carries what is emitted after this call and nothing
    /// before it; a subscriber reads what it missed from the subject's
    /// snapshot instead.
    pub(crate) fn subscribe(&self, role: SubscriberRole) -> mpsc::UnboundedReceiver<SeatUpdate> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.shared.lock().subscribers.push(Registration { tx, role });
        rx
    }

    /// Deliver `update` to every subscriber, and report whether one took
    /// it. `false` is the "no receiver" signal the single-take channel
    /// gave, which `spawn::try_emit` and `SessionTask::emit` log on.
    ///
    /// **One update, one pointer.** The frame is wrapped once and each
    /// subscriber is handed an `Arc` clone, so the fan-out never pays a
    /// payload copy however many subscribers there are. The last subscriber
    /// is taken out of the registry to receive it directly and goes back only
    /// if it took it, which is also where a dead one leaves.
    pub(crate) fn send(&self, update: SessionUpdate) -> bool {
        self.deliver(update, None)
    }

    /// The number `slot`'s next frame will be minted under.
    ///
    /// The read behind a seat's reconnect answer: the occupant names the
    /// epoch and this names where its stream stands, so a client that has
    /// just read the seat knows exactly what to expect next.
    pub(crate) fn next_seq(&self, slot: &SessionSlot) -> u64 {
        self.shared.lock().next_seq(slot)
    }

    /// The frames of `slot`'s window numbered in `from..=to`, oldest first,
    /// for a client that read a gap in them.
    pub(crate) fn frames_between(&self, slot: &SessionSlot, from: u64, to: u64) -> Vec<SeatUpdate> {
        self.shared.lock().frames_between(slot, from, to)
    }

    /// The oldest number `slot`'s window still holds: what tells a range it
    /// can answer from memory from one it cannot.
    pub(crate) fn oldest_kept(&self, slot: &SessionSlot) -> Option<u64> {
        self.shared.lock().oldest_kept(slot)
    }

    /// How many numbers in `from..=to` on `slot`'s stream no window can hold.
    pub(crate) fn unringed_between(&self, slot: &SessionSlot, from: u64, to: u64) -> u64 {
        self.shared.lock().unringed_between(slot, from, to)
    }

    /// The fill window for `slot` ending at `want`, measured in one snapshot
    /// of the shared state.
    ///
    /// `None` is returned only when `First` finds no usable front; every other
    /// variant answers a window, and callers must compare `frames.len()`
    /// against `needed` to refuse a short range.
    pub(crate) fn fill_window(
        &self,
        slot: &SessionSlot,
        want: u64,
        base_from: u64,
        front_use: SeatWindowFront,
    ) -> Option<SeatFillWindow> {
        self.shared.lock().fill_window(slot, want, base_from, front_use)
    }

    /// Whether `slot`'s latest epoch-opening seal carried rows, which no ring
    /// holds.
    pub(crate) fn epoch_opened_with_rows(&self, slot: &SessionSlot) -> bool {
        self.shared.lock().epoch_opened_with_rows(slot)
    }

    /// How many times `slot`'s stream has compacted: what a copy rebuilt from
    /// the window reports, since the window holds only the boundaries after
    /// its front and the count must not shrink with it.
    pub(crate) fn compactions(&self, slot: &SessionSlot) -> u32 {
        self.shared.lock().compactions_of(slot)
    }

    /// How many times `slot`'s stream had compacted before frame `seq`: the
    /// count a copy rebuilt from the window seeds with, so the boundaries it
    /// applies are counted exactly once.
    pub(crate) fn compactions_before(&self, slot: &SessionSlot, seq: u64) -> u32 {
        self.shared.lock().compactions_before(slot, seq)
    }

    /// Drop everything this seat's ring holds, for a budget that evicted its
    /// held conversation.
    ///
    /// **The ring and the held copy are one seat's retained memory**, so a
    /// budget that evicts one drops both. The sequence counter stays: a
    /// client still subscribed to the seat reads the next frame by its
    /// number, and a rewind would read as a repeat and be dropped. A cold
    /// read that follows sends a seal, whose own mint resets the counter.
    pub(crate) fn evict_ring(&self, slot: &SessionSlot) {
        let mut shared = self.shared.lock();
        shared.rings.remove(slot);
        shared.ring_bytes.remove(slot);
        shared.unringed.remove(slot);
        shared.sealed_with_rows.remove(slot);
    }

    /// Drive the ring's cap down, so a test reaches the transcript fallback
    /// without emitting a window's worth of frames.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn set_ring_cap(&self, cap: usize) {
        self.shared.lock().ring_cap = cap;
    }

    /// Drive the ring's byte ceiling down, so a test reaches it with frames a
    /// fixture can build rather than with a giant tree.
    #[cfg(test)]
    pub(crate) fn set_ring_cap_bytes(&self, bytes: usize) {
        self.shared.lock().ring_cap_bytes = bytes;
    }

    /// What `slot`'s ring weighs, for the budget's accounting and the tests
    /// that pin its ceiling.
    pub(crate) fn ring_bytes(&self, slot: &SessionSlot) -> usize {
        self.shared.lock().ring_bytes.get(slot).copied().unwrap_or(0)
    }

    /// What all the rings weigh in total, for the budget's accounting.
    pub(crate) fn total_ring_bytes(&self) -> usize {
        self.shared.lock().ring_bytes.values().sum()
    }

    /// How many subscribers are attached.
    ///
    /// A test uses this to tell one subscription from another. "Did anyone
    /// receive" cannot: a listener that is always there - the socket's own
    /// fold - makes every emit land, however many views have come and gone.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn count(&self) -> usize {
        self.shared.lock().subscribers.len()
    }

    /// How many subscribers could answer a prompt. Test-only: the role decides
    /// whether a browser or terminal hand-off may raise on a subscriber, and
    /// nothing else reports it.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn answering_count(&self) -> usize {
        self.shared
            .lock()
            .subscribers
            .iter()
            .filter(|held| held.role == SubscriberRole::Answering)
            .count()
    }

    /// Deliver `update` to every subscriber, and report whether one that
    /// can ANSWER it took it.
    ///
    /// **The report is the raise's, not the ask's, wherever an ask parks.**
    /// An update emitted before anything attached reaches nobody, and that
    /// no longer ends a permission, question or tool ask: each parks until
    /// the person answers or the session goes, and a client that attaches
    /// later reads it from `pending_asks`. The report still decides the one
    /// raise that fails closed - the browser and terminal hand-off, which
    /// has no ask to hold when no view can draw it.
    pub(crate) fn send_answering(&self, update: SessionUpdate) -> bool {
        self.deliver(update, Some(SubscriberRole::Answering))
    }

    fn deliver(&self, update: SessionUpdate, required: Option<SubscriberRole>) -> bool {
        // **Weighed before the lock, and only when it is kept.** A chat
        // frame's charge is its JSON, and paying that inside the fan-out's
        // guard would serialize every seat's stream behind it; an epoch frame
        // is never ringed, and its history makes that the one serialisation
        // worth skipping. **An unsequenced frame is never ringed either** -
        // `numbered` returns it unnumbered and drops the charge - a take's
        // meter emits at 20 Hz, and a voice clip carries large PCM buffers,
        // so weighing either would be a serialisation on the hot path for
        // nothing.
        let charge =
            if ringed(&update) && !update.is_unsequenced() { frame_bytes(&update) } else { 0 };
        let mut shared = self.shared.lock();
        let update = shared.numbered(update, charge);
        let Some(tail) = shared.subscribers.pop() else {
            return false;
        };
        let counts = |role: SubscriberRole| required.is_none_or(|want| want == role);
        let mut took_it = false;
        shared.subscribers.retain(|subscriber| {
            let live = subscriber
                .tx
                .send(SeatUpdate {
                    seq: update.seq,
                    epoch: update.epoch,
                    update: Arc::clone(&update.update),
                })
                .is_ok();
            took_it |= live && counts(subscriber.role);
            live
        });
        if tail.tx.send(update).is_ok() {
            took_it |= counts(tail.role);
            shared.subscribers.push(tail);
        }
        took_it
    }
}

#[cfg(test)]
mod tests {
    use forge_primitives::SessionId;
    use forge_primitives::cloud::service_status::ServiceSeverity;
    use forge_primitives::messages::Extras;
    use forge_primitives::runtime::CurrentModel;

    use super::*;
    use crate::SessionSlot;
    use crate::protocol::NoticeSeverity;

    fn status(message: &str) -> SessionUpdate {
        SessionUpdate::ServiceStatus {
            severity: ServiceSeverity::Warning,
            message: message.to_owned(),
        }
    }

    fn seat(label: &str) -> SessionSlot {
        SessionSlot::from_str_for_test(label)
    }

    /// A frame the seat emits. Any of them will do, and this one is the
    /// cheapest to build.
    fn a_turn_ends(key: &SessionSlot) -> SessionUpdate {
        SessionUpdate::TurnComplete { key: key.clone(), terminal_reason: None }
    }

    /// The seat's occupant changing, which is the frame an epoch turns on.
    fn occupant_change(key: &SessionSlot) -> SessionUpdate {
        SessionUpdate::SessionReplaced {
            key: key.clone(),
            session_id: SessionId("a-new-occupant".to_owned()),
            cwd: "/tmp".to_owned(),
            current_model: CurrentModel::new("m", "m", "m"),
            available_models: Vec::new(),
            mode: None,
            history: Vec::new(),
            dropped: 0,
            compaction_count: 0,
        }
    }

    /// A `FileIndexChanged` of `entries` files, for the tests that drive the
    /// ring's byte ceiling: the variant that pins a whole tree per frame.
    fn a_big_index(key: &SessionSlot, entries: usize) -> SessionUpdate {
        let mut index = crate::file_index::FileIndex::default();
        for nth in 0..entries {
            let rel = format!("src/deeply/nested/module/number-{nth:04}/file-{nth:04}.rs");
            index.entries.insert(
                rel.clone(),
                crate::file_index::FileCandidate {
                    rel_path: rel.clone(),
                    rel_path_lower: rel.to_lowercase(),
                    basename_lower: rel.to_lowercase(),
                    depth: 5,
                },
            );
        }
        SessionUpdate::FileIndexChanged { key: key.clone(), index: Arc::new(index) }
    }

    /// The next frame on `who`'s stream, unread.
    fn frame(rx: &mut mpsc::UnboundedReceiver<SeatUpdate>, who: &str) -> SeatUpdate {
        rx.try_recv().unwrap_or_else(|err| {
            panic!("expected an update on the {who} subscriber's stream: {err}")
        })
    }

    /// The next frame's number, for the tests that read a seat's sequence.
    fn next_seq(rx: &mut mpsc::UnboundedReceiver<SeatUpdate>, who: &str) -> Option<u64> {
        frame(rx, who).seq
    }

    fn said(frame: SeatUpdate) -> String {
        match std::sync::Arc::unwrap_or_clone(frame.update) {
            SessionUpdate::ServiceStatus { message, .. } => message,
            other => panic!("expected the ServiceStatus envelope this test sends, got {other:?}"),
        }
    }

    fn next(rx: &mut mpsc::UnboundedReceiver<SeatUpdate>, who: &str) -> String {
        said(frame(rx, who))
    }

    /// Catches `send` delivering to only the first subscriber, which is
    /// the single-take behaviour this replaces.
    #[test]
    fn each_subscriber_receives_every_update() {
        let fanout = UpdateFanout::default();
        let mut first = fanout.subscribe(SubscriberRole::Answering);
        let mut second = fanout.subscribe(SubscriberRole::Answering);

        assert!(fanout.send(status("one")), "a subscribed fan-out delivers");

        assert_eq!(next(&mut first, "first"), "one", "the first subscriber sees the update");
        assert_eq!(
            next(&mut second, "second"),
            "one",
            "the second subscriber sees the same update"
        );
    }

    /// Catches dropping the prune in `send`, which leaves a dead sender
    /// in the registry for the life of the workspace. The dropped
    /// subscriber is subscribed FIRST, so it is not the one `send` takes
    /// out as the tail and the prune is the only thing that can remove
    /// it.
    #[test]
    fn a_subscriber_that_drops_leaves_the_fan_out() {
        let fanout = UpdateFanout::default();
        let dropped = fanout.subscribe(SubscriberRole::Answering);
        let mut kept = fanout.subscribe(SubscriberRole::Answering);
        drop(dropped);

        assert!(fanout.send(status("one")), "the live subscriber still receives");

        assert_eq!(
            fanout.shared.lock().subscribers.len(),
            1,
            "the dropped subscriber is gone from the registry",
        );
        assert_eq!(next(&mut kept, "kept"), "one", "the live subscriber still receives");
    }

    /// Catches buffering emitted updates and replaying them to the next
    /// subscriber, which hands a view a backlog it did not ask for.
    #[test]
    fn a_late_subscriber_sees_only_what_follows_it() {
        let fanout = UpdateFanout::default();
        let mut first = fanout.subscribe(SubscriberRole::Answering);
        assert!(fanout.send(status("before")), "the first subscriber receives");

        let mut late = fanout.subscribe(SubscriberRole::Answering);
        assert!(fanout.send(status("after")), "both subscribers receive");

        assert_eq!(
            next(&mut first, "first"),
            "before",
            "the first subscriber keeps its earlier update"
        );
        assert_eq!(
            next(&mut first, "first"),
            "after",
            "the first subscriber also sees the later one"
        );
        assert_eq!(next(&mut late, "late"), "after", "the late subscriber sees only the later one");
        assert!(late.try_recv().is_err(), "the late subscriber carries nothing from before it");
    }

    /// **A delivery hands out the same update, not a copy of it.** The ring
    /// and every subscriber hold one `Arc`: a payload nobody mutates is
    /// shared, and a frame a subscriber filters out costs it a pointer rather
    /// than a clone of a window.
    #[test]
    fn a_delivery_shares_one_update_with_the_ring_and_every_subscriber() {
        let fanout = UpdateFanout::default();
        let mut first = fanout.subscribe(SubscriberRole::Answering);
        let mut second = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");

        assert!(fanout.send(a_turn_ends(&seat)), "both subscribers receive it");
        let one = first.try_recv().expect("the first subscriber's frame");
        let two = second.try_recv().expect("the second subscriber's frame");
        assert!(
            Arc::ptr_eq(&one.update, &two.update),
            "the two subscribers were handed one payload, not two",
        );
        let ringed = fanout.frames_between(&seat, 1, 1);
        assert_eq!(ringed.len(), 1, "the ring kept the frame");
        assert!(
            Arc::ptr_eq(&one.update, &ringed[0].update),
            "and the ring holds the same payload rather than a second copy",
        );
    }

    /// Catches pointing a guard at `send`, which counts an observer as an
    /// answer: the update reaches the observer, but the turn that raised
    /// it would wait forever on a reply an observer never sends.
    #[test]
    fn an_observer_takes_the_update_without_answering_it() {
        let fanout = UpdateFanout::default();
        let mut observer = fanout.subscribe(SubscriberRole::Observing);

        assert!(!fanout.send_answering(status("one")), "an observer does not answer");
        assert_eq!(next(&mut observer, "observer"), "one", "the observer still sees the update");

        let mut answering = fanout.subscribe(SubscriberRole::Answering);
        assert!(fanout.send_answering(status("two")), "an answering subscriber answers");
        assert_eq!(next(&mut answering, "answering"), "two", "it sees the update too");
    }

    /// Catches `send` swallowing the no-subscriber case, which silences
    /// the "receiver is gone" diagnostics at both emit sites.
    #[test]
    fn send_without_a_subscriber_reports_nothing_delivered() {
        let fanout = UpdateFanout::default();

        assert!(!fanout.send(status("one")), "an unsubscribed fan-out delivers to nobody");
    }

    /// A seat's frames are numbered on that seat's own counter, 1 then 2.
    #[test]
    fn a_seats_frames_carry_their_own_numbers() {
        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");

        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");
        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");

        assert_eq!(next_seq(&mut rx, "seat"), Some(1), "the seat's first frame is number 1");
        assert_eq!(next_seq(&mut rx, "seat"), Some(2), "and its next is the successor");
    }

    /// An occupant change ends its epoch: the frame itself is the last of
    /// the run it closes, and the next frame opens the new epoch at 1.
    ///
    /// Catches resetting before the frame is numbered, which leaves the
    /// occupant frame carrying a number from the new epoch it opens.
    #[test]
    fn an_occupant_change_restarts_the_seats_numbers() {
        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");

        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");
        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");
        assert!(fanout.send(occupant_change(&seat)), "a subscribed fan-out delivers");

        assert_eq!(next_seq(&mut rx, "seat"), Some(1), "the seat's first frame is number 1");
        assert_eq!(next_seq(&mut rx, "seat"), Some(2), "and its next is the successor");
        assert_eq!(
            next_seq(&mut rx, "seat"),
            Some(3),
            "the occupant frame is numbered on the counter it ends",
        );

        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");
        assert_eq!(
            next_seq(&mut rx, "seat"),
            Some(1),
            "and the frame after it opens the new epoch at 1",
        );
    }

    /// The first `Connected` of a fresh seat is the same rule: the seat had
    /// no occupant to number against, so the frame closes a run of one and
    /// the epoch it opens starts at 1.
    #[test]
    fn a_fresh_connect_opens_its_epoch_at_one() {
        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");

        assert!(
            fanout.send(SessionUpdate::Connected {
                key: seat.clone(),
                session_id: SessionId("the-first-occupant".to_owned()),
                cwd: "/tmp".to_owned(),
                current_model: CurrentModel::new("m", "m", "m"),
                available_models: Vec::new(),
                mode: None,
                history: Vec::new(),
                dropped: 0,
                compaction_count: 0,
            }),
            "a subscribed fan-out delivers",
        );

        assert_eq!(next_seq(&mut rx, "seat"), Some(1), "the connect is the seat's first frame");

        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");
        assert_eq!(
            next_seq(&mut rx, "seat"),
            Some(1),
            "and the epoch it opens starts at 1, so the client wiping on it expects 1",
        );
    }

    /// A frame that belongs to no seat rides unnumbered, and numbering it
    /// would put a hole in every seat's sequence at once.
    #[test]
    fn a_frame_for_no_seat_rides_unnumbered() {
        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");

        assert!(fanout.send(status("boot")), "a subscribed fan-out delivers");
        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");

        assert_eq!(
            next_seq(&mut rx, "app-level"),
            None,
            "a workspace-level frame carries no number",
        );
        assert_eq!(
            next_seq(&mut rx, "seat"),
            Some(1),
            "and it does not advance any seat's counter",
        );
    }

    /// **A take's frame rides unnumbered too.** It is delivered on the
    /// connection's `dictate` subject, never on a seat subscription, so a seat
    /// number would be one no subscriber of that seat ever receives - a hole
    /// the client asks to repair - and the frame would sit in the seat's ring,
    /// where a repair could hand it to a connection that did not start the
    /// take.
    #[test]
    fn a_take_frame_rides_unnumbered() {
        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");

        assert!(
            fanout.send(SessionUpdate::DictateStarted {
                key: seat.clone(),
                floor_db: -50.0,
                generation: 1,
                initiator: Some(7),
            }),
            "a subscribed fan-out delivers",
        );
        assert_eq!(
            next_seq(&mut rx, "take"),
            None,
            "a take's frame is unnumbered on its seat's counter"
        );
        assert_eq!(
            fanout.shared.lock().oldest_kept(&seat),
            None,
            "nor is the take in the seat's ring for a repair to hand on",
        );

        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");
        assert_eq!(
            next_seq(&mut rx, "seat"),
            Some(1),
            "and the take did not consume the seat's first number",
        );
    }

    /// **A voice clip rides unnumbered too.** Its order is its own inner
    /// clip `seq`, not the seat's record stream: an outer seat number would
    /// leave a hole any subscriber that missed the clip asks to repair, and
    /// the clip (large PCM buffers) would sit in the seat's ring.
    #[test]
    fn a_voice_clip_rides_unnumbered() {
        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");

        assert!(
            fanout.send(SessionUpdate::VoiceAudio {
                key: seat.clone(),
                seq: 1,
                sample_rate: 24_000,
                pcm: vec![1, 2],
            }),
            "a subscribed fan-out delivers",
        );
        assert_eq!(
            next_seq(&mut rx, "voice"),
            None,
            "a voice clip is unnumbered on its seat's counter",
        );
        {
            let shared = fanout.shared.lock();
            assert!(
                !shared.rings.contains_key(&seat),
                "the clip opened no ring entry for the seat",
            );
            assert_eq!(shared.oldest_kept(&seat), None, "nor has the seat a ring frame to name");
        }
        assert_eq!(
            fanout.ring_bytes(&seat),
            0,
            "nor is the clip charged against the ring's byte ceiling",
        );
        assert!(
            fanout.frames_between(&seat, 1, 10).is_empty(),
            "a repair range never hands a clip back",
        );

        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");
        assert_eq!(
            next_seq(&mut rx, "seat"),
            Some(1),
            "and the clip did not consume the seat's first number",
        );
        assert!(
            !fanout.frames_between(&seat, 1, 1).is_empty(),
            "while the numbered frame after it is in the ring",
        );
    }

    /// **A large clip is charged nothing and leaves no ring entry under a
    /// small byte ceiling.** The clip is large enough to overrun the ceiling
    /// on its own, while the numbered frame after it opens the ring with its
    /// own bytes: the window must hold that frame and never the clip.
    #[test]
    fn a_large_voice_clip_is_uncharged_under_a_small_ring_ceiling() {
        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");
        fanout.set_ring_cap_bytes(1_000);

        assert!(
            fanout.send(SessionUpdate::VoiceAudio {
                key: seat.clone(),
                seq: 1,
                sample_rate: 24_000,
                pcm: vec![7; 1 << 19],
            }),
            "a subscribed fan-out delivers",
        );
        assert_eq!(
            next_seq(&mut rx, "clip"),
            None,
            "the large clip is unnumbered on its seat's counter",
        );
        assert_eq!(
            fanout.ring_bytes(&seat),
            0,
            "the large clip is charged no bytes against the ring ceiling",
        );
        assert!(
            !fanout.shared.lock().rings.contains_key(&seat),
            "the large clip opens no ring entry for the seat",
        );

        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");
        assert_eq!(
            next_seq(&mut rx, "seat"),
            Some(1),
            "the numbered frame after the clip takes the seat's first number",
        );
        assert!(
            fanout.ring_bytes(&seat) > 0,
            "and is charged against the ring ceiling: {} bytes",
            fanout.ring_bytes(&seat),
        );
        let shared = fanout.shared.lock();
        assert_eq!(
            shared.rings.get(&seat).map(std::collections::VecDeque::len),
            Some(1),
            "the ring holds the numbered frame alone",
        );
        assert_eq!(shared.oldest_kept(&seat), Some(1), "which is the oldest it has");
    }

    /// Two seats interleaved keep independent counters: a frame for another
    /// seat must not advance this one's.
    ///
    /// Catches one counter for the whole fan-out, which is the reading that
    /// makes a second seat's traffic look like a hole in the first's.
    #[test]
    fn two_seats_keep_independent_counters() {
        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let orchestrator = seat("orchestrator");
        let thread = seat("thread");

        assert!(fanout.send(a_turn_ends(&orchestrator)), "a subscribed fan-out delivers");
        assert!(fanout.send(a_turn_ends(&thread)), "a subscribed fan-out delivers");
        assert!(fanout.send(a_turn_ends(&orchestrator)), "a subscribed fan-out delivers");
        assert!(fanout.send(a_turn_ends(&thread)), "a subscribed fan-out delivers");

        assert_eq!(
            next_seq(&mut rx, "orchestrator"),
            Some(1),
            "the orchestrator's first frame is number 1"
        );
        assert_eq!(
            next_seq(&mut rx, "thread"),
            Some(1),
            "the thread's own run opens at 1 rather than continuing the orchestrator's",
        );
        assert_eq!(
            next_seq(&mut rx, "orchestrator"),
            Some(2),
            "the orchestrator's next is the successor"
        );
        assert_eq!(next_seq(&mut rx, "thread"), Some(2), "and so is the thread's");
    }

    /// **An occupant change leaves the ring holding only the new epoch.** The
    /// frame that OPENS an epoch carries the count of the run it ends, so a
    /// ring that kept it would report a front number the new run cannot answer
    /// for, and the old number would collide with a new one as the count climbs
    /// back to it. Repairs would fall to the transcript for frames the window
    /// still holds.
    #[test]
    fn an_occupant_change_leaves_the_ring_on_the_new_epoch_alone() {
        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");

        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");
        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");
        assert!(fanout.send(occupant_change(&seat)), "a subscribed fan-out delivers");
        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");
        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");

        assert_eq!(next_seq(&mut rx, "seat"), Some(1), "the old run's first frame");
        assert_eq!(next_seq(&mut rx, "seat"), Some(2), "and its second");
        assert_eq!(
            next_seq(&mut rx, "seat"),
            Some(3),
            "the occupant frame is numbered on the counter it ends",
        );
        assert_eq!(next_seq(&mut rx, "seat"), Some(1), "and the new epoch opens at 1");
        assert_eq!(next_seq(&mut rx, "seat"), Some(2), "counting on");

        assert_eq!(
            fanout.oldest_kept(&seat),
            Some(1),
            "the ring's front is the new epoch's first frame, not the frame that ended the old run",
        );
        assert_eq!(
            fanout.frames_between(&seat, 1, 3).iter().map(|frame| frame.seq).collect::<Vec<_>>(),
            vec![Some(1), Some(2)],
            "and a range reaches only the new count's frames",
        );
    }

    /// **A release advances the seat's counter like any other frame.** Keeping
    /// the epoch frame out of the ring is where the branch began, and leaving
    /// the counter behind with it mints the released frame's number twice: the
    /// frame after it repeats a number a client has already drawn and is
    /// skipped.
    #[test]
    fn a_release_advances_the_counter_it_is_numbered_on() {
        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");

        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");
        assert!(
            fanout.send(SessionUpdate::Releasing { key: seat.clone() }),
            "a subscribed fan-out delivers"
        );
        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");

        assert_eq!(next_seq(&mut rx, "seat"), Some(1), "the first frame");
        assert_eq!(next_seq(&mut rx, "seat"), Some(2), "the release");
        assert_eq!(
            next_seq(&mut rx, "seat"),
            Some(3),
            "and the frame after it, rather than a number minted twice",
        );
    }

    /// **The number a release is numbered under is one no ring will ever
    /// hold.** A reader measuring whether a copy covers a stretch has to leave
    /// that number out of the count, or every seat that closes reads as a copy
    /// behind its own count - ready to be repaired from a window that cannot
    /// hold the frame in question. A new epoch forgets the old release, because
    /// the numbers after a seal are minted from 1 again.
    #[test]
    fn the_release_is_the_number_the_ring_cannot_serve() {
        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");

        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");
        assert!(
            fanout.send(SessionUpdate::Releasing { key: seat.clone() }),
            "a subscribed fan-out delivers"
        );
        assert_eq!(next_seq(&mut rx, "seat"), Some(1), "the row");
        assert_eq!(next_seq(&mut rx, "seat"), Some(2), "and the release after it");

        assert_eq!(
            fanout.unringed_between(&seat, 1, 1),
            0,
            "a row the window holds is not counted among the numbers it cannot serve",
        );
        assert_eq!(
            fanout.unringed_between(&seat, 1, 2),
            1,
            "and the release beside it is, because no window can hold it",
        );

        assert!(fanout.send(occupant_change(&seat)), "a subscribed fan-out delivers");
        for _ in 0..3 {
            assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");
        }
        assert_eq!(
            fanout.unringed_between(&seat, 1, 3),
            0,
            "the new epoch mints from 1 again, so the old release's number is forgotten",
        );
    }

    /// **A release keeps the frames before it reachable.** A seat a connection
    /// re-opens after its session ended is answered from its record, and that
    /// read can be behind frames the release ends - the ring is what fills it.
    /// It is shed at the next epoch's seal, where the numbers start over, not
    /// here.
    #[test]
    fn a_release_keeps_the_frames_before_it_reachable() {
        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");

        assert!(fanout.send(a_turn_ends(&seat)), "a subscribed fan-out delivers");
        assert!(
            fanout.send(SessionUpdate::Releasing { key: seat.clone() }),
            "a subscribed fan-out delivers"
        );
        assert_eq!(next_seq(&mut rx, "seat"), Some(1), "the row");
        assert_eq!(next_seq(&mut rx, "seat"), Some(2), "and the release after it");

        assert_eq!(
            fanout.frames_between(&seat, 1, 1).iter().map(|frame| frame.seq).collect::<Vec<_>>(),
            vec![Some(1)],
            "the frame before the release is still there for a copy that is behind it",
        );
        assert_eq!(
            fanout.unringed_between(&seat, 1, 2),
            1,
            "and the release itself is still a number no window holds",
        );
    }

    /// **A released seat's ring answers its byte ceiling.** The frames before
    /// a release are kept so a re-open can fill its copy, but a seat that
    /// never gets a new occupant must not pin them for the process's life: the
    /// ceiling drops the oldest, and the newest frame survives even alone over
    /// it - the same rule the conversation window keeps for the turn it cuts
    /// inside.
    #[test]
    fn a_released_seat_keeps_only_what_its_byte_ceiling_holds() {
        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");
        // Two of these frames fit; the ceiling is what sheds them, not a
        // count a fixture had to reach.
        fanout.set_ring_cap_bytes(10_000);

        assert!(fanout.send(a_big_index(&seat, 20)), "a subscribed fan-out delivers");
        assert!(
            fanout.send(SessionUpdate::Releasing { key: seat.clone() }),
            "a subscribed fan-out delivers"
        );
        assert_eq!(next_seq(&mut rx, "seat"), Some(1), "the frame before the release");
        assert_eq!(next_seq(&mut rx, "seat"), Some(2), "and the release");

        for _ in 0..3 {
            assert!(fanout.send(a_big_index(&seat, 20)), "a subscribed fan-out delivers");
        }

        assert!(
            fanout.ring_bytes(&seat) <= 10_000,
            "the ring answers its byte ceiling: {} bytes",
            fanout.ring_bytes(&seat),
        );
        assert!(
            fanout.frames_between(&seat, 1, 1).is_empty(),
            "and the frame before the release is shed once the ring outgrows it",
        );
        assert!(
            !fanout.frames_between(&seat, 3, 5).is_empty(),
            "while the newest frames are what a repair is answered from",
        );
    }

    /// **A frame over the ceiling survives alone.** The newest frame is what a
    /// repair is answered from, so the cut stops at the last one - the same
    /// rule the conversation window keeps for the turn it cuts inside - and
    /// the ring states its true weight rather than hiding it.
    #[test]
    fn a_frame_over_the_ceiling_survives_alone() {
        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");
        fanout.set_ring_cap_bytes(10_000);

        // About 18 KB, over the ceiling on its own.
        assert!(fanout.send(a_big_index(&seat, 60)), "a subscribed fan-out delivers");
        assert_eq!(next_seq(&mut rx, "seat"), Some(1), "the frame");
        assert_eq!(
            fanout.frames_between(&seat, 1, 1).len(),
            1,
            "the newest frame survives even alone over the ceiling",
        );
        assert!(
            fanout.ring_bytes(&seat) > 10_000,
            "and the ring states its true weight: {} bytes",
            fanout.ring_bytes(&seat),
        );
    }

    /// **A call output and a card tail are charged by their payload.** Both
    /// grow with what a person reads - a command's tail, an instance's calls -
    /// and a ceiling that counted them as a frame's fixed weight would let a
    /// heavy seat pin its whole window.
    #[test]
    fn a_call_output_and_a_card_tail_are_charged_by_their_payload() {
        use forge_primitives::runtime_view::{SubagentCall, SubagentCallStatus, SubagentCard};

        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");
        let line = "x".repeat(4_000);

        assert!(
            fanout.send(SessionUpdate::CallOutput {
                key: seat.clone(),
                call_id: "tu-1".to_owned(),
                output: forge_primitives::CallOutput::Lines(vec![
                    line.clone(),
                    line.clone(),
                    line.clone(),
                ]),
            }),
            "a subscribed fan-out delivers",
        );
        assert_eq!(next_seq(&mut rx, "seat"), Some(1), "the call output");
        let output_bytes = fanout.ring_bytes(&seat);
        assert!(
            output_bytes > 12_000,
            "three 4 KB lines are charged against the ceiling: {output_bytes} bytes",
        );

        let card = SubagentCard {
            name: "an instance".to_owned(),
            dispatch_id: "tu-2".to_owned(),
            agent_type: None,
            running: true,
            failed: false,
            backgrounded: false,
            ended_at_ms: None,
            calls: 3,
            tail: (0..3)
                .map(|_| SubagentCall {
                    name: "Bash".to_owned(),
                    title: line.clone(),
                    status: SubagentCallStatus::Completed,
                })
                .collect(),
            usage: None,
        };
        assert!(
            fanout
                .send(SessionUpdate::SubagentCardsChanged { key: seat.clone(), cards: vec![card] }),
            "a subscribed fan-out delivers",
        );
        assert_eq!(next_seq(&mut rx, "seat"), Some(2), "and the cards after it");
        let both = fanout.ring_bytes(&seat);
        assert!(
            both > output_bytes + 12_000,
            "the card tail's calls are charged too: {both} bytes over the {output_bytes} before \
             it",
        );
    }

    /// **A frame is charged by its serialised size, not by a hand-listed set
    /// of fields.** `Notice` was not on the old walk, so a notice carrying ten
    /// kilobytes was charged a frame's fixed weight - the shape of failure a
    /// field added to any frame would repeat. Its own bytes are what it costs
    /// now.
    #[test]
    fn a_frame_is_charged_by_its_serialised_size() {
        let fanout = UpdateFanout::default();
        let mut rx = fanout.subscribe(SubscriberRole::Answering);
        let seat = seat("orchestrator");

        assert!(
            fanout.send(SessionUpdate::Notice {
                key: seat.clone(),
                id: "n1".to_owned(),
                severity: NoticeSeverity::Info,
                text: "x".repeat(10_000),
            }),
            "a subscribed fan-out delivers",
        );
        assert_eq!(next_seq(&mut rx, "seat"), Some(1), "the notice");
        let charged = fanout.ring_bytes(&seat);
        assert!(
            charged >= 10_000,
            "a 10 KB notice is charged its own bytes rather than a frame's weight: {charged}",
        );
    }

    /// **A ringed frame is charged its JSON, its envelope and the per-message
    /// overhead, exactly.** The ring and the held copy beside it are one
    /// seat's retained memory, so a frame the ring keeps costs the copy's
    /// fixed per-message charge plus the ring frame's own envelope - a
    /// wire-only ring charge would let a seat of small frames sit at a
    /// fraction of what it retains, the same undercount the budget had. The
    /// equality is pinned rather than bounded, so a double charge of any term
    /// fails here.
    #[test]
    fn a_ringed_frame_is_charged_its_json_envelope_and_overhead() {
        let fanout = UpdateFanout::default();
        let seat = seat("orchestrator");
        let frame = a_turn_ends(&seat);
        let json = serde_json::to_vec(&frame).expect("a frame encodes").len();

        assert!(!fanout.send(frame), "nothing has attached to take it");

        assert_eq!(
            fanout.ring_bytes(&seat),
            json + RING_FRAME_ENVELOPE_BYTES + crate::conversation_window::MESSAGE_OVERHEAD_BYTES,
            "the ring charges the frame's JSON, its {RING_FRAME_ENVELOPE_BYTES} B envelope and the \
             fixed per-message overhead, and nothing twice",
        );
    }

    /// A frame that reached nobody still takes its seat's number, so a client
    /// joining at the first subscribe has no hole at the join.
    #[test]
    fn a_frame_that_reached_nobody_still_advances_its_seats_number() {
        let fanout = UpdateFanout::default();
        let seat = seat("orchestrator");
        assert!(!fanout.send(a_turn_ends(&seat)), "nothing has attached to take it");
        assert!(!fanout.send(a_turn_ends(&seat)), "nothing has attached to take it");

        let mut first = fanout.subscribe(SubscriberRole::Answering);
        assert!(fanout.send(a_turn_ends(&seat)), "the subscriber is attached");

        assert_eq!(
            next_seq(&mut first, "first"),
            Some(3),
            "the delivered frame continues the count rather than reusing a number",
        );
    }

    /// **Evicting a seat's ring drops its frames, its weight, and nothing
    /// else.** The budget's transport hands a seat here when it evicts the
    /// held copy beside it, and a ring left behind would be half an eviction.
    #[test]
    fn evicting_a_seat_ring_drops_its_frames_and_its_weight() {
        let fanout = UpdateFanout::default();
        let key = seat("a-ring");
        fanout.send(a_turn_ends(&key));
        assert!(fanout.ring_bytes(&key) > 0, "the frame weighs on the ring");
        assert!(fanout.total_ring_bytes() >= fanout.ring_bytes(&key), "and the total counts it");
        assert_eq!(fanout.frames_between(&key, 1, 1).len(), 1, "the window holds the frame");
        fanout.evict_ring(&key);
        assert_eq!(fanout.ring_bytes(&key), 0, "the ring is gone");
        assert_eq!(fanout.total_ring_bytes(), 0, "and the total with it");
        assert!(fanout.frames_between(&key, 1, 1).is_empty(), "the window holds nothing");
        assert_eq!(
            fanout.next_seq(&key),
            2,
            "the number stays: a rewind would read as a repeat and be dropped",
        );
    }

    /// **The compaction count survives the ring it was folded from.** A copy
    /// rebuilt from a window holds only the boundaries after the window's
    /// front, so the count is the fan-out's to keep.
    #[test]
    fn the_compaction_count_survives_a_ring_eviction() {
        let fanout = UpdateFanout::default();
        let key = seat("a-compacting-seat");
        fanout.send(SessionUpdate::SessionReplaced {
            key: key.clone(),
            session_id: SessionId("an-occupant".to_owned()),
            cwd: "/tmp".to_owned(),
            current_model: CurrentModel::new("m", "m", "m"),
            available_models: Vec::new(),
            mode: None,
            history: Vec::new(),
            dropped: 0,
            compaction_count: 2,
        });
        assert_eq!(fanout.compactions(&key), 2, "the seal states the epoch's count");
        fanout.send(SessionUpdate::ChatAppended {
            key: key.clone(),
            msg: Message::CompactBoundary {
                trigger: "auto".to_owned(),
                pre_tokens: 10,
                post_tokens: Some(4),
                uuid: "c1".to_owned(),
                session_id: "an-occupant".to_owned(),
                metadata_extras: Extras::default(),
                extras: Extras::default(),
            },
            source: None,
        });
        assert_eq!(fanout.compactions(&key), 3, "a boundary after it adds one");
        assert_eq!(
            fanout.compactions_before(&key, 1),
            2,
            "a copy rebuilt from a window starting at the boundary seeds with the count before it",
        );
        assert_eq!(
            fanout.compactions_before(&key, 2),
            3,
            "and one starting after it seeds with the boundary already counted",
        );
        fanout.evict_ring(&key);
        assert_eq!(fanout.compactions(&key), 3, "and the eviction does not reset it");
    }

    /// **A held copy's fill takes the ring's front only when its own range is
    /// short**, and the front, frames and coverage come from one snapshot.
    #[test]
    fn a_fill_window_takes_the_front_only_when_the_range_is_short() {
        let fanout = UpdateFanout::default();
        let seat = seat("orchestrator");
        fanout.set_ring_cap(3);
        for _ in 0..6 {
            fanout.send(a_turn_ends(&seat));
        }
        let window = fanout
            .fill_window(&seat, 6, 1, SeatWindowFront::WhenShort)
            .expect("a short range falls back to the window's front");
        assert_eq!(window.from, 4, "the front the ring still holds");
        assert_eq!(
            window.frames.iter().map(|frame| frame.seq).collect::<Vec<_>>(),
            vec![Some(4), Some(5), Some(6)],
            "the frames from that front to the wanted number",
        );
        assert_eq!(window.needed, 3, "and the count those frames must cover");
    }

    /// **A complete requested range is served from its own base even when
    /// the ring's front sits below it.** The front is a fallback for a short
    /// range only; taking it unconditionally would hand a caller frames it did
    /// not ask for.
    #[test]
    fn a_fill_window_when_short_keeps_a_complete_range_from_its_base() {
        let fanout = UpdateFanout::default();
        let seat = seat("orchestrator");
        fanout.set_ring_cap(5);
        for _ in 0..7 {
            fanout.send(a_turn_ends(&seat));
        }
        let window = fanout
            .fill_window(&seat, 7, 4, SeatWindowFront::WhenShort)
            .expect("a complete range is answered from its base");
        assert_eq!(window.from, 4, "the range the caller asked for, not the ring's front at 3");
        assert_eq!(
            window.frames.iter().map(|frame| frame.seq).collect::<Vec<_>>(),
            vec![Some(4), Some(5), Some(6), Some(7)],
            "only the frames in the requested range",
        );
        assert_eq!(window.needed, 4, "the count the range must cover");
    }

    /// **First refuses a window the ring cannot start at**: no front at all,
    /// or a front past the number wanted.
    #[test]
    fn a_fill_window_first_refuses_without_a_usable_front() {
        let fanout = UpdateFanout::default();
        let seat = seat("orchestrator");
        assert!(
            fanout.fill_window(&seat, 1, 1, SeatWindowFront::First).is_none(),
            "a seat that emitted nothing has no front to rebuild from",
        );
        fanout.set_ring_cap(3);
        for _ in 0..6 {
            fanout.send(a_turn_ends(&seat));
        }
        assert!(
            fanout.fill_window(&seat, 3, 1, SeatWindowFront::First).is_none(),
            "a front past the wanted number cannot answer for it",
        );
        let window = fanout
            .fill_window(&seat, 6, 1, SeatWindowFront::First)
            .expect("a front within the wanted number answers");
        assert_eq!(window.from, 4, "from the ring's front");
        assert_eq!(
            window.frames.iter().map(|frame| frame.seq).collect::<Vec<_>>(),
            vec![Some(4), Some(5), Some(6)],
            "the frames from that front to the wanted number",
        );
        assert_eq!(window.needed, 3, "covering the numbers it serves");
    }

    /// **Never returns the range it was given even when the ring holds
    /// less**, leaving the coverage check to refuse the read.
    #[test]
    fn a_fill_window_never_keeps_the_given_range_when_the_ring_is_short() {
        let fanout = UpdateFanout::default();
        let seat = seat("orchestrator");
        fanout.set_ring_cap(3);
        for _ in 0..6 {
            fanout.send(a_turn_ends(&seat));
        }
        let window = fanout
            .fill_window(&seat, 6, 1, SeatWindowFront::Never)
            .expect("a never-front window is always answered");
        assert_eq!(window.from, 1, "the base range the caller asked for");
        assert_eq!(
            window.frames.iter().map(|frame| frame.seq).collect::<Vec<_>>(),
            vec![Some(4), Some(5), Some(6)],
            "only the frames the ring still holds",
        );
        assert_eq!(window.needed, 6, "and the full count the range needs");
    }
}
