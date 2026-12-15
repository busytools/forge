/**
 * One ordered stream per seat, for EVERY consumer of a connection.
 *
 * **The rule cannot live in one consumer.** A connection's frames are read by
 * the seat store (`session/live`) and by the chat fold (`chat/conversation`)
 * as two independent listeners over one message pump - and on the desktop by
 * the Rust shim's own two readers. A hole healed inside one of them leaves
 * the other applying the frames above the hole at once, so a repaired user
 * row still lands under the assistant frames that crossed it and opens a turn
 * of its own (measured live, 3 of 3). Ordering goes here: between the wire
 * and every reader, once.
 *
 * The numbers are the seat's own (see the seat-snapshot-and-sequence design):
 * each update frame carries the oldest `seq` it stands for and how many
 * numbers `span` it covers. Numbers nobody has seen are MISSING ranges; the
 * frames above them wait, a `seat_range` ask goes out per range, and once the
 * ranges are filled everything is emitted in strict sequence - repaired
 * frames back inside `seat_frames` messages (that message is the call path
 * that strips a repeat and keeps a repair from arming the follow), waiting
 * frames as the updates they were. A second hole inside the held run opens
 * its own ask: a release that stepped past an unfilled range would swallow
 * whatever fell in it (seen once live, and pinned by a unit here).
 *
 * What this layer deliberately does NOT do: drop anything. A frame behind the
 * newest number still reaches the readers (the store skips it as drawn; the
 * chat strips a repeat by row identity), and a frame carrying no number - a
 * delivery the server forged, or anything from a server older than the field -
 * passes through untouched.
 */

import { slotOf, subjectKey, type ServerMessage, type SessionUpdate } from '../protocol';
import type { SessionSlot } from '../wire/types';

/** How many frames one seat waits with before it releases them unordered. */
const HELD_CAP = 256;

/**
 * How long a hold waits for its answers before releasing the frames.
 *
 * **A hold with no answer coming must not freeze the seat.** A socket that
 * dropped mid-ask, or a range no window could fill, would otherwise wait
 * forever; the release is the fallback the readers' own rules (the store's
 * second-layer hold, the chat's row identity) already know how to take.
 */
const HELD_DEADLINE_MS = 5000;

/** One numbered frame: an update or a repaired frame, with what it covers. */
interface Frame {
  seq: number;
  span: number;
  update: SessionUpdate;
}

/** Where the stream stood when a fresh answer was asked for. */
interface Ask {
  generation: number;
  frames: number;
}

/** A range of numbers nobody has delivered or repaired yet. */
export interface Range {
  from: number;
  to: number;
}

