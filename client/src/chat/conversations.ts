/**
 * The conversations one connection holds for its working set of shown seats,
 * and the places its readers parked at, kept for the app run.
 *
 * **Module state, not the column's.** The Chat column unmounts when the
 * reader leaves the session page, and a held conversation must not go with
 * it: a return to a held seat is owed what the frames kept current, with no
 * read of the seat. Keyed by the connection because a held conversation belongs
 * to the socket whose frames fold into it - a new connection starts its own.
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
 *
 * **The held conversations are a working set, not the whole fleet.** Eight
 * most recently shown seats keep theirs; a seat beyond that keeps its
 * subscription and record current - header, strip and file index - while its
 * folded conversation is released by eviction. `diff` is not a seat-patch
 * field: only the review page's own review-scoped read returns it, and an
 * ordinary record carries `null`. A later show of it returns through a fresh
 * Chat that seeds from the store's newest page and asks one newest-page read
 * to catch up.
 */
import { SvelteMap } from 'svelte/reactivity';

import { clearJournal, openJournal } from '../eviction-journal';
import { subjectKey } from '../protocol';
import type { Connection } from '../socket';
import type { SessionSlot } from '../wire/types';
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

/**
 * How many shown seats' folded conversations the connection keeps.
 *
 * **The folded conversation is the expensive half of a visited seat.** One
 * conversation holds up to HISTORY_WINDOW_BYTES of message JSON (more where
 * its newest turn is larger), while the seat's subscription and small record
 * keep it current for free. Eight covers the seats a reader moves
 * between in one working session, with warm returns; the ninth evicts the
 * least recently shown conversation only, not its subscription or record (the
 * 2026-10-25 rule stands).
 */
export const HELD_CONVERSATIONS = 8;

/** What one connection holds for its seats. */
export interface Conversations {
  /** Each held seat's last drawn conversation, so a return paints it at once. */
  kept: SvelteMap<string, Conversation>;
  /** Each held seat's open conversation, which keeps folding after the page leaves. */
  live: SvelteMap<string, HeldChat>;
  /** Each seat's measured turn heights; survives switches. */
  turnSizes: Map<string, RowSizes>;
  /** Each seat's measured item heights by row key, for the list's cache seed. */
  rowHeights: Map<string, Map<string, number>>;
  /** Each seat's split/whole turn tracking at its last pass; survives unmounts. */
  splitTracking: Map<string, SeatSplits>;
  /** The shown seats whose conversations are held, oldest first. */
  recent: string[];
  /** Seats whose conversation an eviction released, owed a newest-page read on return. */
  evicted: Set<string>;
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
  /**
   * Whether the restore gave this place up after its own older-page landing
   * returned non-empty history at the cursor it asked from, so a later entry
   * does not reopen the walk.
   *
   * Reaching the end of history (a null cursor) is not a give-up: it lands the
   * reader at the latest and forgets the place. A place marked given up stays
   * recorded so a later entry whose held window carries the row can restore it
   * and clear the mark; a same-id reload does not reopen it. Recording a new
   * place clears the mark too.
   */
  givenUp: boolean;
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
    this.#held.set(seat, { session, anchor, givenUp: false });
  }

  /**
   * Record that a restore's own older landing repeated the cursor it asked
   * from, so a later entry does not re-arm the same walk.
   */
  markGivenUp(seat: string): void {
    const held = this.#held.get(seat);
    if (held === undefined) return;
    this.#held.set(seat, { ...held, givenUp: true });
  }

  /** Clear a give-up mark when a held window carries the row it was waiting for. */
  rearm(seat: string): void {
    const held = this.#held.get(seat);
    if (held === undefined || !held.givenUp) return;
    this.#held.set(seat, { ...held, givenUp: false });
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
   * **A held conversation the reader is not drawing has no column to drop
   * the place**, which is why this lives on the store rather than only in
   * the column's occupant effect: a held background conversation still folds
   * its own replacement, and this is that seat's only word on the place. An
   * evicted seat has no Chat to fold it, so the seat stream
   * (`session/live.ts`) settles its place on `session_replaced` updates and
   * on a snapshot epoch move between two non-null different epochs.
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
    recent: [],
    evicted: new Set(),
  };
  HELD.set(connection, fresh);
  return fresh;
}

