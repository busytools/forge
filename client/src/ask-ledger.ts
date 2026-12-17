/**
 * The ask ledger's rules: record each `more` ask, retire it on the answer it
 * receives, and abandon a seat's asks. The state they run on and the ledger's
 * full overview live in `ask-ledger-state.ts`.
 */
import { subjectKey, type ServerMessage } from './protocol';
import {
  mintToken,
  PENDING,
  RETIRED,
  type AskMeta,
  type AskState,
  type PendingAsk,
  type RetiredAsk,
} from './ask-ledger-state';

export type { AskMeta, AskState, RetiredAsk };

/** Record a pending `more` ask for the seat and return its ownership token. */
export function noteAsk(connection: object, seatKey: string): number {
  const token = mintToken();
  let seats = PENDING.get(connection);
  if (seats === undefined) {
    seats = new Map();
    PENDING.set(connection, seats);
  }
  const entries = seats.get(seatKey);
  const entry: PendingAsk = { token, state: 'live', meta: null };
  if (entries === undefined) seats.set(seatKey, [entry]);
  else entries.push(entry);
  return token;
}

/** The seat a message answers, or `null` when it answers no `more` ask. */
function answeredSeat(message: ServerMessage): string | null {
  if (message.kind === 'page') return subjectKey({ session: message.conversation });
  if (message.kind === 'error' && message.what === 'more' && message.seat != null) {
    return subjectKey({ session: message.seat });
  }
  return null;
}

/**
 * Retire the oldest pending ask a message answers, exposing the disposition it
 * held when retired, or `null` when it answers none or has no pending ask
 * left.
 *
 * A seatless `more` refusal names no seat, so it clears every pending ask the
 * connection has - every live Chat reads it as its own - and retires no token.
 *
 * Idempotent per message object: the transport and every Chat listener see the
 * same message, and the first call is the one that retires.
 */
export function retireFor(connection: object, message: ServerMessage): RetiredAsk | null {
  if (RETIRED.has(message)) return RETIRED.get(message) ?? null;
  if (message.kind === 'error' && message.what === 'more' && message.seat == null) {
    dropAsks(connection);
    RETIRED.set(message, null);
    return null;
  }
  const seat = answeredSeat(message);
  if (seat === null) return null;
  let retired: RetiredAsk | null = null;
  const seats = PENDING.get(connection);
  const entries = seats?.get(seat);
  if (entries !== undefined && entries.length > 0) {
    const entry = entries.shift();
    if (entry !== undefined) {
      retired = { token: entry.token, state: entry.state, meta: entry.meta };
    }
    if (entries.length === 0) seats?.delete(seat);
  }
  RETIRED.set(message, retired);
  return retired;
}

/** Drop every pending ask a connection had on the wire, tombstones included. */
export function dropAsks(connection: object): void {
  PENDING.delete(connection);
}

/**
 * Stop waiting for every live ask a seat has outstanding.
 *
 * Runs for a handled refusal and for the catch-up snapshot after that
 * snapshot supersedes this conversation's in-flight ask, forgetting the
 * seat's other live asks while the tombstoned supersede keeps its metadata.
 * Seat release and occupant swap call `abandonAsks` instead, which also
 * clears metadata from asks already tombstoned. Each live ask here keeps its
 * queue position as a forgotten tombstone, so a later ask queues behind it
 * and the old answers retire their own tokens instead of pairing with the
 * later ask's. An entry already tombstoned keeps the disposition it had.
 */
export function forgetAsks(connection: object, seatKey: string): void {
  const entries = PENDING.get(connection)?.get(seatKey);
  if (entries === undefined) return;
  for (const entry of entries) {
    if (entry.state === 'live') entry.state = 'forgotten';
  }
}

/**
 * Stop waiting for one pending ask token for a seat, as a landing that
 * supersedes an in-flight ask does: the token stays in the queue as a
 * superseded tombstone carrying `meta`, the direction and cursor the ask went
 * out with, so its late answer retires its own token instead of another
 * ask's and can still fold where it belongs. No-op for a token that is absent
 * or already a tombstone; answers whether this call marked a live ask
 * superseded.
 */
export function forgetAsk(
  connection: object,
  seatKey: string,
  token: number,
  meta: AskMeta | null = null,
): boolean {
  const entries = PENDING.get(connection)?.get(seatKey);
  if (entries === undefined) return false;
  const entry = entries.find((ask) => ask.token === token);
  if (entry === undefined || entry.state !== 'live') return false;
  entry.state = 'superseded';
  entry.meta = meta;
  return true;
}

/**
 * Abandon every pending ask a seat has - live and tombstoned alike - as a
 * seat release or an occupant swap does.
 *
 * Seat release and both occupant swaps call it: a live Chat's `replaced`,
 * and an evicted seat's occupant change on the live stream (`session_replaced`
 * or an epoch move). Every entry is marked forgotten in place and loses any
 * recorded supersede metadata, so the old occupant's late answers retire
 * their own queue slots and are dropped rather than folding into the
 * successor. The queue positions stay, so the successor's asks queue behind
 * them and pair with their own answers.
 */
export function abandonAsks(connection: object, seatKey: string): void {
  const entries = PENDING.get(connection)?.get(seatKey);
  if (entries === undefined) return;
  for (const entry of entries) {
    entry.state = 'forgotten';
    entry.meta = null;
  }
}