interface StreamState {
  /** The occupant the numbers belong to, off the seal or the answer. */
  epoch: string | null;
  /**
   * Whether this connection follows the seat: a snapshot has said where its
   * stream stands.
   *
   * **Frames arrive for seats nothing here follows.** The home watch carries
   * fleet news per seat - a turn finishing, an occupant changing - numbered
   * on that seat's own stream, so holding or asking for a seat this
   * connection never opened demands a history nobody asked for: an awake
   * seat refuses the ask outright (`Some(id) != None`), which reappears on
   * the next fleet frame and loops (measured live, 2026-10-15: the client
   * asked `1..6956` with no occupant every ~30s), and a sleeping one answers
   * with its whole transcript, megabytes nobody opened. Unanchored, the
   * frames pass through in arrival order.
   */
  anchored: boolean;
  /** The next number the run owes, in strict sequence. */
  expecting: number;
  /**
   * The highest number the run has SEEN, waiting or delivered.
   *
   * **What says where the holes are.** A frame's own numbers are never
   * missing, however long it waits - only the stretch between what was last
   * seen and a frame that jumps ahead is.
   */
  seenThrough: number;
  /**
   * The next number a live anchor or fresh answer named for this epoch, or
   * `null`.
   *
   * **A snapshot answer behind the floor predates the anchor** and must not
   * rewind the anchored expectation when no ask mark judges it. It is on the
   * same next-owed `header.seq` scale as the anchor's `seq`. An adopted
   * snapshot ahead of the floor raises it. A numbered seal or a processed
   * `seat_range` refusal clears it to null; a refusal for an ask that
   * predates the anchor is spent and keeps it, and an occupant-changing
   * snapshot behind a held floor is dropped and keeps it.
   */
  floor: number | null;
  /**
   * Whether a seq-less `connected`/`session_replaced` seal passed through
   * since the last reset.
   *
   * **The parked shell strips a seal's number and folds the reset itself**, so
   * a same-epoch `restarted` snapshot behind the old anchor is still fresh
   * even when frames moved the stream after the anchor. Set by a seq-less
   * `connected`/`session_replaced` seal; cleared by `clear` (a numbered seal,
   * a seat anchor, a fresh admission, an occupant wipe, a refusal or a
   * release), and by a non-fresh snapshot adoption.
   */
  restartSeen: boolean;
  /**
   * Whether a range ask has gone out since the anchor that set `floor`.
   *
   * **A refusal arriving before any post-anchor ask answers an ask from
   * before the anchor** and is spent: it must not clear the floor or unanchor
   * the seat. Set by `open` when a range ask goes out; `clear` resets it, so
   * an anchor, seal or refusal starts false. A raised floor keeps it. This is
   * the fallback only for a gate with no shared `rangeAsks` counter; with
   * one, refusals are judged against `rangeAskBaseline`.
   */
  askedSinceAnchor: boolean;
  /**
   * The shared range-ask count at the anchor, fresh answer, adoption or
   * numbered seal that set the run, or `null` when the connection shares no
   * counter.
   *
   * **Both ordering layers ask on the same connection**, so a refusal that
   * answers an ask from either of them is told from a pre-anchor one by the
   * one count (`session/rangeAsk`). Captured by the fresh answer, numbered
   * seal, seat anchor, occupant wipe and every adopting or anchoring
   * snapshot, including one that raises the floor; reset to `null` by
   * `clear`, whose callers capture it anew when they set the run.
   */
  rangeAskBaseline: number | null;
  /** Ranges seen as holes and not yet filled, sorted and merged. */
  missing: Range[];
  /** The ranges an ask has already gone out for. */
  asked: Range[];
  /**
   * The asks spent on this seat, oldest first; an answer consumes one.
   *
   * **What tells a stale answer from a restart.** An answer can be encoded
   * before frames this gate already delivered; the mark its ask went out at
   * says whether anything arrived after it. Answers come back in ask order,
   * so the oldest mark judges the next one.
   *
   * **Marks stay across `clear`, which bumps `generation` past them**, so an
   * answer to an ask sent before a reset is refused rather than taken for the
   * new run's first anchor. An ask that will get no snapshot drops its mark
   * instead of waiting for an answer that never comes: `askLost` for one ask
   * (a refused subscribe, a failed send, a superseded ask) and `asksLost`
   * for a dropped socket.
   */
  askedAt: Ask[];
  /**
   * Bumped by every reset - a seal, an occupant change, a refused range.
   * **A mark from before one cannot judge an answer to it**: the answer is
   * counting a run that no longer exists.
   */
  generation: number;
  /**
   * Every numbered frame this seat has delivered or held, counted across
   * resets. **What says whether anything arrived after an ask**, where
   * `seenThrough` resets and so cannot.
   */
  framesSeen: number;
  /**
   * `framesSeen` at the last (re)baseline of the run, or `0` before any.
   *
   * **What says whether frames moved since the anchor or an ask.** Together
   * with the ask mark this answer consumes it decides a same-epoch
   * `restarted` snapshot: fresh when `reconciled`; or when `restarted` and
   * either the epoch changed, a seq-less parked-seal witness was seen, or
   * the consumed (oldest pending) mark is current-generation at the same
   * `framesSeen` or absent with `framesSeen === framesAtBaseline` (the seat
   * store's rule is `seen === askedAt`). A mark from an older generation -
   * its ask predates a reset - is refused fresh, as is a current-generation
   * mark whose frames have moved on; without a witness the answer yields to
   * the stale-answer judgement: no rewind, no ask.
   *
   * Set by `clear` (fresh admission, numbered seal, seat anchor, occupant
   * wipe, refusal, release), when a settled snapshot is adopted, and when a
   * snapshot anchors a previously unanchored seat; a snapshot dropped as
   * stale or behind the floor leaves it alone.
   */
  framesAtBaseline: number;
  /** Update frames seen but not yet deliverable, in arrival order. */
  waiting: Frame[];
  /** Repaired frames received but not yet delivered, in arrival order. */
  repairs: Frame[];
  /** The slot and epoch of the `seat_frames` answers the repairs came in. */
  origin: { slot: SessionSlot; epoch: string | null } | null;
  deadline: ReturnType<typeof setTimeout> | null;
}

