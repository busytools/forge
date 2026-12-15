/**
 * How many `seat_range` asks have gone out on one connection for one seat.
 *
 * **Two ordering layers ask on the same connection.** The stream gate
 * (`session/stream`) and the seat store (`session/live`) each send their own
 * `seat_range`, and a refusal answers a request rather than a caller - so
 * deciding whether a refusal predates an anchor needs the one count both
 * layers share, not a flag each keeps privately.
 *
 * Keyed weakly by the connection object so the registry never outlives it.
 */

import type { SessionSlot } from '../wire/types';

const COUNTS = new WeakMap<object, Map<string, number>>();

function keyOf(slot: SessionSlot): string {
  return `${slot.org}\u0000${slot.project}\u0000${slot.label}`;
}

/** Record one range ask sent on `connection` for `slot`. */
export function noteRangeAsk(connection: object, slot: SessionSlot): void {
  let held = COUNTS.get(connection);
  if (held === undefined) {
    held = new Map();
    COUNTS.set(connection, held);
  }
  const key = keyOf(slot);
  held.set(key, (held.get(key) ?? 0) + 1);
}

/** How many range asks have gone out on `connection` for `slot`. */
export function rangeAsks(connection: object, slot: SessionSlot): number {
  return COUNTS.get(connection)?.get(keyOf(slot)) ?? 0;
}
