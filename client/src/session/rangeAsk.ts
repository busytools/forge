/**
 * The per-connection ask epoch of `seat_range` frames sent for one seat.
 *
 * **Two ordering layers ask on the same connection.** The stream gate
 * (`session/stream`) and the seat store (`session/live`) each cause their own
 * `seat_range` to go out, and a refusal answers a request rather than a caller
 * - so deciding whether a refusal predates an anchor needs the one
 * non-decreasing ask epoch both layers share, not a flag each keeps privately.
 *
 * **The transport is the single owner of the increment.** Every `seat_range`
 * frame that goes out advances this epoch once - the socket's gate path and
 * its `seatRange` method, and the Rust connection's `seatRange` (which its
 * gate delegates to) - so no caller above the transport notes an ask of its
 * own. Equality with a captured baseline means no ask has gone out since that
 * baseline; a refusal arriving at equality answers an ask from before it.
 *
 * Keyed weakly by the connection object so the registry never outlives it.
 */

import type { SessionSlot } from '../wire/types';

const EPOCHS = new WeakMap<object, Map<string, number>>();

function keyOf(slot: SessionSlot): string {
  return `${slot.org}\u0000${slot.project}\u0000${slot.label}`;
}

/**
 * Advance `connection`'s ask epoch for `slot` by one: one `seat_range` frame
 * went out.
 */
export function noteRangeAsk(connection: object, slot: SessionSlot): void {
  let held = EPOCHS.get(connection);
  if (held === undefined) {
    held = new Map();
    EPOCHS.set(connection, held);
  }
  const key = keyOf(slot);
  held.set(key, (held.get(key) ?? 0) + 1);
}

/**
 * The ask epoch of `seat_range` frames sent on `connection` for `slot`; `0`
 * before any.
 */
export function rangeAsks(connection: object, slot: SessionSlot): number {
  return EPOCHS.get(connection)?.get(keyOf(slot)) ?? 0;
}