/** What a gate needs from the connection it orders. */
export interface GateDeps {
  /** Send a range ask; `false` when the socket is not open. */
  ask: (slot: SessionSlot, epoch: string | null, from: number, to: number) => boolean;
  /** Hand messages to every consumer, in order. */
  emit: (messages: ServerMessage[]) => void;
  /**
   * Whether the connection still holds this seat.
   *
   * **A snapshot can land after its own unsubscribe.** A page that opens a
   * seat and leaves inside one round trip releases it, and the subscribe's
   * answer is already on the wire - anchoring on it would leave a seat this
   * connection no longer follows sequenced for the life of the connection,
   * reopening the whole-history ask `releaseSeat` exists to close (found in
   * review, 2026-10-15). The connection is the only one that knows.
   */
  follows: (slot: SessionSlot) => boolean;
  /**
   * The shared count of range asks sent on this connection for a seat.
   *
   * When given, a `seat_range` refusal is judged against the count captured
   * when the run was set rather than this gate's own ask flag, so an ask the
   * seat store sent counts too (`session/rangeAsk`).
   */
  rangeAsks?: (slot: SessionSlot) => number;
}

function stateOf(streams: Map<string, StreamState>, key: string): StreamState {
  let state = streams.get(key);
  if (state === undefined) {
    state = {
      epoch: null,
      anchored: false,
      expecting: 1,
      seenThrough: 0,
      floor: null,
      restartSeen: false,
      askedSinceAnchor: false,
      rangeAskBaseline: null,
      missing: [],
      asked: [],
      askedAt: [],
      generation: 0,
      framesSeen: 0,
      framesAtBaseline: 0,
      waiting: [],
      repairs: [],
      origin: null,
      deadline: null,
    };
    streams.set(key, state);
  }
  return state;
}

/** The variants that replace a seat's record: an occupant change or a wake. */
function replacer(update: SessionUpdate): Record<string, unknown> | null {
  const held = update as Record<string, unknown>;
  for (const name of ['connected', 'session_replaced']) {
    const payload = held[name];
    if (payload !== null && typeof payload === 'object') {
      return payload as Record<string, unknown>;
    }
  }
  return null;
}

/** Merge `range` into a sorted, merged list. */
export function cover(ranges: Range[], range: Range): void {
  let at = 0;
  let head = ranges[at];
  while (head !== undefined && head.to < range.from - 1) {
    at += 1;
    head = ranges[at];
  }
  let merged = { ...range };
  while (head !== undefined && head.from <= merged.to + 1) {
    merged = { from: Math.min(merged.from, head.from), to: Math.max(merged.to, head.to) };
    ranges.splice(at, 1);
    head = ranges[at];
  }
  ranges.splice(at, 0, merged);
}

/** Take `from..=to` out of a sorted, merged list: those numbers are filled. */
export function filled(ranges: Range[], from: number, to: number): void {
  const kept: Range[] = [];
  for (const range of ranges) {
    if (range.to < from || range.from > to) {
      kept.push(range);
      continue;
    }
    if (range.from < from) kept.push({ from: range.from, to: from - 1 });
    if (range.to > to) kept.push({ from: to + 1, to: range.to });
  }
  ranges.splice(0, ranges.length, ...kept);
}

/** Whether `ranges` covers `range` entirely. */
function covers(ranges: Range[], range: Range): boolean {
  return ranges.some((held) => held.from <= range.from && held.to >= range.to);
}

export class StreamGate {
  private readonly streams = new Map<string, StreamState>();

  constructor(private readonly deps: GateDeps) {}

