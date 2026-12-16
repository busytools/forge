/**
 * The live-only chat frames an evicted seat's stopped Chat missed.
 *
 * A seat's Chat stops once the seat leaves the held working set
 * (`chat/conversations.ts`), and the seat's store keeps only what its two
 * readers fold (`stores.ts`) and drops its tail on a whole read or a refusal.
 * The frames a newest page cannot restore therefore need a journal of their
 * own: one is open only for an evicted seat, takes that seat's live-only
 * frames until its return drains it, and its lifetime ends with the seat.
 *
 * Keyed by the connection because the frames belong to the socket that routed
 * them: a reconnect keeps the same connection object and its journal survives
 * the reconnect's whole reads, while a new connection starts its own.
 */

import { slotOf, subjectKey, type SessionUpdate } from './protocol';
import { report } from './report';
import { REPLACES, variantOf } from './session/apply';

/** Open journals, keyed by connection and then by seat. */
const JOURNALS = new WeakMap<object, Map<string, SessionUpdate[]>>();

/**
 * How many frames one seat's journal keeps before its oldest are dropped.
 *
 * A busy evicted seat can stream live-only frames for as long as it stays
 * evicted, and the store's own ceiling is not shared: the journal holds what
 * compaction drops. The newest frames are the ones a return draws.
 */
export const JOURNAL_CAP = 500;

/** How many frames the cap dropped on each connection, for tests and reports. */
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

function journals(connection: object): Map<string, SessionUpdate[]> {
  let entries = JOURNALS.get(connection);
  if (entries === undefined) {
    entries = new Map();
    JOURNALS.set(connection, entries);
  }
  return entries;
}

/** Open, or reset to, an empty journal for the seat. */
export function openJournal(connection: object, seatKey: string): void {
  journals(connection).set(seatKey, []);
}

/** Drop the seat's journal entirely: its lifetime ended, rather than its Chat stopping. */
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

/** One frame into a journal, bounded by the cap so the newest stay. */
function append(
  connection: object,
  seatKey: string,
  frames: SessionUpdate[],
  update: SessionUpdate,
): void {
  frames.push(update);
  const over = frames.length - JOURNAL_CAP;
  if (over <= 0) return;
  frames.splice(0, over);
  DROPPED.set(connection, (DROPPED.get(connection) ?? 0) + over);
  report('an eviction journal dropped its oldest frames at its cap', {
    seat: seatKey,
    dropped: over,
  });
}

/**
 * Journal one routed update for the seats it belongs to.
 *
 * Slotted live-only facets go to that seat's open journal only; a keyless
 * `service_status` goes to every open journal, as every live Chat draws it;
 * and an occupant replacement empties that seat's journal while keeping it
 * open for the new occupant's frames. Everything else is page-restorable or
 * not conversation, so it is not journaled.
 */
export function journalUpdate(connection: object, update: SessionUpdate): void {
  const entries = JOURNALS.get(connection);
  if (entries === undefined || entries.size === 0) return;
  const [variant] = variantOf(update);
  if (variant === null) return;
  if (REPLACES.includes(variant)) {
    const slot = slotOf(update);
    if (slot === null) return;
    const key = subjectKey({ session: slot });
    if (entries.has(key)) entries.set(key, []);
    return;
  }
  if (!JOURNALED.includes(variant)) return;
  if (variant === 'service_status') {
    for (const [key, frames] of entries) append(connection, key, frames, update);
    return;
  }
  const slot = slotOf(update);
  if (slot === null) return;
  const key = subjectKey({ session: slot });
  const frames = entries.get(key);
  if (frames === undefined) return;
  if (variant === 'call_output') {
    const callId = callIdOf(update);
    if (callId !== null) {
      for (let at = frames.length - 1; at >= 0; at -= 1) {
        const waiting = frames[at];
        if (waiting !== undefined && callIdOf(waiting) === callId) frames.splice(at, 1);
      }
    }
  }
  append(connection, key, frames, update);
}

/**
 * A refusal line for the seat, journaled only while its Chat is stopped.
 *
 * A live Chat draws the refusal through `onRefusal` directly; the journal
 * copy is what a conversation rebuilt after eviction replays on return.
 */
export function journalRefusal(connection: object, seatKey: string, text: string): void {
  const frames = JOURNALS.get(connection)?.get(seatKey);
  if (frames === undefined) return;
  append(connection, seatKey, frames, { notice: { severity: 'warning', text } });
}

/** The seat's journaled frames, drained once; empty for a seat without one. */
export function takeJournal(connection: object, seatKey: string): SessionUpdate[] {
  const entries = JOURNALS.get(connection);
  const frames = entries?.get(seatKey);
  if (entries === undefined || frames === undefined) return [];
  entries.delete(seatKey);
  return [...frames];
}

/** How many frames a connection's journals dropped at the cap. */
export function journalOverflows(connection: object): number {
  return DROPPED.get(connection) ?? 0;
}
