import { subjectKey, type ServerMessage } from './protocol';

/**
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
 */
export type AskState = 'live' | 'superseded' | 'forgotten';

/** Where an ask went out, kept with its superseded tombstone. */
export type AskMeta = { direction: 'newest' | 'older'; before: string | null };

/** A retired ask token with the disposition it held when its answer landed. */
export type RetiredAsk = { token: number; state: AskState; meta: AskMeta | null };

interface PendingAsk {
  token: number;
  state: AskState;
  meta: AskMeta | null;
}

const PENDING = new WeakMap<object, Map<string, PendingAsk[]>>();
const RETIRED = new WeakMap<object, RetiredAsk | null>();
let nextToken = 1;

/** Record a pending `more` ask for the seat and return its ownership token. */
export function noteAsk(connection: object, seatKey: string): number {
  const token = nextToken;
  nextToken += 1;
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
 * Stop waiting for every live ask a seat has outstanding, as a handled
 * refusal or the catch-up snapshot that leaves a newer ask in flight does.
 *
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

/**
 * How many asks still await an answer on the wire for a seat, tombstones
 * included, for tests to read.
 */
export function pendingAsksFor(connection: object, seatKey: string): number {
  return PENDING.get(connection)?.get(seatKey)?.length ?? 0;
}