  /**
   * One inbound message; whatever should reach the consumers now, in order.
   *
   * A message that opens a hold returns `[]` and reaches the consumers later,
   * through `emit`, when its repairs land (or the deadline fires).
   */
  inbound(message: ServerMessage): ServerMessage[] {
    switch (message.kind) {
      case 'snapshot': {
        const subject = message.subject as { session?: SessionSlot };
        if (subject?.session === undefined) return [message];
        // A snapshot for a seat this connection has let go is the tail of a
        // subscription that is already over: it passes through and anchors
        // nothing.
        if (!this.deps.follows(subject.session)) return [message];
        const key = subjectKey({ session: subject.session });
        const state = stateOf(this.streams, key);
        const wasAnchored = state.anchored;
        const header = (message.data as { header?: { session_id?: unknown; seq?: unknown } } | null)
          ?.header;
        const occupant = typeof header?.session_id === 'string' ? header.session_id : null;
        const seq = typeof header?.seq === 'number' ? header.seq : null;
        const reconciled = message.reconciled === true;
        const restarted = message.restarted === true;
        // **The mark is judged against the generation this answer was asked
        // under**, taken before the reset the answer itself may report: a
        // snapshot announcing a new occupant is still the answer to the ask
        // that produced it, while a mark from before an earlier seal is not.
        const askedIn = state.generation;
        // **A reconciled catch-up consumes no ask mark**: it is the shell's
        // own assembled record, not the answer to a connection ask, so a mark
        // still pending for a real answer stays to judge that answer. Every
        // other answer consumes one, whether or not it is adopted: answers
        // return in ask order, so the oldest mark is the one it was sent in
        // answer to.
        const mark = reconciled ? undefined : state.askedAt.shift();
        const markCurrent =
          mark === undefined || (mark.generation === askedIn && mark.frames === state.framesSeen);
        // **A same-epoch restarted answer is fresh only while no frame moved
        // since the baseline or the ask it answers.** The shell marks a
        // snapshot restarted after an explicit run reset in the folded
        // record, but a stale answer can carry the mark too; adopting one the
        // frames outran rewinds the count onto numbers the readers hold. A
        // seq-less parked seal announced the reset the anchored run missed.
        //
        // The rule mirrors the seat store's: fresh when `reconciled`; or when
        // `restarted` and either the epoch changed, a seq-less parked-seal
        // witness was seen, or the ask mark this answer consumes (the oldest
        // pending mark) is current-generation at the same `framesSeen` or
        // absent with no frame moved since the baseline
        // (`framesSeen === framesAtBaseline`; the store compares `seen ===
        // askedAt`, which it re-baselines at every read ask, anchor, seal and
        // adoption - a range ask does not move it, see live.ts's `askedAt`
        // doc). A mark from an older generation - its ask predates a reset -
        // is refused fresh, matching the refusal of an answer from before a
        // seal. A same-epoch `restarted` snapshot with frames moved
        // since the baseline or the ask it answers, an old-generation mark,
        // and no witness, yields to the stale-answer judgement below: no
        // rewind, no ask.
        const sinceBaseline = state.framesSeen === state.framesAtBaseline;
        const sinceAsk =
          mark !== undefined && mark.generation === askedIn && mark.frames === state.framesSeen;
        // **The outrun test stays for the settled-adoption guard only.**
        const outrun =
          state.framesSeen > state.framesAtBaseline && seq !== null && state.expecting > seq;
        const fresh =
          reconciled ||
          (restarted &&
            (occupant !== state.epoch ||
              state.restartSeen ||
              (markCurrent && (sinceBaseline || sinceAsk))));
        if (fresh) {
          // **A fresh answer is authority for its whole epoch and count.**
          // The desktop shell marks its catch-up snapshot `reconciled`, and
          // marks a snapshot `restarted` when its folded record saw an
          // explicit run reset (a pending `connected`/`session_replaced`
          // seal or an epoch change between snapshots). Whatever this gate
          // has seen for the seat, the answer says where the stream stands
          // now: `clear` re-baselines `framesSeen` alongside the run.
          this.clear(state);
          state.anchored = true;
          state.epoch = occupant;
          state.expecting = seq ?? 1;
          state.seenThrough = (seq ?? 1) - 1;
          state.floor = seq;
          state.rangeAskBaseline = this.baselineOf(subject.session);
          return [message];
        }
        // **A snapshot naming another occupant than the active anchor epoch
        // is a stale snapshot**, not this epoch's: the shell's replacement
        // reaches this gate marked `restarted` or `reconciled`, so an
        // unmarked answer for another occupant passes through without
        // adopting it and the anchor and floor stay (`live.ts` drops it).
        if (state.floor !== null && occupant !== state.epoch) {
          return [message];
        }
        if (occupant !== null && occupant !== state.epoch) {
          // A new occupant counts from 1 again, hold and all.
          this.clear(state);
          state.epoch = occupant;
          state.expecting = 1;
          state.seenThrough = 0;
          state.rangeAskBaseline = this.baselineOf(subject.session);
        }
        if (seq !== null && this.settled(state)) {
          // **The answer is the authority on where the stream stands**, the
          // same rule the store reads it by: a restart under the same
          // occupant counts from 1 again, and an answer that says so must
          // lower what this expects - a monotonic maximum would leave the
          // restarted run's frames reading as already drawn. A hold in
          // flight is where the answer is NOT: its ranges decide.
          //
          // **A stale answer is not the authority.** One encoded before
          // frames this gate already delivered names a number the stream has
          // passed; adopting it rewinds the count onto numbers every reader
          // holds, and the next live frame asks for them again. Only an
          // answer to an ask nothing has arrived behind may lower the count.
          // The trade runs the other way for a restart already emitting when
          // the ask went out: its low answer is refused, and its frames read
          // as already drawn.
          //
          // **An unanchored seat, or an answer with no ask behind it, adopts
          // unjudged**: nothing here has drawn a number for it to contradict.
          const judged = !wasAnchored || markCurrent;
          const behindAnchor = mark === undefined && state.floor !== null && seq < state.floor;
          // **A restarted snapshot the frames outran yields to the stale
          // judgement** instead of rewinding the count: the baseline-relative
          // outrun kept for this guard.
          const restartedOutrun = restarted && outrun;
          if (judged && !behindAnchor && !restartedOutrun) {
            state.expecting = seq;
            state.seenThrough = seq - 1;
            if (state.floor !== null && seq > state.floor) state.floor = seq;
            state.framesAtBaseline = state.framesSeen;
            state.rangeAskBaseline = this.baselineOf(subject.session);
            state.restartSeen = false;
          }
        }
        // **The snapshot is the anchor**, set only after the adoption or
        // wipe decision above: an answer refused by its ask mark must not
        // leave the seat anchored at expecting 1, which would open a phantom
        // 1..seq-1 ask on the next frame.
        if (!wasAnchored) {
          state.framesAtBaseline = state.framesSeen;
          state.rangeAskBaseline = this.baselineOf(subject.session);
        }
        state.anchored = true;
        return [message];
      }
      case 'update': {
        const slot = slotOf(message.update);
        if (slot === null) return [message];
        const key = subjectKey({ session: slot });
        const state = stateOf(this.streams, key);
        // A seat this connection has not been told the standing of: the
        // frame is news riding a coarser watch, and ordering it would ask
        // for a history nobody opened. Arrival order is what it gets.
        if (!state.anchored) return [message];

        // **A take's frame is unnumbered on its seat's counter**, so it falls
        // through the `seq === null` path below: the server leaves the family
        // unnumbered on purpose, which is what lets it ride the connection's
        // `dictate` subject without leaving a hole in the seat's run.
        const seq = typeof message.seq === 'number' ? message.seq : null;
        const seal = replacer(message.update);
        if (seal !== null && seq !== null) {
          // **Every numbered seal restarts the count, not only a new occupant.**
          // The server resets its counter for every `Connected`/`SessionReplaced`
          // whatever the id says (a restart under the same occupant counts
          // from 1 again), so this expects 1 after one - holding only on an
          // id change would read the restarted run's frames as already drawn
          // and never hold a hole in it.
          const occupant = seal['session_id'];
          this.clear(state);
          state.expecting = 1;
          state.seenThrough = 0;
          if (typeof occupant === 'string') state.epoch = occupant;
          state.rangeAskBaseline = this.baselineOf(slot);
          // The seal is the wipe signal itself: it goes out at once.
          return [message];
        }
        if (seal !== null && seq === null) {
          // **A seq-less seal is the parked shell's copy**: the shell stripped
          // its number while parked and folded the reset itself, so it passes
          // through without restarting the counter or moving the epoch. It is
          // remembered as a restart witness so a later same-epoch `restarted`
          // snapshot behind the old anchor still adopts.
          state.restartSeen = true;
        }

        if (seq === null) return [message];
        const span = typeof message.span === 'number' && message.span > 0 ? message.span : 1;
        const reach = seq + span - 1;

        if (reach < state.expecting) {
          // Already delivered as far as this run is concerned: a repeat, a
          // replay or a reorder - the readers decide what to do with it.
          return [message];
        }
        state.framesSeen += 1;
        state.waiting.push({ seq, span, update: message.update });
        if (seq > state.seenThrough + 1) {
          // A hole opens here - and one that opens while an earlier hole is
          // still unfilled gets its own ask, because a release stepping past
          // it would swallow whatever fell in it.
          this.open(state, { from: state.seenThrough + 1, to: seq - 1 }, slot);
        }
        state.seenThrough = Math.max(state.seenThrough, reach);
        // **Its own numbers are seen, so they are not missing** - a frame
        // arriving out of order can fill a range without any repair, and a
        // missing-set left holding them would block the next answer's
        // adoption and arm a deadline for nothing.
        filled(state.missing, seq, reach);
        if (state.waiting.length >= HELD_CAP) {
          this.release(state);
          return [];
        }
        const out = this.drain(state);
        this.arm(state);
        return out;
      }
      case 'seat_frames': {
        const slot = message.slot as SessionSlot | undefined;
        if (slot === undefined) return [message];
        const key = subjectKey({ session: slot });
        const state = this.streams.get(key);
        if (state === undefined || !state.anchored) return [message];
        if (this.settled(state)) {
          // **A repair that lands while nothing waits still moves the count.**
          // The frames pass through, but their numbers are seen: a later live
          // frame above them is a successor, not a hole over numbers every
          // reader already holds.
          for (const frame of message.frames) {
            const carried = frame as { seq: number; span?: unknown };
            const span = typeof carried.span === 'number' && carried.span > 0 ? carried.span : 1;
            if (carried.seq <= state.expecting && state.expecting < carried.seq + span) {
              state.framesSeen += 1;
              state.expecting = carried.seq + span;
              state.seenThrough = Math.max(state.seenThrough, carried.seq + span - 1);
            }
          }
          return [message];
        }
        state.origin = { slot, epoch: message.epoch ?? null };
        for (const frame of message.frames) {
          const carried = frame as { seq: number; span?: unknown };
          const span = typeof carried.span === 'number' && carried.span > 0 ? carried.span : 1;
          filled(state.missing, frame.seq, frame.seq + span - 1);
          // A repair for numbers already delivered - a range answered twice,
          // which the gate and the store can both ask for - has nowhere to
          // land; keeping it would hand the readers the same frame again on
          // release.
          if (frame.seq + span - 1 < state.expecting) continue;
          state.framesSeen += 1;
          state.repairs.push({ seq: frame.seq, span, update: frame.update });
        }
        const out = this.drain(state);
        this.arm(state);
        return out;
      }
      case 'seat_anchors': {
        for (const anchor of message.seats) {
          if (!this.deps.follows(anchor.slot)) continue;
          const state = stateOf(this.streams, subjectKey({ session: anchor.slot }));
          // **A parked stream starts over from the shell's folded record.**
          // The shell folded every number the page did not see while parked;
          // `anchor.seq` is that record's `header.seq` - the NEXT number the
          // seat's stream owes, one past the newest folded number - so a hold
          // in flight is not the truth any more and the next live frame
          // continues from here. `session_id: null` names no occupant yet and
          // is adopted as the epoch all the same.
          //
          // **The held frames are discarded on purpose, not dropped by rule
          // 25.** `clear` empties `waiting` and `repairs`: the shell folded
          // those frames into the record the anchor names, and the catch-up
          // snapshot rebuilds them, so releasing them here would draw the
          // same rows twice.
          this.clear(state);
          state.anchored = true;
          state.epoch = anchor.session_id;
          state.expecting = anchor.seq;
          state.seenThrough = anchor.seq - 1;
          state.floor = anchor.seq;
          state.rangeAskBaseline = this.baselineOf(anchor.slot);
        }
        return [message];
      }
      case 'error': {
        if (message.what === 'seat_range' && message.seat != null) {
          const key = subjectKey({ session: message.seat });
          const state = this.streams.get(key);
          // **A refusal that answers an ask from before the anchor is spent.**
          // No range ask has gone out since the anchor (the shared count is
          // unchanged, or no post-anchor ask flag is set), so the refusal
          // cannot be about this run: ignore it and keep the anchor and its
          // floor.
          if (state !== undefined && !this.refusalIsSpent(state, message.seat)) {
            // The numbers came from an epoch that moved on; the readers
            // re-read the seat. **Stop sequencing until a snapshot anchors
            // it** - expecting a fresh run from 1 would open a phantom
            // 1..seq-1 ask on the first frame before that answer lands.
            this.clear(state);
            // Marks from before the refusal belong to the refused epoch and
            // are void; the next snapshot is the first anchor of the new one.
            state.askedAt.length = 0;
            state.anchored = false;
            state.expecting = 1;
            state.seenThrough = 0;
          }
        }
        return [message];
      }
      default:
        return [message];
    }
  }

