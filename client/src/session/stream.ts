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
 *
 * **Answers are judged by the ask id they echo.** Every subscribe and
 * `seat_range` ask has a wire ask id, minted by the transport and reported
 * here when the frame goes out (`askSent`, `rangeAskSent`) or is cancelled
 * (`askLost`, `asksLost`). A snapshot consumes the mark carrying its own ask
 * id; a mark from an older generation is a pre-reset ask and is never
 * adopted; a `seat_range` refusal is active only when its ask id is in
 * `rangeAsks` at the current generation. Run resets bump the generation and
 * follow the shared event list: a numbered `connected`/`session_replaced`
 * seal on an anchored or refused seat (a never-anchored or released seat's
 * seal passes through as fleet news without anchoring or bumping the
 * generation), a `seat_anchors` entry, a `handoff` snapshot, a fresh
 * `replacement` or `catch_up` snapshot, an adopted answer that changes the
 * occupant, an adopted answer that restarts the run, and an active
 * `seat_range` refusal.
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

/**
 * The `ask` a synthetic `seat_frames` carries, built by the gate from held
 * frames rather than answered on the wire.
 *
 * Wire ask ids are always >= 1 (the non-zero property this depends on): a
 * fresh client starts at 1 and the desktop shell continues its counter
 * across reconnects, so no wire ask mints 0; the synthetic frame carries it
 * so its id can never match a real `rangeAsks` entry.
 */
const SYNTHETIC_ASK = 0;

/** One numbered frame: an update or a repaired frame, with what it covers. */
interface Frame {
  seq: number;
  span: number;
  update: SessionUpdate;
}

/** A settled-turn delta held until the update its `seq` follows is delivered. */
interface HeldDelta {
  seq: number;
  message: ServerMessage;
}

/** Where the stream stood when a subscribe ask went out, keyed by ask id. */
interface Mark {
  ask: number;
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
  /**
   * Whether an active `seat_range` refusal reset the run without knowing
   * where the stream stands, leaving the seat unanchored until a tracked
   * fresh answer, a numbered seal, a handoff or fresh replacement/catch_up
   * snapshot, or a seat anchor re-anchors it.
   *
   * **A refused seat is not anchored by an untracked provenance-less
   * snapshot**: that is a cancelled or raced answer, and anchoring on it
   * would open range asks the seat store still freezes. A seat never
   * anchored yet is not refused and keeps its initial untracked anchor.
   */
  unanchoredByRefusal: boolean;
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
  /** Ranges seen as holes and not yet filled, sorted and merged. */
  missing: Range[];
  /** The ranges an ask has already gone out for. */
  asked: Range[];
  /**
   * The subscribe asks in flight, keyed by the wire ask id.
   *
   * **What tells a stale answer from a restart.** A mark records the
   * generation and frame count at the moment the ask went out; the answer
   * carrying its ask id consumes exactly that mark. Marks stay across
   * resets, so a mark whose generation is older than the current one is a
   * pre-reset ask and is never adopted. `askLost` drops one ask's mark (a
   * refused subscribe, a failed send, a superseded ask) and `asksLost` drops
   * every mark on a dropped socket.
   */
  marks: Mark[];
  /**
   * Bumped by every run reset - a numbered seal on an anchored or refused
   * seat (a never-anchored or released seat's seal passes through as fleet
   * news without anchoring or bumping this), a seat anchor, a handoff or
   * fresh replacement/catch-up snapshot, an occupant change, a restarting
   * answer, and an active `seat_range` refusal. **A mark from before one
   * cannot judge an answer to it**: the answer is counting a run that no
   * longer exists.
   */
  generation: number;
  /**
   * The outstanding range asks, mapped to the generation they were sent
   * under. A `seat_range` refusal is active only when its ask id is here at
   * the current generation; an answered or cancelled ask removes its entry,
   * and `asksLost` clears every entry on a dropped socket.
   */
  rangeAsks: Map<number, number>;
  /**
   * Every numbered frame this seat has delivered or held, counted across
   * resets. **What says whether anything arrived after an ask**, where
   * `seenThrough` resets and so cannot.
   */
  framesSeen: number;
  /** Update frames seen but not yet deliverable, in arrival order. */
  waiting: Frame[];
  /** Repaired frames received but not yet delivered, in arrival order. */
  repairs: Frame[];
  /**
   * Turn-end deltas whose `seq` update has not been delivered yet, in arrival
   * order. A front-end settles the rows a turn end produced, so it may not
   * overtake the update (or the frames that update awaits) it follows.
   */
  deltas: HeldDelta[];
  /** The slot and epoch of the `seat_frames` answers the repairs came in. */
  origin: { slot: SessionSlot; epoch: string | null } | null;
  /**
   * The highest number seen (a numbered frame or a `seat_frames` repair)
   * while a refusal left the gate unanchored, cleared on every run reset and
   * spent by the anchoring event that owes it. Everything above the anchoring
   * event's count is missing from the ordered stream and is asked back; an
   * answer naming a different epoch drops the count.
   */
  unanchoredSeen: number;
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
}

