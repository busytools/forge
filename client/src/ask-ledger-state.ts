/**
 * The state the ask ledger's rules run on, and the ledger's overview: the
 * pending asks per connection and seat, the retirement cache per message, and
 * the token counter.
 *
 * The `more` asks one connection has on the wire, per seat, oldest first.
 *
 * A page carries neither an ask id nor an occupant, so the only thing that can
 * tell an answer to a fresh conversation's ask from an answer to a
 * predecessor's is which ask the wire is answering - and the server answers
 * one seat's asks in order. The ledger records every `more` this client sends
 * and retires the oldest pending token for each page or seated refusal that
 * lands - a seatless refusal clears them all - so a listener can drop an
 * answer that belongs to an ask it is not waiting on instead of clearing its
 * own in-flight slot.
 *
 * **A token the client stopped waiting for keeps its place in the queue.**
 * An ask whose answer is still on the wire - superseded by a snapshot, or
 * forgotten by a refusal or a catch-up that leaves it queued - stays in the
 * queue as a tombstone carrying its disposition, so its late answer retires
 * its own token instead of shifting the pairing for every later ask. A
 * superseded ask's tombstone also carries the ask's direction and cursor, so
 * its late answer is folded by whichever listener is live when it lands; a
 * forgotten one's is dropped. A seat release and an occupant swap (a live
 * Chat's `replaced` and an evicted seat's occupant change on the live stream
 * alike) call `abandonAsks`, which marks every ask the seat had - tombstones
 * included - forgotten and clears any recorded metadata so the old occupant's
 * late answers drop.
 *
 * Keyed by the connection object because a dropped socket takes every ask
 * answer with it and a reconnect starts a ledger of its own. Retirement is
 * remembered per message object because the transport and every Chat listener
 * read the same message, and only the first read may retire a token.
 *
 * Kept apart from the ledger's own functions (`ask-ledger.ts`, which owns the
 * retirement and disposition rules) so the test-side inspection helper
 * (`ask-ledger.testing.ts`) can read queue occupancy without the production
 * module exporting a test-only accessor.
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