  /** Forget every seat: a closed connection's stream is over. */
  reset(): void {
    for (const state of this.streams.values()) this.clear(state);
    this.streams.clear();
  }

  /**
   * Forget a seat this connection has let go: its numbers stop counting, and
   * the fleet news the coarse watches still deliver for it passes through.
   *
   * **An anchor alone outlives the subscription, and that is the cost this
   * closes.** A seat a reader visited and then left keeps its anchor for the
   * life of the connection, so the next fleet-news frame for it - a turn
   * finishing in a project nobody is looking at - opens a hole and asks for
   * the whole missed stretch; the ring answers only what it still holds
   * (4,000 frames), and above that the transcript answers with a whole-file
   * read (found in review, 2026-10-15). Frames held at the moment of release
   * are handed over rather than dropped, and a later subscribe anchors the
   * seat again from its own snapshot.
   */
  releaseSeat(slot: SessionSlot): void {
    const key = subjectKey({ session: slot });
    const state = this.streams.get(key);
    if (state === undefined) return;
    this.release(state);
    this.clear(state);
    state.anchored = false;
    state.epoch = null;
    state.expecting = 1;
    state.seenThrough = 0;
    state.askedAt.length = 0;
  }

  /**
   * Record that the connection has asked this seat for a fresh answer.
   *
   * **The mark a stale answer is judged against.** The answer can be encoded
   * before frames this gate has already delivered; where the stream stood
   * when the ask went out is what says whether anything arrived after it.
   * Marks queue oldest first and each answer consumes the oldest one, so the
   * queue stays aligned with the answers that come back in ask order. A mark
   * stays across `clear`, which bumps `generation` past it.
   *
   * **The state is created here when it does not exist**, because an ask can
   * go out before the seat's first frame ever lands.
   */
  askSent(slot: SessionSlot): void {
    const state = stateOf(this.streams, subjectKey({ session: slot }));
    state.askedAt.push({ generation: state.generation, frames: state.framesSeen });
  }

