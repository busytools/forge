/**
 * Test-side inspection of the eviction journal's overflow count.
 *
 * Nothing the shipped app imports may import this file: production code
 * increments the count through `eviction-journal.ts`'s `pushCapped`, and the
 * count is an assertion tests make about what the journal dropped. The count
 * lives in `eviction-journal-state.ts`, so the production module exports no
 * test-only API.
 */
import { DROPPED } from './eviction-journal-state';

/**
 * How many entries a connection's bounded live replay buffers dropped at the
 * cap, counting both eviction journals and a Chat's pending replay.
 */
export function journalOverflows(connection: object): number {
  return DROPPED.get(connection) ?? 0;
}
