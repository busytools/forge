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
 * Keyed by the connection object because a dropped socket takes every ask
 * answer with it and a reconnect starts a ledger of its own. Retirement is
 * remembered per message object because the transport and every Chat listener
 * read the same message, and only the first read may retire a token.
 */
const PENDING = new WeakMap<object, Map<string, number[]>>();
const RETIRED = new WeakMap<object, number | null>();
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
  const tokens = seats.get(seatKey);
  if (tokens === undefined) seats.set(seatKey, [token]);
  else tokens.push(token);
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
 * Retire the oldest pending ask token a message answers, or `null` when it
 * answers none or has no pending ask left.
 *
 * A seatless `more` refusal names no seat, so it clears every pending ask the
 * connection has - every live Chat reads it as its own - and retires no token.
 *
 * Idempotent per message object: the transport and every Chat listener see the
 * same message, and the first call is the one that retires.
 */
export function retireFor(connection: object, message: ServerMessage): number | null {
  if (RETIRED.has(message)) return RETIRED.get(message) ?? null;
  if (message.kind === 'error' && message.what === 'more' && message.seat == null) {
    dropAsks(connection);
    RETIRED.set(message, null);
    return null;
  }
  const seat = answeredSeat(message);
  if (seat === null) return null;
  let token: number | null = null;
  const seats = PENDING.get(connection);
  const tokens = seats?.get(seat);
  if (tokens !== undefined && tokens.length > 0) {
    token = tokens.shift() ?? null;
    if (tokens.length === 0) seats?.delete(seat);
  }
  RETIRED.set(message, token);
  return token;
}

/** Forget every pending ask a connection had on the wire. */
export function dropAsks(connection: object): void {
  PENDING.delete(connection);
}

/** Forget one seat's pending asks, as a handled refusal or catch-up does. */
export function forgetAsks(connection: object, seatKey: string): void {
  PENDING.get(connection)?.delete(seatKey);
}

/**
 * Forget one pending ask token for a seat, as a landing that supersedes an
 * in-flight ask does: the ask is no longer waiting on the wire, so its answer
 * must not be read as another ask's.
 */
export function forgetAsk(connection: object, seatKey: string, token: number): void {
  const seats = PENDING.get(connection);
  const tokens = seats?.get(seatKey);
  if (seats === undefined || tokens === undefined) return;
  const at = tokens.indexOf(token);
  if (at < 0) return;
  tokens.splice(at, 1);
  if (tokens.length === 0) seats.delete(seatKey);
}

/** How many asks are still pending for a seat, for tests to read. */
export function pendingAsksFor(connection: object, seatKey: string): number {
  return PENDING.get(connection)?.get(seatKey)?.length ?? 0;
}