  /**
   * Drop the oldest pending mark for a seat whose ask will get no snapshot: a
   * refused subscribe, a failed send, or an ask replaced by a newer one.
   *
   * **An orphan mark would misjudge the next answer.** A mark left at the
   * head of the queue judges an answer to some later ask - possibly a
   * pre-reset mark against a restarted snapshot that should adopt fresh. No
   * state is created for a seat this gate has never seen.
   */
  askLost(slot: SessionSlot): void {
    const state = this.streams.get(subjectKey({ session: slot }));
    if (state !== undefined && state.askedAt.length > 0) state.askedAt.shift();
  }

  /**
   * Drop every seat's pending marks: the socket dropped, so no answer to any
   * outstanding ask can arrive on it.
   */
  asksLost(): void {
    for (const state of this.streams.values()) state.askedAt.length = 0;
  }

  /** The shared range-ask count for `slot`, or `null` when the connection has none. */
  private baselineOf(slot: SessionSlot): number | null {
    return this.deps.rangeAsks === undefined ? null : this.deps.rangeAsks(slot);
  }

  /**
   * Whether a `seat_range` refusal answers an ask from before the anchor.
   *
   * With a shared counter (`rangeAsks`) the refusal is spent only when the
   * count is unchanged since the baseline captured when the run was set; a
   * gate with no shared counter falls back to its own post-anchor ask flag.
   */
  private refusalIsSpent(state: StreamState, slot: SessionSlot): boolean {
    if (!state.anchored) return false;
    if (this.deps.rangeAsks !== undefined) {
      return (
        state.rangeAskBaseline !== null && this.deps.rangeAsks(slot) === state.rangeAskBaseline
      );
    }
    return !state.askedSinceAnchor;
  }

