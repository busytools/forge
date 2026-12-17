/**
 * The conversations one connection is holding, kept for its life, and the
 * places its readers parked at, kept for the app run.
 *
 * **Module state, not the column's.** The Chat column unmounts when the
 * reader leaves the session page, and the folded conversation must not go
 * with it: a return is owed what the frames kept current, with no read of
 * the seat. Keyed by the connection because a held conversation belongs to
 * the socket whose frames fold into it - a new connection starts its own.
 *
 * **A saved place outlives the connection as well as the column.** A place is
 * a fact about a conversation rather than about a socket: a reconnect builds a
 * new connection and a new Chat, and the reader is owed the row they left
 * either way. The store is [`places`], keyed by the seat and tagged with the
 * claude session id the place was recorded in, so a `/new` or a `/resume` to a
 * different occupant is a different conversation and the old place is not
 * its own.
 *
 * **A released seat takes its conversation with it** ([`releaseConversation`]):
 * the column's listeners stop, so a same-slot successor's frames are not
 * folded into a conversation nothing draws. Its place stays: the successor may
 * be the same occupant reconnecting.
 */
import { SvelteMap } from 'svelte/reactivity';

import type { Connection } from '../socket';
import type { Anchor } from './anchor';
import type { Chat, Conversation } from './conversation';
import { sizes, type RowSizes } from './row-sizes';

/** One seat's open conversation and the column that keeps folding it. */
export interface HeldChat {
  connection: Connection;
  chat: Chat;
  stop: () => void;
}

/**
 * The split/whole turn tracking one seat had at the column's last pass.
 *
 * **Held on the connection, not in the column**, because the column unmounts
 * when the reader leaves the session page while the seat's measured heights
 * persist beside it - so a fresh column has to restore which turns were whole
 * rows at that last pass and which were already parts.
 */
export interface SeatSplits {
  /** The turns that were already parts at the seat's last pass. */
  split: Set<string>;
  /**
   * The turns that were whole rows at the seat's last pass. A turn that
   * appears as parts is a crossing when it was whole here; a turn that was
   * already parts at the last pass leaves the head part's (the first
   * slice, which keeps the turn's key) remembered height in `rowHeights`
   * untouched and arms no seed - a remounted column or an emptied record
   * forgetting the seat's split history does not turn the head part's
   * height into a whole turn's total.
   */
  whole: Set<string>;
}

/** What one connection holds for its seats. */
export interface Conversations {
  /** Each seat's last drawn conversation, so a return paints it at once. */
  kept: SvelteMap<string, Conversation>;
  /** Each seat's open conversation, which keeps folding after the page leaves. */
  live: SvelteMap<string, HeldChat>;
  /** Each seat's measured turn heights; survives switches. */
  turnSizes: Map<string, RowSizes>;
  /** Each seat's measured item heights by row key, for the list's cache seed. */
  rowHeights: Map<string, Map<string, number>>;
  /** Each seat's split/whole turn tracking at its last pass; survives unmounts. */
  splitTracking: Map<string, SeatSplits>;
}

/**
 * Where one conversation's reader was parked, and the occupant it belongs to.
 *
 * The row is `Anchor`'s - the row the reader's eye was on and how far into it
 * they were - and `session` is the claude session id the conversation ran as
 * when it was recorded. A place recorded before any id was known belongs to
 * the seat until an occupant announcement names one, which [`settle`]s it: the
 * same id keeps it, and a place with no id to match goes with the
 * announcement. One whose id disagrees with the conversation now on the seat
 * is not that conversation's.
 */
export interface Place {
  session: string | null;
  anchor: Anchor;
}

/**
 * The saved place of every conversation the reader has parked on this run.
 *
 * **One entry per seat.** A slot has one occupant at a time, so the seat names
 * the conversation and the session id beside it says whether the conversation
 * is still the same one. Two entries for one seat would only ever be an old
 * occupant's, which is exactly the place `/new` must not reopen.
 */