function stateOf(streams: Map<string, StreamState>, key: string): StreamState {
  let state = streams.get(key);
  if (state === undefined) {
    state = {
      epoch: null,
      anchored: false,
      unanchoredByRefusal: false,
      expecting: 1,
      seenThrough: 0,
      missing: [],
      asked: [],
      marks: [],
      generation: 0,
      rangeAsks: new Map(),
      framesSeen: 0,
      waiting: [],
      repairs: [],
      deltas: [],
      origin: null,
      unanchoredSeen: 0,
      deadline: null,
    };
    streams.set(key, state);
  }
  return state;
}

/** Take the pending subscribe mark carrying `ask`, if one is there. */
function takeMark(state: StreamState, ask: number | undefined): Mark | undefined {
  if (typeof ask !== 'number') return undefined;
  const at = state.marks.findIndex((mark) => mark.ask === ask);
  if (at < 0) return undefined;
  const [mark] = state.marks.splice(at, 1);
  return mark;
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
        const header = (message.data as { header?: { session_id?: unknown; seq?: unknown } } | null)
          ?.header;
        const occupant = typeof header?.session_id === 'string' ? header.session_id : null;
        const seq = typeof header?.seq === 'number' ? header.seq : null;
        const prov = message.provenance;
        // **The shell names what a snapshot is.** A handoff is the folded
        // record handed over; a fresh replacement/catch_up is the shell's own
        // current read. Each resets the run to the record's epoch and seq. A
        // stale shell answer leaves the run alone.
        if (prov?.kind === 'handoff') {
          const owed = this.unanchoredOwed(state, occupant, false);
          this.resetRun(state, occupant, seq ?? 1);
          this.oweUnanchored(state, subject.session, seq, owed);
          return [message];
        }
        if (prov?.kind === 'replacement' || prov?.kind === 'catch_up') {
          if (prov.fresh === true) {
            const owed = this.unanchoredOwed(state, occupant, false);
            this.resetRun(state, occupant, seq ?? 1);
            this.oweUnanchored(state, subject.session, seq, owed);
          }
          return [message];
        }
        // **A page answer the shell judged stale anchors nothing.** The
        // shell kept its folded record and only merged read-only slices; the
        // answer consumes its own ask but must not anchor a refused seat or
        // move the run - page frames in the gap would be asked for here while
        // the seat store is still unanchored.
        if (prov?.kind === 'page' && prov.fresh === false) {
          takeMark(state, message.ask);
          return [message];
        }
        // **The answer is matched to its ask by id.** A snapshot naming no
        // tracked ask and no provenance is a cancelled or duplicate answer: on
        // an anchored seat it is ignored, and on a never-anchored seat
        // (`!state.anchored && !state.unanchoredByRefusal`) it is the first
        // anchor (with no generation bump), while a refused seat
        // (`unanchoredByRefusal`) stays unanchored.
        const mark = takeMark(state, message.ask);
        if (mark === undefined) {
          // **An untracked provenance-less snapshot is a cancelled or raced
          // answer.** It may anchor a seat never anchored yet, but a refused
          // seat awaits a tracked fresh answer: anchoring on it would open
          // range asks the seat store still freezes.
          if (!state.anchored && !state.unanchoredByRefusal) {
            state.anchored = true;
            state.epoch = occupant ?? state.epoch;
            state.expecting = seq ?? 1;
            state.seenThrough = (seq ?? 1) - 1;
          }
          return [message];
        }
        if (mark.generation !== state.generation) {
          // Pre-reset: the ask predates a run reset and cannot judge this one.
          return [message];
        }
        if (occupant !== null && occupant !== state.epoch) {
          // A new occupant counts from 1 again, hold and all.
          this.resetRun(state, occupant, seq ?? 1);
          return [message];
        }
        if (!state.anchored) {
          const owed = this.unanchoredOwed(state, occupant, true);
          state.anchored = true;
          state.unanchoredByRefusal = false;
          state.epoch = occupant ?? state.epoch;
          state.expecting = seq ?? 1;
          state.seenThrough = (seq ?? 1) - 1;
          this.oweUnanchored(state, subject.session, seq, owed);
          return [message];
        }
        if (seq === null) return [message];
        const behind = seq <= state.seenThrough;
        const moved = mark.frames !== state.framesSeen;
        if (behind && moved) {
          // **An outrun answer is stale**: it was encoded before frames this
          // gate already delivered. Leave the count alone.
          return [message];
        }
        if (behind && !moved) {
          // **A lowering answer with nothing moved since the ask is a server
          // restart**: the same occupant counts from 1 again.
          this.resetRun(state, occupant, seq);
          return [message];
        }
        // **An answer ahead of what was seen is authority for its count.** It
        // covers every number below its seq, so the hold those numbers were
        // waiting for is cleared. Outstanding range asks stay: their entries
        // are removed when their answers or refusals land.
        this.clearHold(state);
        state.expecting = seq;
        state.seenThrough = seq - 1;
        return [message];
      }
      case 'update': {
        const slot = slotOf(message.update);
        if (slot === null) return [message];
        const key = subjectKey({ session: slot });
        const state = stateOf(this.streams, key);
        // **Every numbered seal on a sequenced seat restarts the count, not
        // only a new occupant.** The server resets its counter for every
        // `Connected`/`SessionReplaced` whatever the id says (a restart under
        // the same occupant counts from 1 again), so this expects 1 after one
        // - holding only on an id change would read the restarted run's frames
        // as already drawn and never hold a hole in it. An anchored seat and a
        // refused seat reset; a never-anchored or released seat's seal is
        // fleet news and passes through without anchoring, and its old-run
        // number is not counted into an owed stretch.
        const seq = typeof message.seq === 'number' ? message.seq : null;
        const seal = replacer(message.update);
        if (seal !== null && seq !== null) {
          if (state.anchored || state.unanchoredByRefusal) {
            const occupant = seal['session_id'];
            const next = typeof occupant === 'string' ? occupant : state.epoch;
            this.resetRun(state, next, 1);
          }
          // The seal is the wipe signal itself: it goes out at once.
          return [message];
        }
        // A seat this connection has not been told the standing of: the
        // frame is news riding a coarser watch, and ordering it would ask
        // for a history nobody opened. Arrival order is what it gets; a
        // seat a refusal left unanchored counts the highest number it saw
        // so the anchoring event can owe the stretch above its count. A
        // never-anchored seat owes nothing: its frames were news, not a run.
        if (!state.anchored) {
          if (state.unanchoredByRefusal && seq !== null) {
            const width = typeof message.span === 'number' && message.span > 0 ? message.span : 1;
            state.unanchoredSeen = Math.max(state.unanchoredSeen, seq + width - 1);
          }
          return [message];
        }

        // **A take's frame is unnumbered on its seat's counter**, so it falls
        // through the `seq === null` path below: the server leaves the family
        // unnumbered on purpose, which is what lets it ride the connection's
        // `dictate` subject without leaving a hole in the seat's run.
        // **A seq-less seal is the parked shell's copy**: the shell stripped
        // its number while parked and folded the reset itself. It resets
        // nothing here; the anchors and the hand-off carry the parked reset.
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
        this.drainDeltas(state, out);
        this.arm(state);
        return out;
      }
      case 'settled_turns': {
        const slot = message.slot as SessionSlot | undefined;
        if (slot === undefined) return [message];
        const state = this.streams.get(subjectKey({ session: slot }));
        // A seat this connection has not anchored - or never followed - is
        // unsequenced: the delta passes through in arrival order.
        if (state === undefined || !state.anchored) return [message];
        const seq = typeof message.seq === 'number' ? message.seq : null;
        if (seq === null) return [message];
        // The turn-end update this delta follows has already been delivered:
        // everything below `expecting` has gone out in strict order.
        if (seq < state.expecting) return [message];
        // Hold until that update - and every update waiting behind a hole
        // before it - has drained. `reread` deltas follow the same update and
        // wait the same way.
        state.deltas.push({ seq, message });
        if (seq > state.seenThrough + 1) {
          // The delta names a number the stream has never seen: ask for the
          // missing stretch through the number it implies, as an update above
          // a hole does (the delta carries no frame of its own for `seq`).
          const from = state.seenThrough + 1;
          state.seenThrough = seq;
          this.open(state, { from, to: seq }, slot);
        }
        this.arm(state);
        return [];
      }
      case 'seat_frames': {
        const slot = message.slot as SessionSlot | undefined;
        if (slot === undefined) return [message];
        const key = subjectKey({ session: slot });
        const state = this.streams.get(key);
        if (state !== undefined && typeof message.ask === 'number') {
          state.rangeAsks.delete(message.ask);
        }
        if (state !== undefined && !state.anchored && state.unanchoredByRefusal) {
          // **A repair seen while a refusal left the seat unanchored still
          // counts in its stream.** Its numbers count towards the stretch the
          // anchoring event owes above its count.
          for (const frame of message.frames) {
            const carried = frame as { seq?: unknown; span?: unknown };
            if (typeof carried.seq !== 'number') continue;
            const span = typeof carried.span === 'number' && carried.span > 0 ? carried.span : 1;
            state.unanchoredSeen = Math.max(state.unanchoredSeen, carried.seq + span - 1);
          }
        }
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
        this.drainDeltas(state, out);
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
          // is adopted as the epoch all the same. The held frames are
          // discarded on purpose: the shell folded them into the record the
          // anchor names, and the catch-up snapshot rebuilds them. A seat a
          // refusal left unanchored owes the stretch it saw above the anchor's
          // count when the anchor stays in its epoch.
          const owed = this.unanchoredOwed(state, anchor.session_id, false);
          this.resetRun(state, anchor.session_id, anchor.seq);
          this.oweUnanchored(state, anchor.slot, anchor.seq, owed);
        }
        return [message];
      }
      case 'error': {
        if (message.what === 'seat_range' && message.seat != null) {
          const key = subjectKey({ session: message.seat });
          const state = this.streams.get(key);
          if (state !== undefined) {
            const ask = message.ask;
            const gen = typeof ask === 'number' ? state.rangeAsks.get(ask) : undefined;
            if (typeof ask === 'number') state.rangeAsks.delete(ask);
            // **A refusal is active only for a range ask sent in this run.**
            // A refusal answering an ask from before a reset is spent: ignore
            // it and keep the run. An active refusal clears the hold and
            // leaves the seat unanchored until a tracked fresh answer, a
            // numbered seal, a handoff or fresh replacement/catch_up snapshot,
            // or a seat anchor re-anchors it.
            if (typeof ask === 'number' && gen === state.generation) {
              // An active refusal starts a new run unanchored: the hold is
              // cleared and the seat stays unsequenced until an anchoring
              // event resets it anchored again.
              this.resetRun(state, state.epoch, 1, false);
            }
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
    state.unanchoredByRefusal = false;
    state.epoch = null;
    state.expecting = 1;
    state.seenThrough = 0;
    state.unanchoredSeen = 0;
    state.marks.length = 0;
    state.rangeAsks.clear();
  }

  /**
   * Record that the connection has asked this seat for a fresh answer.
   *
   * **The mark a stale answer is judged against.** The answer can be encoded
   * before frames this gate has already delivered; where the stream stood
   * when the ask went out is what says whether anything arrived after it.
   * Marks are keyed by the wire ask id, and the answer carrying that id
   * consumes its own mark. A mark stays across resets, which bump
   * `generation` past it.
   *
   * **The state is created here when it does not exist**, because an ask can
   * go out before the seat's first frame ever lands.
   */
  askSent(slot: SessionSlot, ask: number): void {
    const state = stateOf(this.streams, subjectKey({ session: slot }));
    state.marks.push({ ask, generation: state.generation, frames: state.framesSeen });
  }

  /**
   * Drop the pending mark and range-ask entry for a seat whose ask will get
   * no answer: a refused subscribe, a failed send, or a cancelled ask.
   *
   * **An orphan mark would grow the queue, and an orphan range-ask entry
   * would make a later refusal for the cancelled ask look active.** Ask ids
   * are unique across subscribe and range asks, so one call clears both. No
   * state is created for a seat this gate has never seen.
   */
  askLost(slot: SessionSlot, ask: number): void {
    const state = this.streams.get(subjectKey({ session: slot }));
    if (state === undefined) return;
    const at = state.marks.findIndex((mark) => mark.ask === ask);
    if (at >= 0) state.marks.splice(at, 1);
    state.rangeAsks.delete(ask);
  }

  /**
   * Drop every seat's pending marks and range-ask entries: the socket
   * dropped, so no answer to any outstanding ask can arrive on it.
   */
  asksLost(): void {
    for (const state of this.streams.values()) {
      state.marks.length = 0;
      state.rangeAsks.clear();
    }
  }

  /**
   * Record that a range ask went out for this seat, under the current
   * generation.
   */
  rangeAskSent(slot: SessionSlot, ask: number): void {
    const state = stateOf(this.streams, subjectKey({ session: slot }));
    state.rangeAsks.set(ask, state.generation);
  }

  /** The seat's current generation, `0` for an unseen seat. */
  generation(slot: SessionSlot): number {
    return this.streams.get(subjectKey({ session: slot }))?.generation ?? 0;
  }

  /** Whether nothing is in flight for this seat. */
  private settled(state: StreamState): boolean {
    return (
      state.missing.length === 0 &&
      state.waiting.length === 0 &&
      state.repairs.length === 0 &&
      state.deltas.length === 0 &&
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
        ask: SYNTHETIC_ASK,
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

  /**
   * Emit every held delta whose turn-end update has now been delivered, in
   * arrival order, after whatever `drain` put in `out`.
   */
  private drainDeltas(state: StreamState, out: ServerMessage[]): void {
    if (state.deltas.length === 0) return;
    const kept: HeldDelta[] = [];
    for (const delta of state.deltas) {
      if (delta.seq < state.expecting) out.push(delta.message);
      else kept.push(delta);
    }
    state.deltas = kept;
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
    const deltas = state.deltas;
    state.deltas = [];
    // **A released delta names a number the stream has already seen**, even
    // though no update frame for it went out. Leaving `expecting` below it
    // makes the next in-order update look contiguous, open no hole, and wait
    // out a deadline of its own. Once the hold is given up, the run stands at
    // the highest number seen.
    state.expecting = Math.max(state.expecting, state.seenThrough + 1);
    if (frames.length === 0 && deltas.length === 0) return;
    const out: ServerMessage[] = [];
    let batch: { seq: number; update: SessionUpdate }[] = [];
    const flushBatch = (): void => {
      if (batch.length === 0 || state.origin === null) return;
      out.push({
        kind: 'seat_frames',
        slot: state.origin.slot,
        epoch: state.origin.epoch,
        frames: batch,
        ask: SYNTHETIC_ASK,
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
    for (const delta of deltas) out.push(delta.message);
    this.deps.emit(out);
  }

  /** Clear the hold: its deadline, ranges, held frames and origin. */
  private clearHold(state: StreamState): void {
    if (state.deadline !== null) clearTimeout(state.deadline);
    state.deadline = null;
    state.missing.length = 0;
    state.asked.length = 0;
    state.waiting.length = 0;
    state.repairs.length = 0;
    state.deltas.length = 0;
    state.origin = null;
  }

  /**
   * Start a new run for the seat: bump the generation, clear the hold, the
   * range-ask entries and the unanchored stretch tracker, and reset the count
   * to the given occupant and next number.
   *
   * **Anchored by default.** The one unanchored caller is an active
   * `seat_range` refusal: it starts a new run and leaves the seat unanchored
   * until a tracked fresh answer, a numbered seal, a handoff or fresh
   * replacement/catch_up snapshot, or a seat anchor re-anchors it, so frames
   * pass through in arrival order and open no ask.
   *
   * **Marks stay**, now from an older generation, so an answer to an ask sent
   * before the reset is refused as pre-reset. `asking`/`wanted` belong to the
   * caller in the seat store; here only the stream state moves.
   */
  private resetRun(
    state: StreamState,
    occupant: string | null,
    seq: number,
    anchored = true,
  ): void {
    this.clearHold(state);
    state.rangeAsks.clear();
    state.generation += 1;
    state.anchored = anchored;
    state.unanchoredByRefusal = !anchored;
    state.epoch = occupant;
    state.expecting = seq;
    state.seenThrough = seq - 1;
    state.unanchoredSeen = 0;
  }

  /**
   * The highest number seen while a refusal left this seat unanchored,
   * spending the tracker. `null` when the seat was anchored or the answer
   * names a different epoch - the seen frames belonged to the run the seat
   * left, and a different epoch's answer drops the count.
   *
   * `nullKeepsEpoch` is true for tracked snapshots only: a tracked header
   * naming no occupant keeps the seat's epoch. It is false for handoff, fresh
   * replacement and catch_up snapshots and for seat anchors, each of which
   * naming no occupant starts its own null epoch.
   */
  private unanchoredOwed(
    state: StreamState,
    occupant: string | null,
    nullKeepsEpoch: boolean,
  ): number | null {
    if (state.anchored || state.unanchoredSeen === 0) return null;
    const highest = state.unanchoredSeen;
    state.unanchoredSeen = 0;
    if (occupant !== null) {
      if (occupant !== state.epoch) return null;
    } else if (!nullKeepsEpoch && state.epoch !== null) {
      return null;
    }
    return highest;
  }

  /** Ask for the frames a refused seat saw above its anchoring event's count. */
  private oweUnanchored(
    state: StreamState,
    slot: SessionSlot,
    seq: number | null,
    owed: number | null,
  ): void {
    if (owed === null || seq === null || owed < seq) return;
    this.open(state, { from: seq, to: owed }, slot);
    this.arm(state);
  }

  /** Clear the hold; the generation is left to `resetRun` and the caller. */
  private clear(state: StreamState): void {
    this.clearHold(state);
  }
}