  /** Whether nothing is in flight for this seat. */
  private settled(state: StreamState): boolean {
    return (
      state.missing.length === 0 &&
      state.waiting.length === 0 &&
      state.repairs.length === 0 &&
      state.deadline === null
    );
  }

  /** Record a hole and ask for it, once per range. */
  private open(state: StreamState, range: Range, slot: SessionSlot): void {
    cover(state.missing, range);
    if (covers(state.asked, range)) return;
    cover(state.asked, range);
    if (!this.deps.ask(slot, state.epoch, range.from, range.to)) {
      // No socket is open, so no answer is coming: nothing waits for one.
      this.release(state);
    } else {
      state.askedSinceAnchor = true;
    }
  }

  /**
   * Emit, in strict sequence, everything the run can now deliver.
   *
   * Repaired frames go back inside `seat_frames` messages (maximal runs of
   * consecutive repaired numbers, cut by whatever frame comes next), because
   * that message is the call path that strips a repeat and keeps a repair
   * from arming the follow; waiting frames go out as the updates they were.
   */
  private drain(state: StreamState): ServerMessage[] {
    const out: ServerMessage[] = [];
    let batch: { seq: number; update: SessionUpdate }[] = [];
    const flushBatch = (): void => {
      if (batch.length === 0 || state.origin === null) return;
      out.push({
        kind: 'seat_frames',
        slot: state.origin.slot,
        epoch: state.origin.epoch,
        frames: batch,
      } as unknown as ServerMessage);
      batch = [];
    };

    for (;;) {
      const at = state.expecting;
      const repair = state.repairs.find((frame) => frame.seq <= at && at < frame.seq + frame.span);
      if (repair !== undefined) {
        state.repairs = state.repairs.filter((frame) => frame !== repair);
        batch.push({ seq: repair.seq, update: repair.update });
        state.expecting = repair.seq + repair.span;
        continue;
      }
      const waiting = state.waiting.find((frame) => frame.seq <= at && at < frame.seq + frame.span);
      if (waiting !== undefined) {
        flushBatch();
        state.waiting = state.waiting.filter((frame) => frame !== waiting);
        out.push({
          kind: 'update',
          seq: waiting.seq,
          span: waiting.span,
          update: waiting.update,
        });
        state.expecting = Math.max(state.expecting, waiting.seq + waiting.span);
        continue;
      }
      break;
    }
    flushBatch();
    return out;
  }