export class Places {
  readonly #held = new Map<string, Place>();

  /** Where the reader of `seat` was parked, or `undefined` for a foot. */
  of(seat: string): Place | undefined {
    return this.#held.get(seat);
  }

  /** Record where the reader of `seat` stopped, in the session it is running. */
  keep(seat: string, session: string | null, anchor: Anchor): void {
    this.#held.set(seat, { session, anchor });
  }

  /**
   * The seat is at its foot, or holds no row its reader does: no place.
   *
   * **The occupant reset takes this path too**: [`settle`] decides whether
   * the announced id is a different conversation, and the reset then drops the
   * place through here.
   */
  forget(seat: string): void {
    this.#held.delete(seat);
  }

  /**
   * An occupant announcement, which is not proof the conversation changed.
   *
   * **A re-spawn that resumes the same claude session announces a
   * replacement with the SAME id**, and its transcript is the very
   * conversation the reader's place belongs to - so only an id that actually
   * moved takes the place. An announcement that names no id cannot tell the
   * two apart and keeps it; a place recorded before any id was known goes
   * with the replacement, because the successor's transcript is then the only
   * word either way.
   *
   * **A seat the reader is not drawing has no column to drop it**, which is
   * why this lives on the store rather than only in the column's occupant
   * effect: a background conversation still folds its own replacement, and
   * this is that seat's only word on the place.
   */
  settle(seat: string, session: string | null): void {
    if (session === null) return;
    const held = this.#held.get(seat);
    if (held === undefined) return;
    if (held.session !== session) this.#held.delete(seat);
  }
}

/** Every seat's saved place, for the life of the app run. */
export const places = new Places();

const HELD = new WeakMap<Connection, Conversations>();

/** The conversation maps for `connection`, made on first use. */
export function conversationsFor(connection: Connection): Conversations {
  const held = HELD.get(connection);
  if (held !== undefined) return held;
  const fresh: Conversations = {
    kept: new SvelteMap(),
    live: new SvelteMap(),
    turnSizes: new Map(),
    rowHeights: new Map(),
    splitTracking: new Map(),
  };
  HELD.set(connection, fresh);
  return fresh;
}

/** The shown-or-visited seat's measured turn heights; survives switches. */
export function turnSizesFor(connection: Connection, key: string): RowSizes {
  const held = conversationsFor(connection);
  let found = held.turnSizes.get(key);
  if (found === undefined) {
    found = sizes();
    held.turnSizes.set(key, found);
  }
  return found;
}

/** The seat's measured item heights by row key, for the list's cache seed. */
export function rowHeightsFor(connection: Connection, key: string): Map<string, number> {
  const held = conversationsFor(connection);
  let heights = held.rowHeights.get(key);
  if (heights === undefined) {
    heights = new Map();
    held.rowHeights.set(key, heights);
  }
  return heights;
}

/** The seat's split/whole turn tracking at the column's last pass. */
export function splitsFor(connection: Connection, key: string): SeatSplits {
  const held = conversationsFor(connection);
  let splits = held.splitTracking.get(key);
  if (splits === undefined) {
    splits = { split: new Set<string>(), whole: new Set<string>() };
    held.splitTracking.set(key, splits);
  }
  return splits;
}

/**
 * Release one seat's conversation: its column's listeners stop with it, and
 * nothing is left to fold a successor's frames into.
 *
 * **Only that seat's entry goes.** The connection's others are the rest of
 * the fleet the reader has visited, and they stay current. The saved place
 * stays too: a reconnect is a new connection over the same conversation, and
 * the reader is owed the row they left.
 */
export function releaseConversation(connection: Connection, key: string): void {
  const held = HELD.get(connection);
  if (held === undefined) return;
  held.live.get(key)?.stop();
  held.live.delete(key);
  held.kept.delete(key);
  held.turnSizes.delete(key);
  held.rowHeights.delete(key);
  held.splitTracking.delete(key);
}