/**
 * The reader answered a prompt for `seat` from this client.
 *
 * An answer is the reader's own act the way their own send is: the ask clears
 * and the turn resumes with the answer and the frames it draws after it, so
 * the column goes to the foot for them - a reader parked above it is carried
 * down, and one already at it follows on. A seat whose column holds no live
 * conversation has nothing to move, so this does nothing.
 *
 * `connection` is the narrowed connection the dock and composer carry - a
 * `Pick<Connection, 'dispatch' | 'onMessage'>`; the whole `Connection`
 * satisfies the parameter too - and must be the same object reference the
 * chat column was mounted with, and the same object passed to
 * `conversationsFor`, whose module-level WeakMap is keyed by that reference,
 * with the conversation maps for a connection made on first use - not a copy
 * or a reactive (`$state`) proxy of it; any other object resolves to a fresh,
 * empty store and `followAnswer` silently does nothing. The cast to
 * `Connection` inside exists only so the object can key the store's WeakMap.
 */
export function followAnswer(
  connection: Pick<Connection, 'dispatch' | 'onMessage'>,
  seat: SessionSlot,
): void {
  // The live map is keyed by the connection object's reference, and every
  // caller holds the object the chat column was mounted with; the cast only
  // restates that identity contract for the store lookup.
  conversationsFor(connection as Connection)
    .live.get(subjectKey({ session: seat }))
    ?.chat.following(true, true);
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
 * Record that the seat at `key` is on screen, move it to most recently shown,
 * and release the least recently shown conversations beyond the held set.
 *
 * **Eviction is conversation-only.** The seat's subscription and record stay
 * (the 2026-10-25 rule: a visited seat stays subscribed for the life of the
 * connection), so frames keep its record current; only the folded
 * conversation goes through `releaseConversation`, and the live-only state it
 * held is carried into the seat's journal first. Answers whether `key` itself
 * is an evicted return, which a fresh Chat owes one newest-page read to catch
 * up what arrived in between.
 */
export function trackShown(connection: Connection, key: string): boolean {
  const held = conversationsFor(connection);
  const at = held.recent.indexOf(key);
  if (at >= 0) held.recent.splice(at, 1);
  held.recent.push(key);
  const evictedReturn = held.evicted.delete(key);
  while (held.recent.length > HELD_CONVERSATIONS) {
    const victim = held.recent.shift();
    if (victim === undefined) break;
    const live = held.live.get(victim);
    if (live === undefined && !held.kept.has(victim)) continue;
    // Capture the live-only state before the Chat stops: queue holds and
    // client-only rows are not in the store, so a fresh return has no other
    // copy of them. Frames still waiting from a drained journal ride along.
    const carry = live?.chat.evictCarry();
    const frames = live?.chat.evictPendingFrames() ?? [];
    releaseConversation(connection, victim);
    held.evicted.add(victim);
    openJournal(connection, victim, carry, frames);
  }
  return evictedReturn;
}

/**
 * Release one seat's conversation: its live Chat's listeners stop with it, and
 * nothing is left to fold a successor's frames into.
 *
 * It stops the Chat, deletes the `live` and `kept` entries, removes the seat
 * from `recent` and `evicted`, and clears its eviction journal
 * (`clearJournal`). **Eviction through `trackShown` calls it to stop the
 * Chat**, then re-marks the seat evicted and opens a fresh journal carrying
 * the live-only state it captured; the seat stays subscribed and its record
 * current. **A seat's lifetime ending** (its session ending or the connection
 * closing - `releaseSeat` and `release` in `session/live.ts`) leaves it
 * released with no journal. A server refusal is not a lifetime end: it
 * releases only the connection's hold and store and keeps the seat, so the
 * conversation stays held.
 *
 * **Only that seat's entry goes.** The connection's other held conversations
 * are the rest of the working set, and they stay current. The saved place
 * stays too: a reconnect is a new connection over the same conversation, and
 * the reader is owed the row they left.
 */
export function releaseConversation(connection: Connection, key: string): void {
  clearJournal(connection, key);
  const held = HELD.get(connection);
  if (held === undefined) return;
  held.live.get(key)?.stop();
  held.live.delete(key);
  held.kept.delete(key);
  held.turnSizes.delete(key);
  held.rowHeights.delete(key);
  held.splitTracking.delete(key);
  const at = held.recent.indexOf(key);
  if (at >= 0) held.recent.splice(at, 1);
  held.evicted.delete(key);
}
