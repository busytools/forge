/**
 * The state the ask ledger's rules run on: the pending asks per connection
 * and seat, the retirement cache per message, and the token counter.
 *
 * Kept apart from the ledger's own functions so the test-side inspection
 * helper (`ask-ledger.testing.ts`) can read queue occupancy without the
 * production module exporting a test-only accessor. Nothing here decides a
 * retirement or a disposition; `ask-ledger.ts` owns those rules.
 */

export type AskState = 'live' | 'superseded' | 'forgotten';

/** Where an ask went out, kept with its superseded tombstone. */
export type AskMeta = { direction: 'newest' | 'older'; before: string | null };

/** A retired ask token with the disposition it held when its answer landed. */
export type RetiredAsk = { token: number; state: AskState; meta: AskMeta | null };

/** One queued ask on the wire, with its disposition once the client stops waiting. */
export interface PendingAsk {
  token: number;
  state: AskState;
  meta: AskMeta | null;
}

/** Pending asks per connection and seat, oldest first. */
export const PENDING = new WeakMap<object, Map<string, PendingAsk[]>>();

/** The retirement already cached for each message object. */
export const RETIRED = new WeakMap<object, RetiredAsk | null>();

let nextToken = 1;

/** Claim the next ask ownership token. */
export function mintToken(): number {
  const token = nextToken;
  nextToken += 1;
  return token;
}
