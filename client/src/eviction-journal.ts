/**
 * The chat frames an evicted seat's stopped Chat missed, and the state it
 * carried out of its held conversation.
 *
 * A seat's Chat stops once the seat leaves the held working set
 * (`chat/conversations.ts`), and the seat's store keeps only what its two
 * readers fold (`stores.ts`) and drops its tail on a whole read or a refusal.
 * The frames a newest page cannot restore therefore need a journal of their
 * own: one is open only for an evicted seat, takes that seat's live-only
 * frames until its return drains it, and its lifetime ends with the seat.
 *
 * The journal also holds the carry a Chat snapshots at eviction: the
 * live-only state no page or store record carries - queue holds, forged rows,
 * drawn prompt ids, emptied turns, unturned frames and client-only rows - and,
 * beside it, the released prompt rows, which are page-restorable rows a
 * `connected` update released from the held forged rows and which the seed
 * page may still lack. The fresh Chat applies the carry after its seed page.
 *
 * Keyed by the connection because the frames belong to the socket that routed
 * them: a reconnect keeps the same connection object and its journal survives
 * the reconnect's whole reads, while a new connection starts its own.
 */

import { slotOf, subjectKey, type SessionUpdate } from './protocol';
import { report } from './report';
import { variantOf } from './session/apply';

/** One waiting prompt hold as it crossed eviction. */
export interface CarriedWaiting {
  uuid: string;
  since: number;
  text: string;
  source: string | null;
  mine: boolean;
}

/**
 * The state a stopped Chat carried out of its held conversation: live-only
 * state no page or store record carries, plus `released` prompt rows that a
 * page can restore but the seed may lack.
 */
export interface EvictedCarry {
  /** Queue holds still waiting for their prompt to start, with their wait details. */
  waiting: CarriedWaiting[];
  /**
   * Forged rows waiting for their prompt to start, by prompt id, so the
   * returning conversation's drain draws the forged row instead of rebuilding
   * words from the announcement.
   */
  drained: Array<{ uuid: string; message: unknown }>;
  /**
   * Prompt ids the drain drew plainly, whose frame may still arrive, so a
   * late forged frame on return is dropped rather than drawn twice.
   */
  plainDrawn: string[];
  /**
   * Turn keys the drain emptied, by the prompt id that emptied them, so the
   * returning drain refills that turn instead of opening a second row below.
   */
  emptied: Array<{ uuid: string; key: string }>;
  /**
   * Frames that arrived with no turn to join, so a returning conversation
   * can ride them on the next turn that opens.
   */
  unturned: unknown[];
  /** Client-only rows held in the turns, oldest first; no page can restore them. */
  rows: unknown[];
  /**
   * Prompt rows a `connected` update released from `drained`, oldest first.
   * They draw bare on return through the normal append path, and only when
   * the held turns do not already carry their id, because a page may restore
   * the same prompt row.
   */
  released: unknown[];
}

/** One seat's open journal: its frames and the carry taken at eviction. */
interface Journal {
  frames: SessionUpdate[];
  carry: EvictedCarry | undefined;
  overflowReported: boolean;
}

/** What a drained journal answers with. */
export interface TakenJournal {
  frames: SessionUpdate[];
  carry: EvictedCarry | undefined;
}

/** Open journals, keyed by connection and then by seat. */
const JOURNALS = new WeakMap<object, Map<string, Journal>>();

/**
 * How many entries a seat's journal or pending replay buffer keeps, and how
 * many rows each carry array (`rows` and `released`) holds, before the oldest
 * are dropped.
 *
 * A busy evicted seat can stream frames for as long as it stays evicted, and
 * the store's own ceiling is not shared: the journal holds what compaction
 * drops. The newest entries are the ones a return draws.
 */
export const JOURNAL_CAP = 500;

/**
 * How many frames `pushCapped` dropped on each connection, for tests and
 * reports. Only `pushCapped`'s own evictions count: carry-row and
 * released-row slices, and `openJournal`'s truncation of carried frames, are
 * not counted or reported here.
 */
