/**
 * Test-side inspection of the ask ledger's pending queue.
 *
 * Nothing the shipped app imports may import this file: production code reads
 * the ledger only through `ask-ledger.ts`'s own functions, and queue occupancy
 * is an assertion tests make about what the ledger kept. The state lives in
 * `ask-ledger-state.ts`, so the production module exports no test-only API.
 */
import { PENDING } from './ask-ledger-state';

/**
 * How many asks still await an answer on the wire for a seat, tombstones
 * included.
 */
export function pendingAsksFor(connection: object, seatKey: string): number {
  return PENDING.get(connection)?.get(seatKey)?.length ?? 0;
}