  /** Renew the hold's deadline, or settle it when nothing is pending. */
  private arm(state: StreamState): void {
    if (state.deadline !== null) clearTimeout(state.deadline);
    state.deadline = null;
    if (this.settled(state)) {
      state.asked.length = 0;
      return;
    }
    // Every missing range has already been asked for (`missing` only grows
    // through `open`, which asks in the same breath), so the wait below is
    // for answers in flight rather than a pending ask.
    state.deadline = setTimeout(() => this.release(state), HELD_DEADLINE_MS);
  }

  /** Release a hold as it stands, in sequence: an answer never came. */
  private release(state: StreamState): void {
    if (state.deadline !== null) clearTimeout(state.deadline);
    state.deadline = null;
    const frames = [
      ...state.repairs.map((frame) => ({ frame, repaired: true })),
      ...state.waiting.map((frame) => ({ frame, repaired: false })),
    ].sort((a, b) => a.frame.seq - b.frame.seq);
    state.repairs.length = 0;
    state.waiting.length = 0;
    state.missing.length = 0;
    state.asked.length = 0;
    if (frames.length === 0) return;
    const out: ServerMessage[] = [];
    let batch: { seq: number; update: SessionUpdate }[] = [];
    const flushBatch = (): void => {
      if (batch.length === 0 || state.origin === null) return;
      out.push({
        kind: 'seat_frames',
        slot: state.origin.slot,
        epoch: state.origin.epoch,
        frames: batch,
      } as unknown as ServerMessage);
      batch = [];
    };
    for (const { frame, repaired } of frames) {
      if (repaired) {
        batch.push({ seq: frame.seq, update: frame.update });
      } else {
        flushBatch();
        out.push({
          kind: 'update',
          seq: frame.seq,
          span: frame.span,
          update: frame.update,
        });
      }
      state.expecting = Math.max(state.expecting, frame.seq + frame.span);
    }
    flushBatch();
    this.deps.emit(out);
  }

  private clear(state: StreamState): void {
    if (state.deadline !== null) clearTimeout(state.deadline);
    state.deadline = null;
    state.missing.length = 0;
    state.asked.length = 0;
    state.floor = null;
    state.restartSeen = false;
    state.askedSinceAnchor = false;
    state.rangeAskBaseline = null;
    state.framesAtBaseline = state.framesSeen;
    // **The marks stay, and the generation moves past them.** An answer to
    // an ask sent before the reset is still on the wire, and it must be
    // refused rather than taken for the first anchor.
    state.generation += 1;
    state.waiting.length = 0;
    state.repairs.length = 0;
    state.origin = null;
  }
}