const DROPPED = new WeakMap<object, number>();

/** The variants that carry live-only chat content and are journaled. */
const JOURNALED: readonly string[] = [
  'prompt_queued',
  'prompt_lifecycle',
  'prompt_cancel_resolved',
  'call_output',
  'connection_failed',
  'service_status',
  'turn_error',
  'notice',
  'review_activity_notice',
  'set_mode_failed',
  'set_model_failed',
];

/** The queue-hold variants a fresh process drops, as a live Chat clears them. */
const QUEUE_HOLD: readonly string[] = [
  'prompt_queued',
  'prompt_lifecycle',
  'prompt_cancel_resolved',
];

function journals(connection: object): Map<string, Journal> {
  let entries = JOURNALS.get(connection);
  if (entries === undefined) {
    entries = new Map();
    JOURNALS.set(connection, entries);
  }
  return entries;
}

/**
 * Open, or reset to, a journal for the seat.
 *
 * `carry` is the state the stopped Chat snapshotted at eviction, and `frames`
 * are frames still waiting from an earlier journal drained before its return
 * loaded; they are truncated to the newest `JOURNAL_CAP`. Both default to
 * none.
 */
export function openJournal(
  connection: object,
  seatKey: string,
  carry?: EvictedCarry,
  frames: SessionUpdate[] = [],
): void {
  journals(connection).set(seatKey, {
    frames: frames.slice(-JOURNAL_CAP),
    carry,
    overflowReported: false,
  });
}

/**
 * Drop the seat's journal entirely.
 *
 * `releaseConversation` calls it both when a seat's lifetime ends and when
 * eviction stops its Chat; eviction opens a fresh journal right after with the
 * state it captured, so clearing it there is harmless.
 */
export function clearJournal(connection: object, seatKey: string): void {
  JOURNALS.get(connection)?.delete(seatKey);
}

/** The `call_id` a call-output frame carries, or `null` for anything else. */
function callIdOf(update: SessionUpdate): string | null {
  const [name, payload] = variantOf(update);
  if (name !== 'call_output') return null;
  const id = payload['call_id'];
  return typeof id === 'string' && id !== '' ? id : null;
}

/** The episode state a capped buffer reports its first overflow once. */
export interface CappedEpisode {
  overflowReported: boolean;
}

/**
 * Append one entry to a bounded replay buffer, dropping the oldest past
 * `JOURNAL_CAP`.
 *
 * Shared by a journal and a Chat's pending replay so both bound the same way:
 * the overflow counts against the connection and is reported once per
 * episode. The pending replay buffers whichever updates arrive before its
 * load, page-restorable ones included, so the report names neither journal
 * nor live-only frames.
 */
export function pushCapped<T>(
  connection: object,
  seatKey: string,
  buffer: T[],
  frame: T,
  episode: CappedEpisode,
): void {
  buffer.push(frame);
  const over = buffer.length - JOURNAL_CAP;
  if (over <= 0) return;
  buffer.splice(0, over);
  DROPPED.set(connection, (DROPPED.get(connection) ?? 0) + over);
  // One report per episode: a keyless status broadcast would otherwise
  // report once per frame per evicted seat.
  if (episode.overflowReported) return;
  episode.overflowReported = true;
  report('a bounded live replay buffer dropped its oldest entries at its cap', {
    seat: seatKey,
    dropped: over,
  });
}

/** One frame into a journal, bounded by the cap so the newest stay. */
function append(
  connection: object,
  seatKey: string,
  journal: Journal,
  update: SessionUpdate,
): void {
  pushCapped(connection, seatKey, journal.frames, update, journal);
}

/**
 * Journal one routed update for the seats it belongs to: only live-only frames
 * are kept, and only for a seat whose journal is open.
 *
 * A slotted frame goes to that seat's journal; a keyless `service_status` goes
 * to every open journal, as every live Chat draws it. A `session_replaced`
 * resets an open journal empty and a `connected` drops its pending queue holds
 * and moves any carried drained rows into the released rows, as a live Chat
 * does. Everything else is page-restorable or not conversation, so it is not
 * journaled.
 */
export function journalUpdate(connection: object, update: SessionUpdate): void {
  const entries = JOURNALS.get(connection);
  if (entries === undefined || entries.size === 0) return;
  const [variant] = variantOf(update);
  if (variant === null) return;
  if (variant === 'session_replaced') {
    const slot = slotOf(update);
    if (slot === null) return;
    const key = subjectKey({ session: slot });
    if (entries.has(key)) {
      entries.set(key, { frames: [], carry: undefined, overflowReported: false });
    }
    return;
  }
  if (variant === 'connected') {
    const slot = slotOf(update);
    if (slot === null) return;
    const key = subjectKey({ session: slot });
    const journal = entries.get(key);
    if (journal === undefined) return;
    journal.frames = journal.frames.filter(
      (frame) => !QUEUE_HOLD.includes(variantOf(frame)[0] ?? ''),
    );
    if (journal.carry !== undefined) {
      // A live Chat's connected draws every held row bare, so a drained row
      // moves to the released rows rather than vanishing with the queue.
      const released = [
        ...journal.carry.released,
        ...journal.carry.drained.map((entry) => entry.message),
      ].slice(-JOURNAL_CAP);
      journal.carry = {
        ...journal.carry,
        waiting: [],
        drained: [],
        emptied: [],
        plainDrawn: [],
        released,
      };
    }
    return;
  }
  if (!JOURNALED.includes(variant)) return;
  if (variant === 'service_status') {
    for (const [key, journal] of entries) append(connection, key, journal, update);
    return;
  }
  const slot = slotOf(update);
  if (slot === null) return;
  const key = subjectKey({ session: slot });
  const journal = entries.get(key);
  if (journal === undefined) return;
  if (variant === 'call_output') {
    const callId = callIdOf(update);
    if (callId !== null) {
      for (let at = journal.frames.length - 1; at >= 0; at -= 1) {
        const waiting = journal.frames[at];
        if (waiting !== undefined && callIdOf(waiting) === callId) journal.frames.splice(at, 1);
      }
    }
  }
  append(connection, key, journal, update);
}

/**
 * A refusal line for the seat, journaled only while its Chat is stopped.
 *
 * A live Chat draws the refusal through `onRefusal` directly; the journal
 * copy is what a conversation rebuilt after eviction replays on return.
 */
export function journalRefusal(connection: object, seatKey: string, text: string): void {
  const journal = JOURNALS.get(connection)?.get(seatKey);
  if (journal === undefined) return;
  append(connection, seatKey, journal, { notice: { severity: 'warning', text } });
}

/** The seat's journal, drained once; empty for a seat without one. */
export function takeJournal(connection: object, seatKey: string): TakenJournal {
  const entries = JOURNALS.get(connection);
  const journal = entries?.get(seatKey);
  if (entries === undefined || journal === undefined) return { frames: [], carry: undefined };
  entries.delete(seatKey);
  return {
    frames: [...journal.frames],
    carry:
      journal.carry === undefined
        ? undefined
        : {
            ...journal.carry,
            waiting: journal.carry.waiting.map((entry) => ({ ...entry })),
            drained: [...journal.carry.drained],
            plainDrawn: [...journal.carry.plainDrawn],
            emptied: [...journal.carry.emptied],
            unturned: [...journal.carry.unturned],
            rows: [...journal.carry.rows],
            released: [...journal.carry.released],
          },
  };
}

/**
 * How many entries a connection's bounded live replay buffers dropped at the
 * cap, counting both eviction journals and a Chat's pending replay.
 */
export function journalOverflows(connection: object): number {
  return DROPPED.get(connection) ?? 0;
}
