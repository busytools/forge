/**
 * The conversation the chat draws: whole turns, held newest last, plus the
 * handle that asks for the ones above them.
 *
 * **A turn is a RUN of the conversation, and the server decides where it
 * breaks.** `more` asks for a number of turns and answers with whole ones, so
 * a page can never land inside a turn and the client never has to cut one. It
 * does not follow that a client holds the whole conversation: it holds what it
 * has paged in and asks for more when the reader reaches the top.
 *
 * **A row's key is the turn's own, assigned once and never recomputed.** A
 * key derived at read time would change when older turns are prepended, and a
 * changed key remounts the row - which draws at the list's estimate until it
 * measures again, and moves everything below it (the list's heights are stored
 * by POSITION). That is why a turn the fold could not name is named here at
 * ingest, from its own content, rather than being derived by whoever draws it.
 *
 * **A page may repeat a row the client already holds.** The server errs toward
 * repeating rather than toward a gap, because a turn the client was never sent
 * cannot be asked for again - so the repeats are dropped by key on the way in
 * and the rows already drawn keep the objects they were.
 */

import { writable, type Readable } from 'svelte/store';

import { abandonAsks, dropAsks, forgetAsks, forgetAsk, noteAsk, retireFor } from '../ask-ledger';
import { JOURNAL_CAP, pushCapped, takeJournal, type EvictedCarry } from '../eviction-journal';
import { MORE_TURNS, RELEASED_BEFORE_ANSWER, seatOfSubject, slotOf, subjectKey } from '../protocol';
import type { ServerMessage, SessionUpdate } from '../protocol';
import { cannotPaint } from '../paint';
import { report } from '../report';
import { inFlightOf, RECORD_BACKED } from '../session/apply';
import type { Connection } from '../socket';
import type { SessionSlot } from '../wire/types';
import { places } from './conversations';
import { isDispatched } from './join';
import { promptLifecycleFrame } from '../wire/home';
import { echoes } from './echoes.svelte';
import { noteArrival } from './motion';
import { noteChatMove } from '../perf';
import { outputs } from './outputs.svelte';
import { stripEscapes } from './text';
import {
  carriedValue,
  completionText,
  fold,
  headingNameOf,
  isInterruptText,
  namesSkill,
  pageFactsOf,
  queuedWords,
  skillBody,
} from './units';
import { onRefusal } from '../refusals';
import { callOutputOf } from '../wire/call-output';
import { reportFrom } from '../wire/fleet';

/** One turn as a page carries it: the fold's name, and the CLI's messages. */
export interface PageTurn {
  /** `null` for a turn the fold could not name, which is what the chat names. */
  key: string | null;
  messages: unknown[];
}

/** One turn as the conversation holds it. The key is never null: it is named on the way in. */
export interface Turn {
  key: string;
  messages: unknown[];
  /**
   * A turn the FRAMES built rather than a page.
   *
   * It is replaced wholesale when the server's own fold of that turn arrives
   * as a page or a `settled_turns` delta, so it is dropped on the first
   * landing after it: keeping both would draw the turn twice, once as the
   * frames had it and once as the fold settled it.
   */
  live: boolean;
  /**
   * The newest row of a conversation whose seat has a turn in flight.
   *
   * A second fact beside `live`: a page read while a turn runs carries no
   * `result` frame to say so, so the seat's answer is written here when it
   * arrives - and a `false` from it takes the bar back, which `live` cannot do
   * since a turn the frames built stays live until a page or a `settled_turns`
   * delta settles it.
   */
  running?: boolean;
  /**
   * The names a page knows this turn by, when it settled one the frames built.
   *
   * A live turn keeps the name its row already had - a list keys its rows by
   * that name, so handing it the page's own closes every disclosure the reader
   * had open - and the page's name is kept here so the next page, which repeats
   * the turn under it, finds this row rather than drawing a second.
   */
  also?: string[];
  /**
   * A turn whose content is in the pile's card, kept in the list as an empty
   * row at the height it measured.
   *
   * **The row is never removed for the hold.** The list's virtualiser caches
   * row sizes positionally and splices a removed last item's away, so the
   * send's own pull-and-return drew the re-added row at the estimate for one
   * frame - the chat-wide up-and-down on every Enter (#1890, confirmed live
   * 2026-10-09). Kept keyed and present, the size survives; the wrapper's
   * remembered height keeps the row's space while it draws nothing, and the
   * drain fills it in place.
   */
  held?: boolean;
  /**
   * The `more` cursor the page this turn arrived on answered with - the ask
   * for the page above it.
   *
   * **What makes a trimmed history reachable again**: the held window drops its
   * oldest turns as the reader returns to the latest, and the first turn left
   * names the page above it - so `more before=<it>` pulls the trimmed pages
   * back rather than skipping them. A turn the frames built carries none; the
   * trim only ever drops from the oldest end, where the page's own turns sit.
   */
  before?: string | null;
}

/**
 * Whether a turn's own frames carry the frame it ends on - a result, or the
 * CLI giving up.
 *
 * Carried per turn: both askers ask it of the newest turn on every arriving
 * frame, so a walk of the turn here is the same O(turn) shape the fold's own
 * carry exists to delete (#2326).
 */
function carriesResult(turn: Turn): boolean {
  return (
    carriedValue(
      turn,
      'result',
      () => ({ ended: false }),
      (held, frame) => {
        const type = (frame as { type?: unknown } | null)?.type;
        if (type === 'result' || type === 'error') held.ended = true;
      },
    ).ended === true
  );
}

/** The frame ids one turn holds, carried as the turn grows. */
function heldIds(turn: Turn): ReadonlySet<string> {
  return carriedValue(
    turn,
    'uuid',
    () => new Set<string>(),
    (held, frame) => {
      const id = uuidOf(frame);
      if (id !== null) held.add(id);
    },
  );
}

/**
 * A turn's frame index, built once per turn object.
 *
 * Turns are immutable - every change builds a new object with a new messages
 * array - so a settled delta's scan can reuse the index of an unchanged turn
 * instead of rebuilding one per candidate per delta.
 */
const TURN_FRAMES = new WeakMap<Turn, Frames>();
function framesFor(turn: Turn): Frames {
  const held = TURN_FRAMES.get(turn);
  if (held !== undefined) return held;
  const built = new Frames(turn.messages);
  TURN_FRAMES.set(turn, built);
  return built;
}

/** Whether a seat's own record says a turn is in flight. */
function runningOf(data: unknown): boolean {
  const header = (data as { header?: { turn_in_flight?: unknown } } | null)?.header;
  return header?.turn_in_flight === true;
}

/**
 * Whether a connection failure reads as the accounts being rate limited.
 *
 * The substring rule from the view this client replaced, matched arm for arm:
 * the core surfaces no typed variant for it, and a false positive costs a
 * recoverable explainer instead of the raw error.
 */
function rateLimitedFailure(message: string): boolean {
  const held = message.toLowerCase();
  return (
    (held.includes('rate') && held.includes('limit')) ||
    held.includes('rate-limited') ||
    held.includes('rate_limited') ||
    held.includes('all accounts')
  );
}

/**
 * Whether the core says a turn is running on `slot`, read from the connection's
 * own store.
 *
 * **This is the live answer, and the record a page draws is not.** The store
 * carries every frame the moment it lands, where a record is written once per
 * painted frame - so an event that has to know the state at this instant, like
 * a send deciding whether it started a turn, reads here, and a drawing reads
 * the record. What is held is the subscription's snapshot stepped by the frames
 * since, which is the same fold a seat answered from memory gets.
 *
 * `lastKnown` is the caller's own value, for a subject the connection has no
 * store for and for a tail the store dropped the head of.
 */
export function runningAt(
  connection: Pick<Connection, 'store'>,
  slot: SessionSlot,
  lastKnown: boolean,
): boolean {
  const store = connection.store({ session: slot });
  if (store === undefined) return lastKnown;
  const snapshot = store.snapshot();
  let held = snapshot === null ? lastKnown : runningOf(snapshot);
  // **A dropped tail is not replayed.** The store caps its updates and takes
  // the OLDEST off the front, and the `init` that opens a turn is the front of
  // it - so replaying an incomplete tail can miss the frame that opened the
  // turn and answer from a snapshot the frames since have left behind. The
  // snapshot's own answer is the honest one there. A tail compacted to what
  // this fold reads is not that case: it is complete for its reader.
  if (store.dropped() > 0 && !store.compacted()) return held;
  for (const update of store.updates()) {
    const message = (update as { chat_appended?: { msg?: unknown } }).chat_appended?.msg;
    if (message !== undefined) held = inFlightOf(held, message);
  }
  return held;
}

/**
 * Whether a turn is still being written, which the fold cannot read off its
 * frames: a page read from a turn that has not ended carries no result frame,
 * because the transcript holds none either.
 *
 * Two carriers of the one fact. `live` is a turn the frames built, which stays
 * true until a page or a `settled_turns` delta settles it; `running` is the
 * core's own answer, kept current so a turn that ends can take it back. **This
 * one is the frames' side** - a turn may still take the closing rows of the
 * exchange it was - and [`inFlight`] is the record's, which is what a bar or a
 * new prompt follows.
 *
 * **One copy, because every view folds from the pair**: the turn's own row,
 * the newest row the strip pins, and the keys the draw is seeded with. A view
 * that read them differently would draw the running row of a turn the others
 * have settled.
 */
export function beingWritten(turn: Turn): boolean {
  return turn.live || turn.running === true;
}

/**
 * Whether the record still has this turn in flight: what the running bar draws
 * on, and what decides whether a prompt joins the turn or opens one below it.
 *
 * The record's `false` outranks `live`; a turn opened after the answer carries
 * no mark, so its own bar draws at once.
 */
export function inFlight(turn: Turn): boolean {
  return beingWritten(turn) && turn.running !== false;
}

/**
 * Whether a row is in play: a turn the frames built, a running mark, or the
 * pile's held send.
 *
 * **The trim's cut may not take one.** None of the three has a page behind it,
 * so `more` with no cursor cannot restore it; the cut stops above the first
 * in-play row after the newest page's floor. The same three flags are what the
 * merge keeps out of a page's `rest` (`inPlay` there).
 */
export function inPlayRow(
  row: { live?: boolean; running?: boolean; held?: boolean } | undefined,
): boolean {
  return row !== undefined && (row.live === true || row.running === true || row.held === true);
}

/** What the chat draws from. */
export interface Conversation {
  /** Whole turns, oldest first: the order the list draws them in. */
  turns: Turn[];
  /** Whether the first page has landed, which is what tells loading from empty. */
  loaded: boolean;
  /** The handle the page carried for the turns above it, or `null` at the top. */
  cursor: string | null;
  /**
   * When the walk may ask again, after a page that came back empty.
   *
   * **An empty page keeps the cursor, so nothing else about the record moves.**
   * A below-floor read that cannot resolve its anchor answers zero rows and a
   * null cursor; the walk stays where it was and the next ask is paced
   * against a beat that doubles per consecutive empty. **The exception is a
   * zero-turn window above a floor**: an empty below-floor read (no rows) that
   * answers no cursor or repeats the cursor it was asked with ends that floor
   * there - the cursor clears and no beat is armed - so the empty copy draws
   * instead of the walk waiting out a beat. A repeated-cursor page that
   * carries rows does not end it. A column filling a fitting room has no
   * scroll to retry on, so it reads this stamp and waits the beat out (#2411).
   */
  reaskAt: number | null;
  /**
   * The walk cursor an older ask went out for, and no landing has moved past.
   *
   * **The fill's one stop** (#2411): a conversation that fits its column has
   * no scroll to retry on, so the fill asks the page above and then has to
   * know when asking the same cursor again would fetch the same page. It
   * lives here with the ask bookkeeping rather than in the column, because
   * every way an ask dies - a refusal, a dropped socket, a swap - is known
   * here first: kept in the column, the mark missed the dropped socket and
   * the fill stayed dead after the reconnect that answered it.
   */
  askedFor: string | null;
  /**
   * How many pages have landed, whichever direction.
   *
   * **The fill's wake.** A landing is when a column learns whether the room
   * still fits, and a reconnect's newest page can answer with the very cursor
   * and turns the record already held - so a trigger keyed on those fields
   * woke for neither the drop nor the page that made the history answerable
   * again. `prepends` counts the older half only, for the list's
   * compensation, and cannot stand in for this.
   */
  pages: number;
  /** The server's own words when it turned the conversation down. */
  refused: string | null;
  /**
   * Whether a newest-page ask is in flight - or any page ask answering a
   * standing refusal, including a zero-turn window's below-floor retry.
   *
   * **The Retry control of a refused conversation that draws no rows reads
   * this** (zero turns, or held turns that fold to no rows). Re-asks the
   * conversation issues on its own - a reopen's return read, a
   * `snapshot_push` fault's read - are not column asks, so the column's own
   * count is blind to them; without this the control would stay enabled and
   * its press would be a silent no-op until the answer landed.
   */
  newestAskInFlight: boolean;
  /**
   * The message JSON held, in bytes, as the walk's window counts it.
   *
   * **A conversation is not held whole**: reading back through a seat keeps
   * every page pulled - a long transcript answers those pulls from the file
   * with no page budget, 55 MB of pages on the #2532 seat at the measured walk
   * point - and coming back to the latest is what trims it. This is what the
   * trim counts (see [`HISTORY_WINDOW_BYTES`]). Exact for what is held: every
   * message counts its own JSON, and the sum is re-taken when a landing,
   * merge or retraction moves the set (see `heldBytes`).
   */
  bytes: number;
  /**
   * Whether the reader follows the newest end, which is the column's own
   * state and not something a comparison can derive: the `auto_scroll` state
   * the view this client replaced kept, with its transitions.
   */
  following: boolean;
  /**
   * The claude session id this conversation runs as, once the wire says.
   *
   * **A saved place is the seat's AND the occupant's.** The id names the
   * conversation behind the slot: a `/new` or a `/resume` swaps the occupant
   * and leaves the slot alone, so a place recorded under the id that left is
   * not the successor's - and a place recorded before any id was known is
   * the arriving one's, which is why the id is carried here rather than
   * assumed at the entry. `null` until a frame or a snapshot names it.
   */
  sessionId: string | null;
  /**
   * Whether the reader's OWN send is what armed the follow.
   *
   * **The one arm that may move a reader who is not at the foot**: a send puts
   * the foot under their eyes wherever they were, and every other arm - the
   * entry, a return to the foot, the fit - happens with the reader already
   * there. The fold is where a frame is known to be the reader's own, so the
   * mark lives on the record and the column reads it as the pin's exception.
   * Any other arm, and every scroll away, clears it.
   */
  send_armed: boolean;
  /**
   * How many landings have put rows ABOVE the held top: an older page, or a
   * cut's re-fetch restoring the turns a trim took from the newest page -
   * **an empty one included**, because the column's ask it answers was still
   * one the column is holding.
   *
   * A count rather than a flag because one landing has to be told from the
   * next, and a flag that goes back to `false` reads the same twice. It is the
   * list's head-movement signal, **not** what settles the column's asks: a
   * crossing landing can settle an ask while leaving the head where it was
   * (`settledAsks`). Nor is it what the list is told: the compensation is
   * written for rows arriving ABOVE the reader, and applying it to a turn
   * appended below them moves them by that row's height, which is the one
   * thing this page must not do. The list reads the change itself (see
   * `HEAD_MOVED`).
   */
  prepends: number;
  /**
   * How many settlement events for asks the COLUMN issued this conversation
   * reported: one per page answer (live or a superseded crossing answer) and
   * one per crossing refusal, plus one for a whole-debt clear (a refusal, a
   * dropped socket, or an occupant swap) when any column ask was still held.
   *
   * **The column keeps a count of the asks it is holding, and this is what
   * drains it one at a time.** A page answer drains one even when its landing
   * folds into position and leaves `prepends` untouched, which is the case a
   * count tied to the head movement missed for the life of the seat. Asks the
   * conversation issues on its own - a return's refresh, a `walkTo` step, the
   * fresh-fill pull in `takePage` - stay off this count, so their settlements
   * cannot drain an ask the column is still holding. A whole-debt clear bumps
   * this once while `dropped` resets the column's whole outstanding count.
   */
  settledAsks: number;
  /**
   * How many asks this conversation was told to forget - a dropped socket, a
   * refusal, or an occupant swap (`replaced` calls `forgot` when an ask is in
   * flight or a token is still owed) - and no page will ever answer.
   *
   * **The column keeps a count of the asks it is holding, and this is what
   * clears the rest of it.** A forgotten ask settles the debt whole, because
   * everyone waiting on it has no page coming - so without this the column's
   * own count outlives the ask, and everything gated on it (the prepend
   * compensation, and the anchor's restore standing out of its way) stays on
   * for the life of the seat.
   */
  dropped: number;
}

/** A conversation nothing has answered yet. */
export const NOTHING: Conversation = {
  turns: [],
  loaded: false,
  cursor: null,
  bytes: 0,
  reaskAt: null,
  askedFor: null,
  pages: 0,
  refused: null,
  newestAskInFlight: false,
  following: true,
  sessionId: null,
  send_armed: false,
  prepends: 0,
  settledAsks: 0,
  dropped: 0,
};

/**
 * Whether a conversation is floor-waiting: a loaded zero-turn window above a
 * floor, with a cursor naming the history below it and no refusal.
 *
 * **A zero-row page carrying a cursor is a tail window, not an empty seat.**
 * A tail window is the server's held copy of a seat rebuilt from a window
 * whose front is a cut; when it holds no chat rows the page it serves is
 * empty and its cursor names the floor - the tail window's oldest edge.
 * Older history lives only in the transcript and draws above the tail in the
 * column, so the client sends a below-floor read: `more` with
 * `before=<floor cursor>`. A newest page ask on a rebuilt tail answers the
 * same empty tail window again.
 *
 * `floorWaiting` is the condition shared by the chat fold (which sends the
 * below-floor read) and the column (which draws the read wait rather than the
 * empty copy while it is owed).
 */
export function floorWaiting(held: Conversation): boolean {
  return held.loaded && held.turns.length === 0 && held.cursor !== null && held.refused === null;
}

/**
 * What names a turn the fold did not.
 *
 * **The turn's FIRST message id**, because a turn can grow: a frame that draws
 * nothing joins the turn it arrived in, and a name digested from the whole
 * message list then disagrees with the page that repeats the grown turn - the
 * row already held is left where it is and the turn draws twice.
 *
 * The digest is the fallback for a message with no id, and it is not a hash
 * for safety: the worst a collision does is hand two turns one name, which is
 * what the ordinal in `nameIn` is for.
 */
function nameOf(messages: unknown[]): string {
  const id = (messages[0] as { uuid?: unknown } | undefined)?.uuid;
  if (typeof id === 'string' && id !== '') return `turn-${id}`;
  return digest(messages);
}

/**
 * A digest of a turn's whole content, for a turn whose first message has no id.
 *
 * **Not a substitute for `nameOf`**: it covers every message, so a turn that
 * GROWS takes a different name from one that does not - the rename `nameOf`
 * exists to prevent. It is reached only by a page whose turn opens on a
 * message with no id, which the wire does not send, and nothing covers it.
 */
function digest(messages: unknown[]): string {
  const text = JSON.stringify(messages) ?? '';
  // FNV-1a, 32 bits: small, deterministic, and this is a name rather than a
  // fingerprint - nothing is protected by it.
  let hash = 0x811c9dc5;
  for (let at = 0; at < text.length; at += 1) {
    hash ^= text.charCodeAt(at);
    hash = Math.imul(hash, 0x01000193);
  }
  return `turn-${(hash >>> 0).toString(16)}`;
}

/**
 * A name for one turn, given the names already taken.
 *
 * The fold's own name where it gave one. A name already held takes an ordinal
 * rather than displacing the row that has it: keys are assigned once and never
 * revisited, so a page repeating a turn cannot rename the one the reader is
 * looking at.
 */
function nameIn(turn: PageTurn, taken: { has(name: string): boolean }): string {
  const base = turn.key ?? nameOf(turn.messages);
  if (!taken.has(base)) return base;
  for (let nth = 2; ; nth += 1) {
    const candidate = `${base}#${nth}`;
    if (!taken.has(candidate)) return candidate;
  }
}

/**
 * A live turn's name, from the frame that opened it.
 *
 * The frame's own id where it carries one. A turn still being written has no
 * settled content to digest, and digesting what it has would rename it on
 * every frame - so its name has to come from something that does not grow. The
 * ordinal is the fallback for a frame with no id at all, and it is read once:
 * a turn named `live-3` keeps that name even after older turns are prepended
 * under it.
 */
function liveName(message: unknown, at: number): string {
  const id = (message as { uuid?: unknown } | null)?.uuid;
  return typeof id === 'string' && id !== '' ? `live:${id}` : `live:${at}`;
}

/** The messages of one frame, which is what a turn's own content is. */
function messagesOf(turn: PageTurn): unknown[] {
  return Array.isArray(turn.messages) ? turn.messages : [];
}

/**
 * The newest stamp a run of frames carries, in ms with its fraction kept whole
 * (see [`wireStampMs`]), or `null` when none parses.
 *
 * A turn's END, for asking whether a newer one follows it: the stamps are the
 * CLI's own, on every frame, so two slices of one conversation order
 * themselves without sharing a frame or a name.
 */
function newestStampMs(messages: readonly unknown[]): number | null {
  let newest: number | null = null;
  for (const message of messages as Array<{ timestamp?: unknown }>) {
    const at = wireStampMs((message as { timestamp?: unknown } | null)?.timestamp);
    if (at === null) continue;
    if (newest === null || at > newest) newest = at;
  }
  return newest;
}

/**
 * The oldest stamp in a list of messages, or `null` when none carries one.
 *
 * Read against a page's rows, a held turn's oldest stamp is its opening: a
 * turn that opened before every row the page carries is older than the page.
 */
function oldestStampMs(messages: readonly unknown[]): number | null {
  let oldest: number | null = null;
  for (const message of messages as Array<{ timestamp?: unknown }>) {
    const at = wireStampMs((message as { timestamp?: unknown } | null)?.timestamp);
    if (at === null) continue;
    if (oldest === null || at < oldest) oldest = at;
  }
  return oldest;
}

/**
 * Place a superseded crossing page's turns into the held order by origin,
 * stamp and key.
 *
 * A superseded crossing whose cursor or stamps disagree with what is held is
 * not the page that sits just above or below the window, so far-side placement
 * would invert the history. `heldOrder` is the held turns to weave the page
 * into, `drawn` is the page's turns being placed, and `originTurns` is the
 * held turns whose positions give a matching turn its place (the page merge
 * has already folded every matched frame onto the held turn's own key).
 *
 * The ordering rule, first match wins:
 * - when both turns came from the crossing page, keep the page's own order;
 * - a drawn turn that matches a held turn takes that held turn's place by
 *   origin order;
 * - otherwise two turns that both carry a stamp order by stamp, and equal
 *   stamps keep the row already standing first;
 * - otherwise a drawn unstamped turn and an unowned unstamped held turn order
 *   by turn key;
 * - otherwise the pair is not comparable - one side has a stamp or a held
 *   origin the other lacks - so the standing order is kept and the drawn
 *   turn goes after the row it cannot be placed against.
 *
 * **Drawn turns keep the page's own order without exception.** Each drawn
 * turn is placed after the drawn turn before it, and its order against the
 * held turns is decided only against the held turns that follow that one.
 * When the page's stamps contradict its order, page order wins among the
 * drawn turns, so a drawn turn can sit past held rows its own stamp would
 * have put it before rather than jump ahead of the drawn turn before it.
 *
 * `adoptedFloor` marks the adopted-floor placement. A drawn unstamped turn
 * with no held origin lands before the unstamped held rows it cannot
 * key-order rather than comparing opaque turn keys; against a stamped held
 * row the mixed pair stays not comparable and the drawn turn lands after it.
 * Crossing placement keeps the narrower both-origin-less key rule.
 */
function placeCrossing(
  heldOrder: readonly Turn[],
  drawn: readonly Turn[],
  originTurns: readonly Turn[],
  adoptedFloor = false,
): Turn[] {
  const heldAt = new Map<string, number>();
  originTurns.forEach((turn, index) => {
    if (!heldAt.has(turn.key)) heldAt.set(turn.key, index);
  });
  const originOf = (turn: Turn): number | null => heldAt.get(turn.key) ?? null;
  const placed: Array<{
    turn: Turn;
    stamp: number | null;
    origin: number | null;
  }> = heldOrder.map((turn) => ({
    turn,
    stamp: newestStampMs(turn.messages),
    origin: originOf(turn),
  }));
  // The last drawn row's index: each drawn row is inserted after it, so the
  // scan starts past it and sees held rows only.
  let lastDrawn = -1;
  for (const row of drawn) {
    const entry = {
      turn: row,
      stamp: newestStampMs(row.messages),
      origin: originOf(row),
    };
    let at = placed.length;
    for (let index = lastDrawn + 1; index < placed.length; index += 1) {
      const other = placed[index];
      if (other === undefined) continue;
      let before: boolean;
      if (entry.origin !== null && other.origin !== null && entry.origin !== other.origin) {
        before = entry.origin < other.origin;
      } else if (entry.stamp !== null && other.stamp !== null && entry.stamp !== other.stamp) {
        before = entry.stamp < other.stamp;
      } else if (entry.stamp === null && other.stamp === null) {
        if (adoptedFloor) {
          before = entry.origin === null;
        } else if (entry.origin === null && other.origin === null) {
          before = entry.turn.key < other.turn.key;
        } else {
          before = false;
        }
      } else {
        before = false;
      }
      if (before) {
        at = index;
        break;
      }
    }
    placed.splice(at, 0, entry);
    lastDrawn = at;
  }
  return placed.map((entry) => entry.turn);
}

/**
 * A wire stamp in milliseconds, with its fraction kept whole.
 *
 * `Date.parse` drops sub-millisecond digits and the CLI stamps frames with
 * six, so two counters inside one millisecond would compare equal and a page
 * cut between them could not be told from one after it.
 */
function wireStampMs(stamp: unknown): number | null {
  if (typeof stamp !== 'string' || stamp === '') return null;
  const at = Date.parse(stamp);
  if (!Number.isFinite(at)) return null;
  const fraction = /\.(\d+)/.exec(stamp);
  if (fraction === null) return at;
  return Math.trunc(at / 1000) * 1000 + Number(`0.${fraction[1]}`) * 1000;
}

/**
 * A counter frame's own stamp, in ms, or `null` when it is not a counter or
 * carries no stamp this client can place it by.
 */
function counterStampMs(message: unknown): number | null {
  const frame = message as { type?: unknown; subtype?: unknown; timestamp?: unknown } | null;
  if (frame?.type !== 'system' || frame.subtype !== 'thinking_tokens') return null;
  return wireStampMs(frame.timestamp);
}

/** The stamps a page's folded counter run covers. */
interface FoldedRun {
  from: number;
  through: number;
}

/**
 * The stamps a page's folded counter run covers, when `message` is one.
 *
 * A page serves a turn's counter storm as one frame carrying the summed
 * growth, `folded_frames` saying how many frames the one stands for and
 * `folded_from` naming where the run starts. **Both ends are needed**: a page
 * can open on a turn's suffix, so counters above its first one are ones it
 * never carried and a client's held copy must keep them. A counter with no
 * such count is a live frame (the stream folds a flush's run but not a page's
 * turn), which covers only itself.
 */
function foldedRunMs(message: unknown): FoldedRun | null {
  const frame = message as {
    type?: unknown;
    subtype?: unknown;
    timestamp?: unknown;
    folded_frames?: unknown;
    folded_from?: unknown;
  } | null;
  if (frame?.type !== 'system' || frame.subtype !== 'thinking_tokens') return null;
  if (typeof frame.folded_frames !== 'number' || frame.folded_frames < 2) return null;
  const through = wireStampMs(frame.timestamp);
  const from = wireStampMs(frame.folded_from);
  if (from === null || through === null || from > through) return null;
  return { from, through };
}

/** Whether a held counter's stamp falls inside one of the runs. */
function withinRuns(runs: readonly FoldedRun[], stamped: number | null): boolean {
  return stamped !== null && runs.some((run) => run.from <= stamped && stamped <= run.through);
}

/** A frame's own id, or `null` when it carries none. */
function uuidOf(message: unknown): string | null {
  // **A delivered mid-turn prompt is carried by its attachment, and the id on
  // that row is the CLI's own.** The prompt's id - the one the forged row and
  // its lifecycle frames were sent under - rides the block instead, so a
  // reconciliation that read only the row's field would take the client's row
  // and the page's copy for two different messages, and draw one prompt twice.
  const frame = message as { uuid?: unknown; message?: { content?: unknown } } | null;
  const blocks = Array.isArray(frame?.message?.content) ? frame.message.content : [];
  for (const block of blocks) {
    const entry = block as { type?: unknown; source_uuid?: unknown } | null;
    if (entry?.type !== 'queued_command') continue;
    if (typeof entry.source_uuid === 'string' && entry.source_uuid !== '') {
      return entry.source_uuid;
    }
  }
  const id = frame?.uuid;
  return typeof id === 'string' && id !== '' ? id : null;
}

/**
 * The plain user row a trigger draws as when no frame forged one: the words
 * the queue announcement carried, under the prompt's own id - which is what
 * pairs it with the page's later copy of the same message.
 */
function triggerRow(uuid: string, text: string): unknown {
  return {
    type: 'user',
    uuid,
    message: { role: 'user', content: [{ type: 'text', text }] },
  };
}

/**
 * What one frame says, when it is a person's own words.
 *
 * The words are read from both carriers a prompt travels in: the frame's own
 * text blocks, and the `queued_command` block a page holds a mid-turn prompt
 * in.
 */
function wordsOf(message: unknown): string[] {
  const words: string[] = [];
  if ((message as { type?: unknown } | null)?.type !== 'user') return words;
  const content = (message as { message?: { content?: unknown } | null } | null)?.message?.content;
  if (!Array.isArray(content)) return words;
  for (const block of content) {
    const text = (block as { text?: unknown } | null)?.text;
    if (typeof text === 'string' && text !== '') words.push(text);
  }
  const queued = queuedWords(message);
  if (queued !== null) words.push(queued);
  return words;
}

/**
 * A list of frames, indexed so a copy can be asked what it already carries.
 *
 * **The scans were the cost.** Asking whether a list holds a frame meant
 * walking it, and the merge asks once per frame in the other list - so a
 * repeated row's reconcile was O(frames squared) and the walk's check was
 * O(frames x rows x frames). Measured 2026-10-09: 127-260 ms of main thread
 * on a return. Indexing each list once makes every question a lookup, and the
 * frame's own extraction - the id, the words - happens once per frame rather
 * than once per comparison.
 *
 * The frame's own id where it has one. **A frame with no id is found by what
 * it says**, so an absent id read as "not carried" adds the same row a second
 * time. The copy is asked whether it says these words in any of its frames
 * rather than whether it says only them - the fold's own turns carry more than
 * one user row, and a comparison against the whole row finds neither of them.
 * A frame with neither an id nor words - a tool result, a thought - is never
 * found this way, which repeats it rather than dropping it. **A task ending is
 * the one exception read below**: it is a completion, whose words `wordsOf`
 * leaves out because nobody typed them, so it is found by the whole envelope
 * it carries instead.
 *
 * `prose` narrows the two arms a frame with no id has - its ending's envelope
 * and its words - at the one call site that says why: an id is unique and
 * needs no guard, while words and endings are what a delivery row shares with
 * the page's copy of it, and a turn matched by a shared frame is an exchange -
 * two turns that merely end the same task are not one.
 *
 * **`add` is what keeps a grown list honest.** Rows grow after an index is
 * built - the queued-prompt join pushes into a row's frames while asking the
 * same list what it carries - and an index that only read its constructor
 * would answer for a list that no longer exists.
 */
export class Frames {
  private readonly ids = new Set<string>();
  /**
   * The word lists, keyed by their JSON.
   *
   * **Not a joined string**: `["a\u0000b"]` and `["a","b"]` would key alike,
   * and a frame found by words it does not carry is a frame dropped from the
   * page that carried it.
   */
  private readonly said = new Set<string>();

  /**
   * The task endings this list carries, keyed by their whole envelope.
   *
   * The id-less copy a page forges to end a call is a completion, so
   * `wordsOf` leaves it out and the two faces above cannot find it: every
   * landing appended it again (#2496). The envelope rather than the summary,
   * because two tasks can end with the same words.
   */
  private readonly endings = new Set<string>();
  /**
   * The stamp ranges this list's folded counter runs cover.
   *
   * A page serves a counter storm as one frame, so a held row's raw counters
   * are frames the page already accounts for - and a merge that read them as
   * missing would put their growth back beside the page's total and double
   * it. **A range, not one instant**: a page can open on a turn's suffix, so
   * a counter below the page's run is one it never carried and the held copy
   * keeps it.
   */
  private readonly covers: FoldedRun[] = [];

  constructor(messages: unknown[]) {
    for (const message of messages) this.add(message);
  }

  /**
   * Take one more frame into the index, for a list that has grown.
   *
   * All three faces - id, ending and words - so an id-bearing frame still
   * answers an id-less copy's ending or words question; and a folded counter
   * run's stamp range, which a merge reads beside them.
   */
  add(message: unknown): void {
    const id = uuidOf(message);
    if (id !== null) this.ids.add(id);
    const ending = completionText(message);
    if (ending !== null) this.endings.add(ending);
    const words = wordsOf(message);
    if (words.length > 0) this.said.add(JSON.stringify(words));
    const run = foldedRunMs(message);
    if (run !== null) this.covers.push(run);
  }

  /** Whether the list this indexes holds `message`. */
  carries(message: unknown, prose = true): boolean {
    // **A folded copy is answered by containment, never by its end.** Its id
    // is its newest counter's, which a page carrying that counter RAW would
    // otherwise read as holding the whole run - so a folded frame is carried
    // only by a run that covers all of it.
    const folded = foldedRunMs(message);
    if (folded !== null) {
      return this.covers.some((run) => run.from <= folded.from && folded.through <= run.through);
    }
    if (this.covers.length > 0 && withinRuns(this.covers, counterStampMs(message))) {
      return true;
    }
    const id = uuidOf(message);
    if (id !== null) return this.ids.has(id);
    if (!prose) return false;
    const ending = completionText(message);
    if (ending !== null) return this.endings.has(ending);
    const words = wordsOf(message);
    return words.length > 0 && this.said.has(JSON.stringify(words));
  }
}

/**
 * `base`'s order with the frames only `other` has put back where `other` had
 * them.
 *
 * **Appending them is a reorder the reader sees.** A page built from the
 * transcript can lack frames the live fold holds - a hook's own row is one the
 * file keeps as an attachment the read used to drop - and a landing that
 * parked the held-only rows at the end moved every row the page never carried
 * (measured: four SessionStart hook rows jump from the head of a turn to its
 * tail on one landing). `base`'s order is kept for what it carries; each
 * frame only `other` carries goes back beside the frame that preceded it in
 * `other`, so a row the other side says nothing about does not move.
 *
 * **The two sides are symmetric where folded counters are concerned**, and
 * either may be the page or the held row: a counter inside a folded run on
 * the OTHER side is one that side already counts and is not offered, and a
 * counter inside a run on the offered side is dropped from `other`. A folded
 * run is matched by its stamp range, never by its id - its id is its newest
 * counter's, which the other side may carry raw without carrying the run.
 */
function interleave(base: unknown[], other: unknown[]): unknown[] {
  /**
   * The stamp ranges `other`'s folded runs cover.
   *
   * A base frame inside one is a counter `other` already counts - a page's
   * front moving inside the same long run between two landings is the shape -
   * and keeping it beside that run's sum would draw the growth twice. So it
   * is not offered at all; a folded base frame is covered only when an
   * `other` run covers all of it.
   */
  const otherCovers: FoldedRun[] = [];
  for (const message of other) {
    const run = foldedRunMs(message);
    if (run !== null) otherCovers.push(run);
  }
  const offered =
    otherCovers.length === 0 ? base : base.filter((message) => !insideRun(otherCovers, message));
  // Where each offered frame the other side also carries sits. **The same
  // three faces `Frames` answers by** - id, the ending's envelope, then the
  // words - so a frame the other side carries under an id-less copy is
  // placed, not inserted beside itself.
  const whereOf = frameIndex(offered);
  /**
   * The stamp ranges the offered side's folded counter runs cover.
   *
   * An `other` counter inside one is a frame that side already counts, and
   * one placed beside that sum would draw the growth twice. It is not a frame
   * `other` uniquely has, so it is placed nowhere.
   */
  const covers: FoldedRun[] = [];
  for (const message of offered) {
    const run = foldedRunMs(message);
    if (run !== null) covers.push(run);
  }
  /** The other-only frames that follow the offered frame at a given index. */
  const after = new Map<number, unknown[]>();
  let anchor = -1;
  const hold = (message: unknown): void => {
    const bucket = after.get(anchor) ?? [];
    bucket.push(message);
    after.set(anchor, bucket);
  };
  for (const message of other) {
    // **A folded run is placed by its range, never by its id.** Its id is its
    // newest counter's, which the offered side may carry raw without carrying
    // the run - reading that as a copy would drop the run's head. It is the
    // offered side's only when one of its runs covers ALL of it; otherwise it
    // is other-only and goes where the frames before it put it.
    const folded = foldedRunMs(message);
    if (folded !== null) {
      if (covers.some((run) => run.from <= folded.from && folded.through <= run.through)) continue;
      hold(message);
      continue;
    }
    if (covers.length > 0 && withinRuns(covers, counterStampMs(message))) continue;
    const where = whereOf(message);
    if (where !== undefined) {
      // **Never backwards**: a frame whose copy sits earlier than the last
      // anchor is placed where the walk has reached, not before it.
      anchor = Math.max(anchor, where);
      continue;
    }
    hold(message);
  }
  const out: unknown[] = [...(after.get(-1) ?? [])];
  offered.forEach((message, index) => {
    out.push(message);
    const bucket = after.get(index);
    if (bucket !== undefined) out.push(...bucket);
  });
  return out;
}

/**
 * `merged`, less the frames this landing's page carries in another of its rows.
 *
 * **The live fold and the page's fold can cut one turn at different rows** - a
 * delivery's result ends a CLI turn where the transcript fold keeps one - so a
 * held frame between the two cuts is already drawn by another row of the page,
 * and adding it here draws that stretch twice.
 *
 * `here` is the row being merged, kept whatever the page says; everything else
 * survives only if the page carries it nowhere, which is the frame no read can
 * restore. An id-less frame is never dropped: its `carries` answer is its
 * words, and two task endings can say the same words.
 */
function outsidePage(merged: unknown[], here: Frames, fromPage: Frames): unknown[] {
  const kept = merged.filter((message) => {
    if (here.carries(message)) return true;
    return uuidOf(message) === null || !fromPage.carries(message);
  });
  // Handing back the array itself when nothing went keeps a row the reader is
  // looking at the object it was.
  return kept.length === merged.length ? merged : kept;
}

/**
 * The held turns whose exchange starts inside this page row, before `match`'s.
 *
 * **A row the server joined two exchanges into is not evidence either is
 * outside the page.** A prompt no row opens - a `prompt_under` from another
 * client, a delivery - leaves the server's own fold with nothing to open its
 * turn at, so its page carries that exchange inside the row above it. The
 * exchange's frames put it in the row; the ids say whose, because two
 * exchanges can say the same words.
 *
 * Only one that starts earlier counts: the row's order is the exchange order,
 * so the earlier exchange is the row's front.
 *
 * **And only a row that cannot be the match's own.** A row carrying the
 * frame the match opened on is that exchange's row, however many of its
 * frames the page was read too early for; a turn the row does not carry the
 * opening of is a row the server could not open, which is the shape this
 * whole cut is for.
 */
function carriedBefore(
  copy: unknown[],
  turns: readonly Turn[],
  match: Turn,
  placed: ReadonlyMap<Turn, number>,
): Turn[] {
  const opening = match.messages[0] === undefined ? null : uuidOf(match.messages[0]);
  if (opening !== null && copy.some((message) => uuidOf(message) === opening)) return [];
  const matchFrames = framesFor(match);
  const matchAt = copy.findIndex((message) => matchFrames.carries(message, false));
  if (matchAt <= 0) return [];
  const picked: Turn[] = [];
  for (const turn of turns) {
    if (turn === match || placed.has(turn)) continue;
    const frames = framesFor(turn);
    const at = copy.findIndex((message) => frames.carries(message, false));
    if (at >= 0 && at < matchAt) picked.push(turn);
  }
  return picked;
}

/**
 * The row's copy cut into the exchanges it carries, one piece per owner.
 *
 * Cut where each owner's first frame sits, in the row's own order; the frames
 * above the first cut belong to the first piece, so nothing this copy carries
 * is dropped. An owner with no frame in the copy takes no piece.
 */
function splitCarried(
  copy: unknown[],
  owners: readonly Turn[],
): Array<{ turn: Turn; messages: unknown[] }> {
  const starts = owners
    .map((turn) => {
      const frames = framesFor(turn);
      return { turn, at: copy.findIndex((message) => frames.carries(message, false)) };
    })
    .filter((held) => held.at >= 0)
    .sort((one, other) => one.at - other.at);
  return starts.map((held, index) => ({
    turn: held.turn,
    messages: copy.slice(index === 0 ? 0 : held.at, starts[index + 1]?.at ?? copy.length),
  }));
}

/**
 * Where a list answers a frame: its id, a task ending's envelope, then its
 * words - the same three faces [`Frames`] carries a frame by.
 */
function frameIndex(frames: readonly unknown[]): (message: unknown) => number | undefined {
  const byId = new Map<string, number>();
  const byEnding = new Map<string, number>();
  const byWords = new Map<string, number>();
  frames.forEach((message, index) => {
    const id = uuidOf(message);
    if (id !== null && !byId.has(id)) byId.set(id, index);
    const ending = completionText(message);
    if (ending !== null && !byEnding.has(ending)) byEnding.set(ending, index);
    const words = wordsOf(message);
    if (words.length > 0) {
      const key = JSON.stringify(words);
      if (!byWords.has(key)) byWords.set(key, index);
    }
  });
  return (message) => {
    const id = uuidOf(message);
    if (id !== null) return byId.get(id);
    const ending = completionText(message);
    if (ending !== null) return byEnding.get(ending);
    const words = wordsOf(message);
    return words.length > 0 ? byWords.get(JSON.stringify(words)) : undefined;
  };
}

/** Whether a folded run counts this frame: a run by range, a counter by stamp. */
function insideRun(runs: readonly FoldedRun[], message: unknown): boolean {
  const folded = foldedRunMs(message);
  if (folded !== null) {
    return runs.some((run) => run.from <= folded.from && folded.through <= run.through);
  }
  return withinRuns(runs, counterStampMs(message));
}

/**
 * `target` with the rows of `copy` put where the PAGE puts them.
 *
 * **The page is the authority once it lands** (#3073): a cold reload, the
 * phone and the web draw only what the read recorded, so a frame both cuts
 * carry goes where the read put it - even where the live fold drew it first -
 * and the landing is the one move that row makes. `order` is the page's own
 * flattened messages up to and including this row, which is what carries a
 * frame across a page-row boundary: a delivery whose row the read cut into
 * the NEXT page row belongs after the call the previous row ends on, and a
 * row-local order has no way to say so.
 *
 * Frames only the live cut has keep their places and anchor the rest; a frame
 * the page never had is placed by its page row's neighbours. **The fold is
 * `interleave`'s**: a page row's folded counter run replaces the drawn raw
 * counters it covers, and a drawn run counts the page's raw counters through
 * their own index, so neither is added beside the other.
 */
function rejoin(
  target: unknown[],
  copy: unknown[],
  order: readonly unknown[],
  drawnBefore?: readonly unknown[],
): unknown[] {
  const runs: FoldedRun[] = [];
  for (const message of copy) {
    const run = foldedRunMs(message);
    if (run !== null) runs.push(run);
  }
  const kept = runs.length === 0 ? target : target.filter((message) => !insideRun(runs, message));
  // A counter the drawn row's own folded run already counts is not a frame the
  // page adds: offering it would draw the growth beside the sum.
  const haveRuns: FoldedRun[] = [];
  for (const message of target) {
    const run = foldedRunMs(message);
    if (run !== null) haveRuns.push(run);
  }
  const counted = (message: unknown): boolean => {
    const folded = foldedRunMs(message);
    if (folded !== null) {
      return haveRuns.some((run) => run.from <= folded.from && folded.through <= run.through);
    }
    return withinRuns(haveRuns, counterStampMs(message));
  };
  // Frames the page row carries are re-placed by the page's order, so they are
  // taken out of the fixed part first.
  const page = new Frames(copy);
  const base = kept.filter((message) => !page.carries(message));
  const at = frameIndex(order);
  const position = base.map((message) => at(message) ?? null);
  const baseAt = frameIndex(base);
  /**
   * Where a carried frame currently sits among the fixed frames.
   *
   * **A frame the page says nothing about is an obstacle, not air** (#3073):
   * a drawn-only folded run between two page frames must not be jumped by the
   * later one, because the page cannot place it. So a re-placed frame never
   * moves earlier than the last fixed frame it already follows.
   */
  const baseIndex = new Map<unknown, number>(base.map((message, index) => [message, index]));
  const route = drawnBefore ?? kept;
  const routeAt = frameIndex(route);
  /**
   * The frame with the note this client wrote on the drawn copy, if any.
   *
   * **`forge_note` is this client's own mark** - the wait a drained prompt
   * says on its row - and the transcript never carries it. Replacing the drawn
   * copy with the page's would change the row beyond its id and place, so the
   * note rides across (#3073).
   */
  const heldAt = frameIndex(target);
  const withHeldNote = (message: unknown): unknown => {
    if (typeof message !== 'object' || message === null) return message;
    if ((message as { forge_note?: unknown }).forge_note !== undefined) return message;
    const from = heldAt(message);
    const note =
      from === undefined ? undefined : (target[from] as { forge_note?: unknown }).forge_note;
    return note === undefined ? message : { ...message, forge_note: note };
  };
  const floorOf = (message: unknown): number | undefined => {
    const from = routeAt(message);
    if (from === undefined) return undefined;
    for (let back = from - 1; back >= 0; back -= 1) {
      const index = baseIndex.get(route[back]);
      if (index !== undefined) return index;
    }
    return -1;
  };
  /** Frames to place after one kept index, ordered by where the page had them. */
  const buckets = new Map<number, Array<{ rank: number; message: unknown }>>();
  const add = (after: number, rank: number, message: unknown): void => {
    const bucket = buckets.get(after);
    if (bucket === undefined) buckets.set(after, [{ rank, message }]);
    else bucket.push({ rank, message });
  };
  /** The kept index the page row has reached, which a frame with no page position follows. */
  let last = -1;
  /** The page's position of the frame last placed, which one with none shares. */
  let rank = -1;
  for (let spot = 0; spot < copy.length; spot += 1) {
    const message = copy[spot];
    if (counted(message)) continue;
    const want = at(message);
    if (want !== undefined) rank = want;
    let anchor = last;
    if (want !== undefined) {
      let before: number | null = null;
      let following: number | undefined;
      position.forEach((spot, index) => {
        if (spot === null) return;
        if (spot < want) before = index;
        else if (following === undefined) following = index;
      });
      // A frame that leads the row goes before the first kept frame that
      // follows it; one nothing kept follows goes at the end.
      if (before === null) before = following === undefined ? base.length - 1 : following - 1;
      anchor = before;
    } else {
      // **A frame the page row alone carries is placed by ITS neighbours**
      // (#3073): after the kept frame its row follows, before the one its row
      // leads, and after what is drawn when it has neither - never at the
      // row's front.
      let leadAt: number | undefined;
      for (let next = spot + 1; next < copy.length && leadAt === undefined; next += 1) {
        leadAt = baseAt(copy[next]);
      }
      let behind: number | undefined;
      for (let prev = spot - 1; prev >= 0 && behind === undefined; prev -= 1) {
        behind = baseAt(copy[prev]);
      }
      if (leadAt !== undefined) anchor = Math.max(last, leadAt - 1);
      else if (behind !== undefined) anchor = Math.max(last, behind);
      else anchor = last >= 0 ? last : base.length - 1;
    }
    const floor = floorOf(message);
    if (floor !== undefined) anchor = Math.max(anchor, floor);
    add(anchor, rank, withHeldNote(message));
    last = anchor;
  }
  if (base.length === target.length && buckets.size === 0) return target;
  // Two frames can share an anchor; the page's own order is what ranks them
  // (a frame the page never had keeps the rank of the one before it).
  for (const bucket of buckets.values()) bucket.sort((one, other) => one.rank - other.rank);
  const out: unknown[] = (buckets.get(-1) ?? []).map((entry) => entry.message);
  base.forEach((message, index) => {
    out.push(message);
    const bucket = buckets.get(index);
    if (bucket !== undefined) out.push(...bucket.map((entry) => entry.message));
  });
  // **A landing that moves nothing hands back the row it was given**, so a
  // page saying what is already drawn is not a new object for the list.
  if (out.length !== target.length) return out;
  for (let at = 0; at < out.length; at += 1) if (out[at] !== target[at]) return out;
  return target;
}

/**
 * The run a hook frame belongs to, as the only name both carriers share.
 *
 * **The ids never meet.** The CLI mints three for one run - the attachment
 * row's uuid, the run's live `hook_id` and the live frame's own uuid - so a
 * read's copy and the held frame name different ids for the same hook. The
 * event and the hook's name are what the transcript row and the live frame
 * both carry, and they are what a landing pairs on.
 */
function hookRunName(message: unknown): string | null {
  const frame = message as {
    type?: unknown;
    subtype?: unknown;
    hook_event?: unknown;
    hook_name?: unknown;
  } | null;
  // **Any frame of the run names it**, not only the response: a run that has
  // started and not yet settled is still a run, and the page's copy of it
  // pairs just the same.
  if (
    frame?.type !== 'system' ||
    (frame.subtype !== 'hook_started' &&
      frame.subtype !== 'hook_progress' &&
      frame.subtype !== 'hook_response')
  ) {
    return null;
  }
  const event = typeof frame.hook_event === 'string' ? frame.hook_event : '';
  const name = typeof frame.hook_name === 'string' ? frame.hook_name : '';
  return `${event}\u0000${name}`;
}

/** Whether a frame is the transcript read's copy of a hook run. */
function isTranscriptCopy(message: unknown): boolean {
  return (message as { transcript?: unknown } | null)?.transcript === true;
}

/**
 * One row per hook run when a read's copy lands on held live frames.
 *
 * **Pairing by run, because the ids cannot pair it.** A page carries the
 * transcript's copy of each SessionStart run under its own uuid, while the
 * held turn carries the live frame under the live id - two names for one run,
 * so appending the page's copy draws the run twice. The held frame is kept
 * (its id is what the row on screen is keyed by); the read's copy is dropped.
 * A page that lands with no live run of that name keeps its copy, which is how
 * a fresh load draws the run at all.
 */
function pairHookRuns(messages: unknown[]): unknown[] {
  // **Run for run, not name for name.** Every SessionStart hook of one launch
  // is named alike, so a name that any live frame carries cannot pair a whole
  // batch by itself: a reconnect mid-burst leaves fewer live runs than the
  // page's copies, and the extras are runs the reader has never seen. The live
  // ids are what count them - one per run, whichever frame carried it - and
  // only that many copies are dropped.
  const runs = new Map<string, number>();
  const ids = new Map<string, Set<string>>();
  for (const message of messages) {
    const name = hookRunName(message);
    if (name === null || isTranscriptCopy(message)) continue;
    const id = liveHookId(message);
    if (id === null) continue;
    const seen = ids.get(name) ?? new Set<string>();
    if (seen.has(id)) continue;
    seen.add(id);
    ids.set(name, seen);
    runs.set(name, seen.size);
  }
  if (runs.size === 0) return messages;
  return messages.filter((message) => {
    const name = hookRunName(message);
    if (name === null || !isTranscriptCopy(message)) return true;
    const left = runs.get(name) ?? 0;
    if (left <= 0) return true;
    runs.set(name, left - 1);
    return false;
  });
}

/** The run a live hook frame belongs to, as the live path names it. */
function liveHookId(message: unknown): string | null {
  const frame = message as { hook_id?: unknown; uuid?: unknown } | null;
  if (typeof frame?.hook_id === 'string' && frame.hook_id !== '') return frame.hook_id;
  return typeof frame?.uuid === 'string' && frame.uuid !== '' ? frame.uuid : null;
}

/**
 * Whether a frame opens a turn of its own rather than joining the live one:
 * what a person said.
 *
 * **A user row is the ordinary opener**, matching the transcript fold
 * (`TurnScan::opens` answers false for every Assistant frame): an assistant
 * frame above a settled turn joins it, and a user frame above a running one
 * joins it too. `last === undefined` is the one arm beside it - a seat with no
 * turn at all opens one at the first frame that draws, pre-existing and
 * pinned by its own test. **And a frame the fold draws nothing out of is not
 * a row at all**, whichever branch it takes - a call's own result arrives in
 * a user frame and draws nothing on its own, which is what holds a call and
 * the frames that update it in one turn.
 *
 * The exception is {@link completesTask}: a background completion is a turn
 * the CLI ran, and its live carrier is a system frame rather than a user row.
 */
function opensATurn(message: unknown): boolean {
  const type = (message as { type?: unknown } | null)?.type;
  return type === 'user';
}

/**
 * Whether a frame is the live carrier of a background completion.
 *
 * **One event, two carriers.** The CLI persists a completion as a user row
 * holding the notice XML, and the read fold opens its turn there. The live
 * wire sends `system/task_notification` and no user row at all (see
 * `backgrounded_bash_lifecycle.jsonl`), so the live fold opens at this frame
 * or the two paths disagree about where a turn begins (#3054). An agent's
 * ending opens no turn in either fold: its row is the dispatch row, in the
 * turn that opened the instance. **A dispatched frame opens no turn either**:
 * a sub-agent's own task notification is parented to the dispatch, the read
 * fold skips it through `is_dispatched`, and here it joins the enclosing
 * turn instead of opening a phantom one.
 */
function completesTask(message: unknown): boolean {
  if (isDispatched(message)) return false;
  const held = message as { type?: unknown; subtype?: unknown } | null;
  return held?.type === 'system' && held.subtype === 'task_notification';
}

/** The call a completion names, or null when the frame names none. */
function completedCall(message: unknown): string | null {
  const call = (message as { tool_use_id?: unknown } | null)?.tool_use_id;
  return typeof call === 'string' && call !== '' ? call : null;
}

/**
 * Whether a turn still waits on a tool call: a call with no result answering
 * it, read off the turn's own frames.
 *
 * **This is the read fold's pressed guard, and the live fold joins by it.**
 * `render` keeps a completion in the turn it landed in only while that turn
 * has a call still out; the live side asks the newest turn. A turn being
 * written with NO call out therefore takes the completion as a head, exactly
 * as the read does - the case a "the turn is writing" guard got wrong, where
 * the live fold joined what a re-read would cut.
 *
 * **The crash shape is the read's own asymmetry.** A call answered nowhere in
 * the file opens a turn on a settled read, while a live fold had already
 * joined the completion to the turn it was running in; no list can settle
 * that one for both.
 */
function waitsOnACall(turn: { messages: readonly unknown[] }): boolean {
  const open = new Set<string>();
  for (const message of turn.messages) {
    for (const block of blocksIn(message)) {
      const held = block as { type?: unknown; id?: unknown; tool_use_id?: unknown };
      if (
        (held.type === 'tool_use' || held.type === 'server_tool_use') &&
        typeof held.id === 'string'
      ) {
        open.add(held.id);
      } else if (
        (held.type === 'tool_result' || held.type === 'server_tool_result') &&
        typeof held.tool_use_id === 'string'
      ) {
        open.delete(held.tool_use_id);
      }
    }
  }
  return open.size > 0;
}

/**
 * Whether a frame is the CLI's interrupt marker: a `user` row it writes
 * INSIDE the turn it ended, right before the failing result. It opens no
 * turn - a turn opened for it separates the call it killed from the report
 * and failure line that answer it (#1323) - the same rule the server's
 * transcript fold keeps (`is_interrupt_marker` in conversation_turns.rs).
 */
function isInterruptMarker(message: unknown): boolean {
  // The CLI writes it as the READER's row: an assistant frame whose prose
  // merely opens with the marker's words is not one - the server's arm is
  // guarded the same way (`!assistant`).
  if ((message as { type?: unknown } | null)?.type !== 'user') return false;
  return blocksIn(message).some((block) => {
    const held = block as { type?: unknown; text?: unknown } | null;
    return held?.type === 'text' && typeof held.text === 'string' && isInterruptText(held.text);
  });
}

/** Whether a frame is a `system` frame, which is a report about a turn rather than part of one. */
function isSystem(message: unknown): boolean {
  return (message as { type?: unknown } | null)?.type === 'system';
}

/** Every content block of a frame, when it carries any. */
function blocksIn(message: unknown): unknown[] {
  const content = (message as { message?: { content?: unknown } } | null)?.message?.content;
  return Array.isArray(content) ? content : [];
}

/** Whether a frame makes a call with `id`, which is what a result answers. */
function makesCall(message: unknown, id: string): boolean {
  for (const block of blocksIn(message)) {
    const held = block as { type?: unknown; id?: unknown };
    if ((held.type === 'tool_use' || held.type === 'server_tool_use') && held.id === id) {
      return true;
    }
  }
  return false;
}

/**
 * The turn holding the call a frame answers, or `null` for a frame that
 * answers nothing.
 *
 * **A call and the result that answers it are one exchange**, so the result
 * belongs in the turn the call was made in and not in the newest one. A
 * drawn frame arriving while a call is out - a delivery opening the next
 * turn - otherwise took the result with it, and the call's own turn never saw
 * an answer: its row said `failed: no result` for a call that had come back
 * cleanly, and the card its result reads was never built (#2201).
 */
function answersAt(turns: readonly Turn[], message: unknown): number | null {
  for (const block of blocksIn(message)) {
    const asked = block as { type?: unknown; tool_use_id?: unknown };
    const id = asked.tool_use_id;
    if (asked.type !== 'tool_result' || typeof id !== 'string') continue;
    // The newest turn first: an id answers the most recent call of that name.
    for (let at = turns.length - 1; at >= 0; at -= 1) {
      const turn = turns[at];
      if (turn === undefined) continue;
      if (turn.messages.some((one) => makesCall(one, id))) return at;
    }
  }
  return null;
}

/**
 * The skill a frame is the body of, or null for every other frame.
 *
 * The CLI injects a skill's body as a user frame; the fold pairs it with the
 * `Skill` call that loaded it, and this is the same reading for the store,
 * which is what keeps the frame in that call's turn.
 */
function skillNameOf(message: unknown): string | null {
  for (const block of blocksIn(message)) {
    const held = block as { type?: unknown; text?: unknown } | null;
    if (held?.type !== 'text' || typeof held.text !== 'string') continue;
    const skill = skillBody(held.text);
    if (skill !== null) return skill.name;
    // The carrier a tool-invoked skill uses: the skill's own markdown, named
    // by its title heading (`# Review Loop`), with no plumbing line.
    const titled = headingNameOf(held.text);
    if (titled !== null) return titled;
  }
  return null;
}

/**
 * Whether a frame is the harness's own line about an image it just read.
 *
 * It arrives as the reader's own row right behind the result that carried the
 * picture; the fold hangs it on the call that read the picture
 * (`imageNoteOf` in its `units.ts`), so the store keeps it in that call's turn
 * rather than letting it open one.
 */
function isImageNote(message: unknown): boolean {
  for (const block of blocksIn(message)) {
    const held = block as { type?: unknown; text?: unknown } | null;
    if (held?.type !== 'text' || typeof held.text !== 'string') continue;
    if (held.text.trim().startsWith('[Image: original ')) return true;
  }
  return false;
}

/** Whether a turn holds a result that carried an image. */
function holdsImageResult(turn: Turn): boolean {
  return turn.messages.some((held) =>
    blocksIn(held).some((block) => {
      const result = block as { type?: unknown; content?: unknown } | null;
      if (result?.type !== 'tool_result' || !Array.isArray(result.content)) return false;
      return result.content.some((inner) => (inner as { type?: unknown } | null)?.type === 'image');
    }),
  );
}

/**
 * The continuation prompt a compaction leaves behind, which nobody typed.
 *
 * It arrives as a user frame right after the boundary frame; the transcript
 * fold keeps it in the boundary's turn (`is_continuation` in
 * `conversation_turns.rs`), so the live path has to place it there too.
 */
function isContinuationPrompt(message: unknown): boolean {
  if ((message as { type?: unknown } | null)?.type !== 'user') return false;
  return blocksIn(message).some((block) => {
    const held = block as { type?: unknown; text?: unknown } | null;
    return (
      held?.type === 'text' &&
      typeof held.text === 'string' &&
      stripEscapes(held.text).startsWith(
        'This session is being continued from a previous conversation',
      )
    );
  });
}

/** Whether a turn holds the boundary a compaction left, which its continuation belongs beside. */
function holdsBoundary(turn: Turn): boolean {
  return turn.messages.some((held) => {
    const frame = held as { type?: unknown; subtype?: unknown } | null;
    return frame?.type === 'system' && frame.subtype === 'compact_boundary';
  });
}

/** Whether a turn holds the `Skill` call a body of `name` belongs to. */
function holdsSkillCall(turn: Turn, name: string): boolean {
  return turn.messages.some((held) =>
    blocksIn(held).some((block) => {
      const use = block as { type?: unknown; name?: unknown; input?: unknown } | null;
      if (use?.type !== 'tool_use' || typeof use.name !== 'string') return false;
      if (use.name.toLowerCase() !== 'skill') return false;
      const want = (use.input as { skill?: unknown } | null)?.skill;
      return typeof want === 'string' && namesSkill(want, name);
    }),
  );
}

/** What a refused mode or model carries, as the wire names the fields. */
interface FailedLine {
  mode?: unknown;
  model?: unknown;
  message?: unknown;
}

/** Whether a frame is a row forge itself minted, which no transcript read
 * carries: the core's own line. A turn of nothing but these is no walk's
 * target, because no page ever answers with one. */
function isForgeNotice(message: unknown): boolean {
  const frame = message as { type?: unknown; subtype?: unknown } | null;
  return frame?.type === 'system' && frame.subtype === 'forge_notice';
}

/** The uuid namespaces forge mints for the prompts it streams, as
 * `forge_sdk::request_id` mints them and `forge-workspace`'s `forge_minted`
 * names them: a reader's own send (`forge_prompt_*`) and the machinery's
 * dispatch (`forge_nudge_*`). */
const FORGE_MINTED_PREFIXES = ['forge_prompt_', 'forge_nudge_'];

/**
 * Whether a frame is one a transcript page may name differently from the
 * frame that streamed it.
 *
 * **The nudge that started the 2026-12-06 walk is the shape.** A dispatch
 * delivered into a running turn is queued by the CLI, which writes the
 * transcript as an attachment carrying the id in `source_uuid`, not as a
 * row - so a page built from the file cannot answer for the turn that
 * streamed under that id. `uuidOf` reads the one name the frame is held
 * under: a queued carrier's `source_uuid` where it has one, else the frame's
 * own `uuid`.
 */
function isForgeMinted(message: unknown): boolean {
  const id = uuidOf(message);
  return id !== null && FORGE_MINTED_PREFIXES.some((prefix) => id.startsWith(prefix));
}

/**
 * Whether a turn a page could carry may be held by this frame.
 *
 * **A turn of nothing but forge's own rows is no walk's target.** The ids
 * forge mints are the ids the CLI presses a delivery into another turn under:
 * a queued dispatch names no turn of its own in the file, which keeps an
 * attachment row whose `source_uuid` carries the prompt id rather than a row
 * under that id. A delivered prompt's row can be re-keyed to its forge id by
 * a read taken inside `rekey_delivered`'s live window, so a page CAN carry
 * that turn - but the wire does not say which delivery opened a turn, and
 * the key is not stable across the window, so a fallback toward a forged
 * target is not taken.
 *
 * **The cost is not one turn of reach.** When every turn in the uncovered
 * stretch is forge-minted there is no target at all, no walk starts, and the
 * stretch waits for the reader's next scroll, which asks the same cursor
 * pages. When a carriable turn lies in the stretch the walk targets the
 * newest such turn: the forge-minted turns newer than it are traversed by
 * the pages the walk fetches but never taken as a target, and the stretch
 * older than the target waits for the reader's next scroll. The alternative
 * - betting a page can carry a forged key - is the 2026-12-06 storm: 96
 * budget-capped pages in 4.3 s, the column's trim cutting them off and the
 * foot following every landing.
 */
function carriable(message: unknown): boolean {
  return !isForgeNotice(message) && !isForgeMinted(message);
}

/** The update's variant name, for the ones the chat acts on. */
function variantOf(update: SessionUpdate): string | null {
  if (typeof update === 'string') return update;
  const [name] = Object.keys(update);
  return name ?? null;
}

/**
 * Record-backed variants Chat still folds below the answered record's coverage.
 *
 * A whole record rebuilds them for the seat store, but Chat draws them from the
 * frame itself into client-only state no snapshot page restores: the failure
 * line, a plan-limit turn error's notice, and the queue announcements whose
 * words can be the only copy of a trigger row. A below-boundary repair must
 * still fold them (rule 25); every other record-backed variant is carried by
 * the snapshot.
 */
const CHAT_FROM_FRAME: ReadonlySet<string> = new Set([
  'connection_failed',
  'prompt_queued',
  'prompt_lifecycle',
  'prompt_cancel_resolved',
  'turn_error',
]);

/** One string field off an externally tagged update's payload. */
function textIn(update: SessionUpdate, variant: string, field: string): string | null {
  if (typeof update === 'string') return null;
  const payload = (update as Record<string, unknown>)[variant];
  if (payload === null || typeof payload !== 'object') return null;
  const value = (payload as Record<string, unknown>)[field];
  return typeof value === 'string' ? value : null;
}

/**
 * What an empty page's retry doubles from. The empty-page pacing is the only
 * timer the conversation keeps: a refused conversation is re-asked only by
 * the reader's next scroll or pull (while an older cursor remains, or while a
 * newest-page trim cut (`pageCut`) stands - its re-fetch asks the newest page
 * with no cursor), the retry control drawn for a refused conversation that
 * draws no rows, a faulted replacement push, reopening the seat, or a
 * reconnect - never by a timer.
 */
const EMPTY_RETRY_MS = 2_000;

/** The longest an empty page's retry waits, however many came in a row. */
const EMPTY_RETRY_MAX_MS = 30_000;

/**
 * How many turn-end deltas may wait for a first load before the oldest go.
 *
 * A defence for a seat whose load never lands; an authoritative snapshot
 * loads the conversation even with an empty page, so the queue normally
 * drains at once and stays empty.
 */
const SETTLED_PENDING_CAP = 64;

/**
 * How many walk STEPS one history walk may ask for before it gives up.
 *
 * **A step is a page asked from the walk's own cursor.** A standing page
 * cut's pay asks the newest page once and spends no step, so one walk can
 * issue at most WALK_PAGES + 1 page asks. **The walk fills the gap between
 * the newest page and the held tail**, which on a live seat is a page or
 * two. A target no page carries would fetch the whole history one page per
 * landing - measured 2026-12-06: 96 budget-capped pages in 4.3 s while the
 * column's trim cut them off and the foot followed every landing - so even
 * an unreachable target is bounded here. The carriable rule keeps such a
 * target from being chosen at all; this is the backstop behind it.
 */
export const WALK_PAGES = 12;

/**
 * The most message JSON a conversation keeps once the reader is at the latest.
 *
 * **The server bounds its own copy and `more` does not.** Its in-memory
 * conversation is cut at 4,000 frames and 64 MiB, but a page below that floor
 * is read from the transcript with no byte budget - so a reader walking back
 * through a long seat could materialize the whole file on the page. In the
 * measured run on the #2532 seat, both builds walked the same copy of the
 * transcript to the 64th page answer (55 MB of pages): the build before this
 * one held 55.6 MB of turns, with the renderer at a 452 MB footprint.
 *
 * **Only the oldest end gives** (the maintainer, 2026-10-23): the latest turns are what
 * the reader is waiting on, and a window that dropped them would hide the live
 * end. Reading back through a seat still loads whatever is pulled - the bound
 * is enforced when the reader returns to the latest, so the column settles on
 * the newest window instead of the whole transcript, and a later pull re-fetches
 * the trimmed pages through the cursor the oldest kept turn carries - or, when
 * that turn is the newest page's floor row, through the newest page's own
 * cursor rather than the row's `before` (see `pageCursor`). In the same run the
 * return settled that build to 8.3 MB over 8 turns, and scrolling up again
 * re-fetched the trimmed pages.
 *
 * **Eight mebibytes is the plateau on this seat**: the trim keeps whole pages,
 * so the kept set is a whole number of them - 8,294,549 bytes over 8 turns,
 * under the budget - and below 8 MiB the same page boundary decides what is
 * kept, so a smaller number buys no memory. The constant lives here rather
 * than in `forge.toml` because the trade is the renderer's memory against
 * re-reading, and no reader can see it to have an opinion.
 */
export const HISTORY_WINDOW_BYTES = 8 << 20;

/**
 * How long a publish waits for a paint before it goes out anyway.
 *
 * `requestAnimationFrame` is the coalescer, not the guarantee: a scheduled
 * callback that never fires - whatever lost it, which is nothing this code
 * can know - must not leave the column dead, new rows folded and never
 * drawn. A painting page clears the deadline long before it: a frame is
 * 16ms at 60Hz and this is a quarter second.
 *
 * **And the deadline is a STAMP, not only a timer, because a suspended page
 * loses both callbacks together** (#2132): the armed-at time is kept, the
 * next write past this flushes what the paint never did, and a return to the
 * page flushes with no write at all (`wake`).
 */
const PAINT_WATCHDOG_MS = 250;

/** How many occupants a conversation remembers having left, newest last. */
const LEFT_OCCUPANTS_KEPT = 8;

/** An eviction carry with nothing to restore. */
function emptyCarry(): EvictedCarry {
  return {
    waiting: [],
    drained: [],
    plainDrawn: [],
    emptied: [],
    unturned: [],
    rows: [],
    released: [],
  };
}

/**
 * One conversation, over one connection.
 *
 * It asks for a page, holds what comes back and follows the seat's frames.
 * `start` is what puts it to work and `stop` takes it off again, so a page
 * that unmounts leaves no listener drawing it behind. **The conversation is
 * held while its seat is in the working set** (`chat/conversations.ts`): the
 * seat's subscription outlives the page, so a Home round trip finds the frames
 * already applied; a seat evicted from the set starts a fresh Chat whose seed
 * is followed by one newest-page read.
 */
export class Chat {
  private readonly connection: Connection;
  private readonly slot: SessionSlot;
  /**
   * Whether this conversation owes exactly one newest-page read after seeding
   * to catch up what arrived while nothing folded the seat's frames: it starts
   * on a seat the held set evicted, or it seeds from a seat store whose
   * compacted tail is not replayed (a seat first opened after a non-Chat page
   * compacted its store).
   *
   * Cleared once that read commits, or when a path hands the debt on to
   * `deferredAsk` or `missed`, so no later landing asks a second time.
   */
  private evictedReturn = false;
  /**
   * The eviction journal drained at start, held until the conversation loads.
   *
   * A return drains the journal before seeding so nothing can append to it
   * while this Chat is live. Live `update` frames, `seat_frames` repairs and
   * refusal notices that arrive before the first landing buffer behind its
   * frames in arrival order, bounded at `JOURNAL_CAP`, and the whole batch
   * applies once a page, snapshot or refusal loads the conversation.
   * `settled_turns` deltas keep their own `settledPending` queue instead,
   * which `drainSettled` applies first.
   */
  private pendingReplay: {
    carry: EvictedCarry | undefined;
    frames: SessionUpdate[];
    overflowReported: boolean;
  } | null = null;
  /** How many readers draw this conversation, which is when a redraw is waited for. */
  private readers = 0;
  /**
   * The conversation as folded, which every frame moves at once.
   *
   * **The fold is immediate and only the draw waits.** A frame is applied the
   * moment it arrives - the fold is cheap, and the record it leaves is what
   * the next fold reads - while `inner`, what a page draws, is written once
   * per painted frame. So the burst a return delivers - every frame that
   * arrived while the page was away - is one draw of the latest rather than a
   * replay of the whole queue, and nothing is dropped: the held record is
   * exact throughout. That is the same split the seat's own record runs, and
   * for the same reason (`session/live.ts`).
   */
  private held: Conversation = NOTHING;
  /** The frame a publish is waiting for, or `null`. */
  private queued: number | null = null;
  /** The paint's own deadline, armed while `queued` is: see [`PAINT_WATCHDOG_MS`]. */
  private watchdog: ReturnType<typeof setTimeout> | null = null;
  /** The tick a hidden page's landing waits on, so a publish can drop it. */
  private deferred: ReturnType<typeof setTimeout> | null = null;
  /**
   * When the waiting publish was armed, by the wall clock - `0` when none is.
   *
   * The timer is a promise from the page that a suspended page can break, so
   * the wait keeps its own record: `soon` and `wake` read this rather than
   * trusting either callback to come.
   *
   * **The clock's one hole is a backward wall-clock step**, which under-counts
   * the interval and withholds the stamp heal until the clock re-advances or a
   * return fires. Accepted because `performance.now` freezes while the machine
   * sleeps, so a monotonic stamp would read near zero after a lid close -
   * exactly where the heal is needed.
   */
  private armedAt = 0;
  private readonly inner = writable<Conversation>(NOTHING, () => {
    this.readers += 1;
    return () => {
      this.readers -= 1;
      // The last reader has gone, so nothing left is owed a paint: the record
      // waiting for one is written now, which is what a return draws.
      if (this.readers === 0) this.flush();
    };
  });
  /**
   * The page being waited on, which is both the guard against a second ask
   * queueing behind it and the direction the answer goes: a page asked for by
   * cursor belongs ABOVE what is held, and one asked for without belongs at
   * the end of it.
   */
  private inFlight: 'newest' | 'older' | null = null;
  /**
   * The ledger token of the ask `inFlight` is waiting on.
   *
   * Cleared in lockstep with `inFlight`. A retired token that is not this one
   * is another ask's answer: a live one is dropped, a superseded one folds as
   * a superseded crossing landing by its tombstone's direction and cursor,
   * and a forgotten one or one without metadata is dropped (see
   * `ask-ledger.ts`).
   * A null retirement while an ask is in flight is an untracked answer and is
   * taken as that ask's answer, so the slot cannot stay stuck.
   */
  private inFlightToken: number | null = null;
  /**
   * The ledger tokens of `more` asks this conversation sent and has not yet
   * settled. A superseded ask keeps its token until its crossing answer or
   * refusal retires it; a forgotten ask's debt is cleared whole.
   */
  private readonly owed = new Set<number>();
  /**
   * The ledger tokens of asks the column issued and has not yet settled.
   *
   * **The column keeps its own count of asks in flight (`Chat.svelte`'s
   * `outstanding`).** A settlement of a token in this set advances
   * `settledAsks`, which is what drains the column's outstanding count;
   * membership only gates the settlement. Asks the conversation issues on its
   * own - a return's refresh, a `walkTo` step, the fresh-fill pull in
   * `takePage` - stay off this set, so their settlements cannot drain an ask
   * the column is still holding.
   */
  private readonly columnAsks = new Set<number>();

  /**
   * Whether the seat's page was last announced as on screen.
   *
   * Read by `showing()`'s idempotence guard and, since row 193d9eac, by three
   * fold reads that must not spend work nobody can see: the walk arm and the
   * fresh-fill pull in `takePage`, and the settle trim's shown branch. The
   * DRAW gate is still the column's (a left seat's value lands in `kept`, not
   * on the screen); a synchronous fold may read the flag as long as it only
   * suppresses asks a hidden seat cannot use.
   */
  private shown = true;

  /**
   * Whether a page ask that came due while the seat was hidden is owed to
   * the next `showing()`.
   *
   * Set by a snapshot that carried no page, a hidden occupant swap, or a
   * deferred return want for a seat nobody is drawing. Cleared by `showing()`
   * unless a swap's pushed record is pending (`snapshotExpected`), in which
   * case that record's page spends it. An accepted newest landing that carries
   * a usable page handle clears it (rule 32: an unshown seat pulls nothing).
   */
  private deferredAsk = false;

  /**
   * Whether a pushed replacement record is on its way for this seat.
   *
   * Set when an occupant swap resets the conversation; the server pushes the
   * new occupant's full record on the same subscription. Cleared by a pushed
   * record or a refused subscribe. `showing()` keeps a deferred ask owed while
   * it stands so the return neither asks beside the pushed page nor loses the
   * debt before it lands.
   */
  private snapshotExpected = false;

  /**
   * Whether a pushed-record fault delegated this seat's recovery read to the
   * live seat watcher, so a refused subscribe answers a load the Chat asked
   * no page of its own for.
   *
   * Set when a `snapshot_push` fault arrives while the connection still holds
   * the seat subscription (`connection.holds`), which makes the watcher own
   * the fresh read and leaves this Chat waiting for its snapshot answer. A
   * refused subscribe for this seat while this stands is that recovery's
   * answer: the refusal folds into the conversation so a refused no-row seat
   * still draws its Retry. Cleared when a fresh snapshot answer for this seat
   * lands, when the owed recovery's subscribe refusal is folded, when an
   * occupant swap resets the chat, and when the Chat stops.
   */
  private seatRecoveryOwed = false;

  /**
   * The occupants this conversation has left, each recorded with the
   * connection generation it was left at, newest last, bounded at
   * [`LEFT_OCCUPANTS_KEPT`].
   *
   * **What tells a stale answer from a swap.** A push replacing the occupant
   * records the id it left at the generation then current; an ask-bearing
   * answer naming one of those ids on that same connection ran before the
   * leave and is dropped. A later connection generation means the socket
   * dropped and reconnected since the leave, so an answer naming the id is
   * the server's current record (a return to it) and is adopted. An id the
   * conversation never held is a swap the page missed (a reconnect after an
   * offline replacement).
   */
  private leftOccupants = new Map<string, number>();

  /**
   * How many times the connection has left `open` since this chat started.
   *
   * **The ordering that separates a stale answer from a return.** Every
   * non-open status is a dropped or replaced socket, so an answer on a later
   * generation cannot predate a leave recorded on an earlier one.
   */
  private connectionEpoch = 0;

  /**
   * The seat's numbered frames this conversation has already folded, as
   * sorted merged ranges for the current run.
   *
   * **What keeps a forwarded already-delivered repair from drawing twice.**
   * The ordering gate passes below-expecting `seat_frames` through for the
   * seat store's missed-range replay; a numbered frame whose number is already
   * here is a duplicate to Chat and is skipped, while a frame Chat never saw
   * still folds once. Cleared when the run's numbering restarts: a numbered
   * seal, an occupant change, or a record whose next sequence rewound.
   */
  private foldedFrames: { from: number; to: number }[] = [];
  /**
   * The sequence high-water at the moment the most recent `more` ask went out
   * (or at the drop for an unloaded conversation): the higher of the last
   * folded frame and `recordSeq`.
   *
   * **The reference a same-occupant record count is judged against.** An
   * answer below the current high-water with no frame folded since the ask
   * restarts the run; one the folded frames outran leaves the boundary alone.
   * Null when no sequence was known at that moment, or when the folded set has
   * since been cleared for a new run.
   */
  private askFoldedHigh: number | null = null;

  /**
   * The highest sequence number the held record's snapshot stands for (its
   * `header.seq - 1`). A numbered `seat_frames` repair at or below it is
   * already carried by the record, so record-backed variants are skipped the
   * way `session/live.ts` skips them for the seat store's `lastSeq`. Reset
   * wherever `foldedFrames` is cleared.
   */
  private recordSeq: number | null = null;

  /**
   * Turn-end deltas that arrived while the first page was still loading.
   *
   * A subscribe snapshot can be encoded before the turn end whose
   * `settled_turns` delta follows it, so the delta can land first and the
   * snapshot still not carry its rows. Held here in arrival order and applied
   * once a landing has loaded the conversation; an occupant swap and a stop
   * clear them, so a previous occupant's rows never fold into the next one.
   */
  private settledPending: unknown[][] = [];
  /**
   * A `settled_turns` frame with `reread: true` that landed before the first
   * load: once the snapshot loads, one newest-page read answers it.
   */
  private pendingReread = false;
  /**
   * Key/alias and turn-to-index lookup over the held turns.
   *
   * Kept across settle deltas so a delta pays only for the rows it touches:
   * the maps are updated for the rows a fold changed, and rebuilt when any
   * other path replaces `held.turns`.
   */
  private settleLookup: {
    turns: readonly Turn[];
    byName: Map<string, Turn>;
    at: Map<Turn, number>;
  } | null = null;

  /**
   * A return whose ask was swallowed by one already in flight.
   *
   * The stale page is not the read a return needs, so the want is held and
   * fired when that ask settles - the shape `session/live.ts`'s
   * `replaceWanted` has.
   */
  private returnWanted = false;
  /**
   * Whether [`returnWanted`] is a floor read - a return's below-floor walk of
   * a floor-waiting window or a rows window whose adopted floor cursor still
   * owes its below-floor read - rather than a newest-page read.
   *
   * A floor want is served or spent by the landing that settles it: when the
   * landing leaves the window floor-waiting or with its adopted-floor read
   * owed the walk goes out, and when it served the read (rows landed, the
   * floor ended, the adopted read answered) the want clears without asking a
   * newest page. Only a want that is not floor-sourced asks newest.
   */
  private returnWantedFloor = false;
  /**
   * Frames that arrived with no turn to join and no row of their own.
   *
   * **Nothing the seat sent is dropped for want of a turn** (rule 25): the
   * turn a counter or a task frame belongs to may simply not have opened yet,
   * so they wait here and ride the next turn that opens - or join the newest
   * row a landing page brings, where the page was cut before they arrived.
   * A page that already carries one takes its place and the copy here is let
   * go, which is the frame's own copy arriving a second time rather than a
   * second frame.
   */
  private unturned: unknown[] = [];
  /**
   * The frames a ride PLACED in a row, so a page can heal them.
   *
   * A ridden frame sits in a row the page's own cut may not own - a notice
   * that opened on an empty seat, a live turn - and only a live row is ever
   * reconciled by the merge. So each placed frame is kept here, and a page
   * that carries its own copy of one lets the placed copy go (from whichever
   * row holds it) before the merge runs, which is what keeps one frame from
   * being drawn twice through a later page. It also keeps a ridden frame from
   * standing as the evidence `shares()` matches a live row to an older turn:
   * the frame belongs where the page put it, not where the ride parked it.
   *
   * Unhealed entries are live-only frames no page will ever carry, so the set
   * holds at most the frames that rode before the first page landed - no
   * bound of its own, and nothing clears it on `connected`, where `waiting`
   * and `drained` do: a reconnect re-reads the seat rather than replacing its
   * conversation, so the first page after it heals what it can and the rest
   * draw where they were placed.
   */
  private ridden = new Set<unknown>();
  /**
   * Record that every pending ask this conversation sent - in flight or owed,
   * superseded tombstones included - is answered by nothing.
   */
  private forgot(): void {
    // Every pending ask this conversation sent is settled by the forget, so no
    // late answer of its own may drain a later ask's debt.
    this.owed.clear();
    const column = this.takeColumnAsks();
    // The cursor it went out for is answered by nothing, so the fill may ask
    // it again: the reconnect's own newest page can spell it unchanged.
    this.fold((held) => ({
      ...held,
      dropped: held.dropped + 1,
      settledAsks: held.settledAsks + (column ? 1 : 0),
      askedFor: null,
      newestAskInFlight: false,
    }));
  }
  /** What `start` has to undo, and `null` while the chat is stopped. */
  private running: (() => void) | null = null;
  /**
   * When an older ask last came back EMPTY, and how many in a row have.
   *
   * An empty page keeps the walk's cursor, so the reader's next pull asks
   * again - but a reader parked at the top fires a pull per scroll event, and
   * each ask costs the server a transcript read below the window. One ask a
   * beat is the reader's retry without the hammering; `emptyAt` of `0` (never
   * asked, or a page with rows since) leaves the walk unmetered, and
   * `emptyBeats` doubles the wait per consecutive empty so a futile retry
   * cannot hold the column to one ask every two seconds all day.
   */
  private emptyAt = 0;
  /** Consecutive empty pages, which is what the wait doubles from. */
  private emptyBeats = 0;
  /** This seat's subject key, which is how a snapshot is known to be its own. */
  private readonly key: string;
  /**
   * Whether the core says a turn is running on this seat, kept current from the
   * seat's own snapshots and the frames: `header.turn_in_flight` is the core's
   * answer, and a page read while one runs carries no `result` frame to say so.
   */
  private turnRunning = false;
  /**
   * The prompts the core has said are waiting in the CLI's queue, by the id
   * they were sent under, each with when this page saw it enter, the words it
   * carries and who sent it.
   *
   * **The card in the pile is what draws a waiting prompt, and the chat holds
   * its forged row back.** Both copies of the words arrive at once - the core
   * announces the queue and forges the user turn beside it - so a view drawing
   * both would put "queued" in the pile under "sent" in the chat, about one
   * prompt. The pile is upstream's own answer to where the words wait, so the
   * chat holds its copy until the prompt starts.
   *
   * **`mine` is what the drain arms the follow on**: whether the announcement
   * matched the prompt id this client minted and still holds as the echo.
   * `source` says the words are a person's, and a send from the reader's phone
   * is `you` too - so the source alone cannot tell the press this client made
   * from the one another client made, and only the press under this reader's
   * own eye carries them to the foot. The row can be built from these words
   * alone, so the fact has to be kept here.
   */
  private waiting = new Map<
    string,
    { since: number; text: string; source: string | null; mine: boolean }
  >();
  /**
   * Forged rows waiting for their prompt to start, by id - the core's own
   * user turn for words no view typed, held from arrival until the lifecycle
   * says the CLI took the prompt.
   */
  private drained = new Map<string, unknown>();
  /**
   * The turn a pull emptied, by the id of the prompt it emptied it of.
   *
   * **The drain returns the row to that turn**, which is #1890's no-splice
   * promise: a row the READ built carries neither `live` nor `running`, so the
   * settled-turn test in `append` reads it as finished and would open a second
   * row below, leaving a blank band (the maintainer, 2026-10-27).
   */
  private emptied = new Map<string, string>();
  /**
   * The ids the drain drew plainly, whose own frame may still be on its way.
   *
   * The lifecycle frames and the dispatch's forged frame reach a view over
   * one stream, so the drain can land before the frame that carries the same
   * row - and that frame is then the row already drawn, not a second one.
   */
  private plainDrawn = new Set<string>();
  /**
   * The appended rows that no page can restore, oldest first, so an eviction
   * carries them.
   *
   * A notice, refusal or status line is this client's own row; the transcript
   * the store and pages read has no copy of it. Kept as a list so eviction
   * does not walk every held turn, pruned when a page landing, delta, trim or
   * replacement drops rows. `clientRowSet` mirrors the list for O(1) duplicate
   * checks and is rebuilt on prune or reset.
   */
  private clientRowRefs: object[] = [];
  private clientRowSet = new Set<object>();
  /**
   * Whether a drop was seen, and whether a snapshot ever landed.
   *
   * **The two states that make a snapshot authoritative**: the first one
   * after a subscribe (the attacher's only word) and the first one after a
   * socket drop (the frames of anything that settled in the gap are gone).
   * Every later snapshot is only a picture, and a picture the server built
   * before a send can be delivered after it - see {@link armed}.
   */
  private missed = false;
  private landed = false;
  /**
   * The newest held turn a newest page failed to reach, while the
   * conversation walks down to it.
   *
   * **A read that can be short walks on its own** (the maintainer, 2026-10-09): the
   * held window's floor can sit inside the very stretch a client missed -
   * a suspended page's gap - and the stretch between the page and the held
   * tail is in no single page. The pages between come from the transcript
   * rather than wait for a scroll. Set when a newest page shares nothing
   * with the held turns. **It closes for one of a handful of reasons**: a
   * page reaches this turn, the history ends or repeats the cursor it was
   * asked with, the step budget runs out, a second standing page cut takes
   * the walk, a landing retargets it, or the column clears it - an occupant
   * swap, a dropped socket, a refused page, or an ask that could not go out.
   */
  private walkTo: string | null = null;
  /** The pages the current walk has asked for, against [`WALK_PAGES`]. */
  private walkPages = 0;
  /**
   * The targets a walk has already spent its budget on.
   *
   * **A give-up belongs to the target, not to the walk.** A newest landing
   * recomputes the same target after every cut pay, so clearing the count on
   * a give-up would refund a fresh [`WALK_PAGES`] on the next landing and a
   * target no page carries could fetch the history again in whole budgets.
   * An entry goes when the target leaves the held set (the walk's `rest`), so
   * a later gap toward a genuinely new turn is walkable again.
   */
  private walkSpent = new Set<string>();
  /**
   * Whether the current walk has already paid a standing page cut.
   *
   * **A cut pay is not a step.** `older()` answers an armed cut with the
   * newest page whole, so a walk step taken while a cut stands would fetch a
   * page that goes back on the head instead of down the gap - and the trim
   * the landing feeds can arm the cut again. One pay per target keeps the
   * walk from spending its budget on the column's own repair; a second
   * standing cut stops it.
   */
  private walkCutPaid = false;
  /**
   * The cursor the in-flight ask went out with, so a page that repeats it stops
   * the walk - and, after a refusal, the cursor that refused ask carried.
   *
   * **A refusal leaves it standing.** The refusal path clears `inFlight` and
   * the ask tokens but not this field, so `refusedFloorRead()` reads
   * `askedBefore !== null` and retries the refused older cursor rather than a
   * newest page that would answer the same empty tail again. It is overwritten
   * by the next ask (with `null` for a newest ask), and cleared by a
   * non-crossing landing, a dropped socket, an ask the socket cannot send, a
   * pushed snapshot, and an occupant replacement.
   *
   * **This field rather than `lastOlderAsk` marks the refused older cursor.**
   * `lastOlderAsk` is a separate last-older-attempt tracker for the column's
   * restore (`olderAskBefore`): it survives a landing until the next ask
   * attempt, so it does not say which ask a refusal answered the way this
   * field does.
   */
  private askedBefore: string | null = null;
  /**
   * The cursor the most recent ask attempt that actually went out carried
   * when that ask was older, or `null` when it was a newest ask or no
   * attempt went out.
   *
   * An attempted ask the socket refused (cannot send) clears it, and so do a
   * dropped socket and an occupant replacement. Read by the column's restore
   * through [`olderAskBefore`] so a cut's re-fetch - which `older()` sends as
   * a newest ask - does not arm the restore's older-outcome comparison.
   */
  private lastOlderAsk: string | null = null;
  /**
   * The floor cursor an empty newest tail over a rows window adopted, or
   * `null`.
   *
   * **An adopted-floor page is not guaranteed older than every held row.** A
   * newest read over an uncursed rows window can answer with an empty tail
   * page; `takePage` adopts its floor cursor as a plain below-floor `older`
   * read. While the seat is shown that read goes out at once; a landing while
   * hidden sends nothing and leaves the read owed until `showing()`, the
   * reconnect's missed read or a settling landing while shown walks it, and a
   * refused read retries it. The server answers `before=<floor>` from the
   * transcript's newest rows (up to `MORE_TURNS` turns), so the page can
   * repeat held rows, carry rows older than some or all held rows (which land
   * above them), or carry stamped rows newer than the held rows (which land
   * after them); a clockless page row lands before the unstamped held rows it
   * cannot be ordered against. The landing places its rows into the held order
   * (see `placeCrossing`).
   *
   * The record lives while the held window's cursor equals it, so a hidden
   * landing, a dropped socket, a refusal retry or a failed empty answer that
   * keeps the cursor leaves the record standing for the next landing that
   * answers an ask for that cursor; it clears when the window's cursor moves
   * or clears, and on a swap or stop.
   */
  private adoptedFloorCursor: string | null = null;
  /**
   * Whether the below-floor read for `adoptedFloorCursor` is still owed: set
   * when the floor cursor is adopted and cleared once a read answers it. While
   * the seat is shown the adopting landing sends that read at once; a landing
   * while hidden sends nothing and leaves the read owed until `showing()`, the
   * reconnect's missed read or a settling landing while shown walks it, and a
   * refused read retries it.
   */
  private adoptedFloorOwed = false;
  /**
   * The outcome of the last older page landing that answered an older ask,
   * read and cleared once by the restore effect.
   *
   * `before` is the cursor the ask went out for. `failed` is a zero-row,
   * null-cursor answer, which `takePage` keeps the cursor for as a failed
   * read; `repeated` is a non-empty answer that left the held cursor where
   * the ask went out from; `progress` is any other answer. A new ask of any
   * kind retires a stored outcome before its answer arrives, and a dropped
   * socket or an occupant replacement clears it.
   */
  private lastOlderLanding: {
    before: string | null;
    result: 'repeated' | 'failed' | 'progress';
  } | null = null;
  /** The last landing's id, so each page block is named as it arrives. */
  private landing = 0;
  /**
   * The first turn of the newest page, when one landed.
   *
   * **Where the page a trim cut begins.** The newest page's rows name the
   * place ABOVE it, so a row dropped from inside it would be skipped by the
   * cursor walk - which is why a cut inside it is paid back with
   * [`pageCut`] and an ask for the page whole, and never with the cursor.
   */
  private pageFloor: string | null = null;
  /**
   * The first turn of a newest page a trim cut, while that cut stands.
   *
   * **The cut's re-fetch is the page itself.** `more` with no cursor returns
   * the newest page, and the merge restores the dropped turns in their place
   * - so a newest page is no longer an untrimmable floor, and a long seat's
   * window can bound it. **A trim that drops rows under a kept top with no
   * `before` handle arms this too** (a settled delta or frame-built row has no
   * page cursor to walk back with). Cleared when a newest page lands whole
   * (the page as it stands then is whole), or when the occupant changes.
   * **An empty answer does not clear it**: it restored nothing, and the
   * empty-page beat paces the retry instead.
   */
  private pageCut: string | null = null;
  /**
   * The cursor a trim just dropped a page for, or `null`.
   *
   * **The one cursor an automatic fill would re-ask.** When a trim drops rows
   * under the kept top, the kept top's `before` names the page the trim just
   * dropped; the zero-row and fitting-room fills would ask it straight back,
   * land that page, trim it again and spin. The automatic fill stops while the
   * held cursor still equals this one (see [`automaticOlder`]); a landing whose
   * new held cursor differs, `showing()`, the reconnect's open branch,
   * `replaced()` and `refresh()` clear it because each proves the window moved
   * on. A standing `pageCut` stops the automatic fill on its own.
   */
  private trimmedCursor: string | null = null;
  /**
   * The newest page's own handle, kept from the landing that placed it.
   *
   * **The floor row's `before` is not the floor's cursor.** A newest page
   * repeats the held tail, and a repeated row keeps the cursor of the page
   * that FIRST fetched it - which names a place above that older page. When a
   * trim drops everything above the newest page and keeps its first row, the
   * only handle that re-fetches the dropped stretch is the newest page's own:
   * `more` with it returns the page immediately above the newest page. A
   * refresh landing therefore records this, and the trim uses it whenever the
   * kept top is the floor (#2532 review).
   */
  private pageCursor: string | null = null;
  /**
   * The first turn this conversation was seeded with.
   *
   * **The other row a trim may not cross.** The subscribe's page is the one
   * page no `more` can return: its rows name the place above it, so dropping
   * them leaves the walk heading older and the seed behind it - reachable
   * only as a newest page, which it stops being as soon as another row lands.
   * Keeping it whole is what makes a later newest landing (a live turn's page)
   * safe to trim above.
   */
  private seedFloor: string | null = null;
  /**
   * The held tail's turn keys when the walk started: the marks a walk page
   * inserts ABOVE.
   *
   * A walk page is the middle of the conversation - newer than the tail it
   * walks toward, older than the page it walks from - so the plain older
   * landing (which prepends above everything held) would strand it out of
   * order. The keys split the held turns into "below this page" (the tail)
   * and "above it" (the fills so far and the newest page), and the walk's
   * page lands between them.
   */
  private walkBelow: Set<string> | null = null;

  constructor(connection: Connection, slot: SessionSlot, evictedReturn = false) {
    this.connection = connection;
    this.slot = slot;
    this.key = subjectKey({ session: slot });
    this.evictedReturn = evictedReturn;
  }

  /** Write the fold as it stands, dropping the paint it was waiting for. */
  private flush(): void {
    if (this.queued !== null) {
      cancelAnimationFrame(this.queued);
      this.queued = null;
    }
    if (this.watchdog !== null) {
      clearTimeout(this.watchdog);
      this.watchdog = null;
    }
    if (this.deferred !== null) {
      clearTimeout(this.deferred);
      this.deferred = null;
    }
    this.armedAt = 0;
    const written = this.held;
    this.inner.set(written);
    // **A mark is spent by the publish it was made for.** Cleared after the
    // write and on the next microtask, because the readers that write wakes
    // read `shift` as the rows change - which Svelte does on that microtask -
    // and a mark cleared first would be gone before the list saw it.
    if (headMoved(written.turns)) queueMicrotask(() => HEAD_MOVED.delete(written.turns));
  }

  /**
   * The page can paint again: draw what a suspended paint never did.
   *
   * **Recovery here must not depend on a new frame or a read**, which is
   * what the armed callbacks failed to give - the window coming back is
   * itself the moment. Only a pending publish is drawn: with none, the
   * drawn record is already the held one, because every write either
   * published or armed, and nothing else clears that.
   */
  private wake(): void {
    // A hidden page's landing waits on a tick rather than a frame, and a
    // suspended page can lose that tick the same way it loses a frame.
    if (this.queued !== null || this.deferred !== null) this.flush();
  }

  /**
   * Publish the fold on the next painted frame, or at once while nobody draws
   * it. The record has already moved by the time this is called: this is only
   * the draw.
   */
  private soon(): void {
    // **Hidden is asked FIRST, ahead of the in-flight guard.** A frame armed
    // on a page that has gone hidden never fires - and a display going off
    // mid-turn is how a page usually gets there, so one is armed at the
    // instant it happens. Waiting would swallow this fold and every fold
    // after it, so the write goes out now; `flush` cancels the frame and its
    // deadline in the same breath.
    if (cannotPaint()) {
      this.flush();
      return;
    }
    if (this.queued !== null) {
      // **The deadline is the stamp, not the timer.** A suspended page can
      // lose both callbacks, and the guard would then swallow this fold and
      // every fold after it: a write this far past the arming flushes what
      // the callbacks never did.
      if (Date.now() - this.armedAt >= PAINT_WATCHDOG_MS) this.flush();
      return;
    }
    if (this.readers === 0) {
      this.flush();
      return;
    }
    this.queued = requestAnimationFrame(() => this.flush());
    this.armedAt = Date.now();
    this.watchdog = setTimeout(() => this.flush(), PAINT_WATCHDOG_MS);
  }

  /**
   * Apply `fn` to the fold and draw it now.
   *
   * For what is not a frame in a stream - a page's answer, a refusal, the
   * reader's own follow decision, the swap: each is a state rather than one
   * step of one, so it is written at once, the way the seat's own record
   * writes a read's answer (`session/live.ts`).
   */
  private fold(fn: (held: Conversation) => Conversation): void {
    const before = this.held;
    const next = fn(before);
    const moved = movedHead(before, next);
    if (moved) HEAD_MOVED.add(next.turns);
    // **A value waiting for its publish is spent, never replaced.** The list
    // reads the compensation per change, so a change that overwrote the
    // waiting one would hand it a single update in which the head moved and
    // the tail grew - the whole delta compensated as a prepend. A marked
    // value not yet published, and any armed draw (which this change would be
    // merged into), go out first; this change follows on the next paint,
    // because two writes in one task coalesce before Svelte renders.
    const waiting = this.queued !== null || headMoved(before.turns);
    if (waiting) this.flush();
    this.held = next;
    if (!waiting && !(moved && cannotPaint())) {
      this.flush();
      return;
    }
    // A page that cannot paint has no frame to wait for, and a write in the
    // same task as the one above would coalesce with it - so it waits a tick.
    if (cannotPaint()) this.deferred = setTimeout(() => this.flush(), 0);
    else this.soon();
  }

  /** Apply one STREAM frame, whose draw lands on the next painted frame. */
  private stream(fn: (held: Conversation) => Conversation): void {
    const before = this.held;
    const next = fn(before);
    const moved = movedHead(before, next);
    if (moved) HEAD_MOVED.add(next.turns);
    // A marked value not yet published is spent first, and a frame that moves
    // the head is never merged into a draw already armed. Any other frame may
    // ride the draw it meets: appends are the burst the paint coalesces.
    const spent = headMoved(before.turns) || (moved && this.queued !== null);
    if (spent) this.flush();
    this.held = next;
    // **A spent publish and a head move both owe a boundary of their own.** On
    // a visible page the next frame is that boundary; a page that cannot paint
    // has no frame, so it takes a tick - without which this frame would merge
    // with the one just spent and the landing's mark would be lost.
    if (cannotPaint() && (moved || spent)) {
      this.deferred = setTimeout(() => this.flush(), 0);
      return;
    }
    this.soon();
  }

  /** The record's answer about a turn in flight, written on the newest turn. */
  private heard(running: boolean): void {
    this.turnRunning = running;
    this.fold((held) => this.recorded(this.answered(held), running));
  }

  /**
   * The record's word, written on the turn that was newest when it arrived: a
   * turn opened after the answer keeps no mark, so its own bar draws at once.
   */
  private recorded(held: Conversation, running: boolean): Conversation {
    const last = held.turns.length - 1;
    const turn = held.turns[last];
    if (turn === undefined) return held;
    const wanted = running && (!carriesResult(turn) || turn.running === true);
    if (turn.running === wanted) return held;
    return { ...held, turns: [...held.turns.slice(0, last), { ...turn, running: wanted }] };
  }

  /**
   * The claude session id the conversation runs as, from whichever frame
   * first names it.
   *
   * Three carriers - the snapshot's header on a subscribe, a `connected`
   * update on a new process, and `session_replaced` - and **the newest naming
   * wins**: they agree except at a replacement, where the announcement is the
   * one that says which occupant is now on the seat. A frame with no id, or
   * the id this record already holds, changes nothing, so this is a no-op on
   * every frame that is not an occupant announcement.
   */
  private noteSession(id: unknown): void {
    if (typeof id !== 'string' || id === '') return;
    if (this.held.sessionId === id) return;
    this.adoptOccupant(id);
    this.leaveOccupant(this.held.sessionId);
    this.fold((held) => ({ ...held, sessionId: id }));
  }

  /**
   * Remember `id` as an occupant this conversation has left at the current
   * connection generation, newest last.
   *
   * The ring evicts its oldest entry past [`LEFT_OCCUPANTS_KEPT`], so a seat
   * that swaps through many occupants keeps a bounded memory of the recent
   * ones.
   */
  private leaveOccupant(id: string | null): void {
    if (id === null) return;
    this.leftOccupants.delete(id);
    this.leftOccupants.set(id, this.connectionEpoch);
    if (this.leftOccupants.size > LEFT_OCCUPANTS_KEPT) {
      const oldest = this.leftOccupants.keys().next().value;
      if (oldest !== undefined) this.leftOccupants.delete(oldest);
    }
  }

  /**
   * Adopt `id` as the conversation's occupant: it is no longer one it has
   * left, so a return frees its slot in the ring for the occupant it crossed.
   */
  private adoptOccupant(id: string | null): void {
    if (id !== null) this.leftOccupants.delete(id);
  }

  /** Whether Chat already folded every number of `from..to` in this run. */
  private foldedFrame(from: number, to: number): boolean {
    return this.foldedFrames.some((range) => range.from <= from && range.to >= to);
  }

  /** Record `from..to` as folded, merging touching ranges. */
  private noteFoldedFrame(from: number, to: number): void {
    let low = from;
    let high = to;
    const kept: { from: number; to: number }[] = [];
    for (const range of this.foldedFrames) {
      if (range.to + 1 < low || range.from - 1 > high) kept.push(range);
      else {
        low = Math.min(low, range.from);
        high = Math.max(high, range.to);
      }
    }
    kept.push({ from: low, to: high });
    kept.sort((a, b) => a.from - b.from);
    this.foldedFrames = kept;
  }

  /** The highest sequence number the conversation knows: folded, or covered by the record. */
  private sequenceHigh(): number | null {
    const folded = this.foldedFrames.at(-1)?.to ?? null;
    const record = this.recordSeq;
    if (folded === null) return record;
    if (record === null) return folded;
    return Math.max(folded, record);
  }

  /**
   * Adopt a valid same-occupant record's count into the record boundary,
   * mirroring the seat store's answer rule (`session/live.ts`): a
   * count below the sequence high-water with no numbered frame folded since
   * the ask is a restarted run (its fold set is cleared and the boundary
   * lowered); one the folded frames outran leaves the boundary alone; a
   * forward count raises it; the first record seeds it even when frames
   * already folded above its count.
   */
  private adoptBoundary(seq: number | null, fresh: boolean): void {
    if (seq === null) return;
    const cover = seq - 1;
    const folded = this.foldedFrames.at(-1)?.to ?? -1;
    const current = Math.max(this.recordSeq ?? -1, folded);
    if (cover >= current) {
      this.recordSeq = fresh ? cover : Math.max(this.recordSeq ?? -1, cover);
      return;
    }
    if (this.askFoldedHigh !== null && current === this.askFoldedHigh) {
      this.foldedFrames = [];
      this.askFoldedHigh = null;
      this.recordSeq = cover;
      return;
    }
    if (fresh) this.recordSeq = cover;
  }

  /**
   * Whether a prompt id is the send THIS client pressed.
   *
   * **The prompt id is minted where the send left**, and the composer keeps it
   * as the echo until the core's copy of the words lands. The wire's `source`
   * says the words are a person's, which every client of the reader answers to
   * - so a send from the phone is `you` here too, and only the id this client
   * holds tells the two apart. A frame from the phone lands where the reader
   * is parked and counts in the badge; this client's own press carries them to
   * the foot.
   */
  private ownSend(id: string | null): boolean {
    if (id === null) return false;
    return echoes.isPending(this.key, id) || echoes.owns(this.key, id);
  }

  /**
   * The seat's own store, which is how a seat already visited answers.
   *
   * A return subscribes nothing - the subscription is the client's, kept for
   * the life of the connection - so no fresh answer is on its way, and what the
   * store holds is its last snapshot stepped by every frame since.
   */
  private heldRunning(): boolean {
    return runningAt(this.connection, this.slot, this.turnRunning);
  }

  /**
   * Take the newest page the seat's store holds, for a column mounting where
   * nothing answered: a visited seat keeps its subscription, so a return gets
   * no snapshot and a fresh column draws what the frames have kept current.
   *
   * **The store's answer and the frames after it are both taken.** The store's
   * snapshot was folded before this column existed, so the frames that landed
   * between the two are replayed on top of the page - without them a mount
   * draws a stale page and folds nothing the seat has said since. A Chat
   * rebuilt after its conversation was evicted owes one newest-page read after
   * this seed (`evictedReturnRead`), because no Chat folded the frames that arrived
   * in between.
   */
  private seedFromStore(): void {
    if (this.held.loaded) return;
    const store = this.connection.store({ session: this.slot });
    if (store === undefined) return;
    const snapshot = store.snapshot();
    if (snapshot === null || snapshot === undefined) {
      // **A store with no answer is not a seat with nothing.** A refused
      // subscription is answered - no snapshot is coming - so the page is
      // asked, which is what the live refusal arm would have done had this
      // column been alive to hear it. A loading one is a read still on its
      // way, and asking there would ask a second time for the page already in
      // flight.
      if (store.state().kind === 'refused') {
        // The seed's ask (or its failure, marked `missed`) takes the debt.
        this.evictedReturn = false;
        this.askedBySeed();
      }
      return;
    }
    const data = snapshot as {
      header?: { session_id?: unknown; seq?: unknown };
      conversation?: unknown;
    };
    this.noteSession(data.header?.session_id);
    const seedSeq = typeof data.header?.seq === 'number' ? data.header.seq : null;
    this.recordSeq = seedSeq === null ? null : seedSeq - 1;
    const conversation = (data.conversation ?? {}) as { turns?: unknown; cursor?: unknown };
    const rows = pageTurns(conversation.turns);
    const cursor = typeof conversation.cursor === 'string' ? conversation.cursor : null;
    const named = Object.hasOwn(conversation, 'cursor');
    // **A record whose page holds nothing is an answer, and it is asked about
    // the way the subscribe's own is.** Seeding nothing here left a return to
    // an empty seat on the band's read wait for good: a visited seat keeps its
    // subscription, so no later snapshot would say anything else. **An empty
    // page carrying a floor cursor is taken like any other tail window**: its
    // landing sends the below-floor read.
    if (rows.length === 0 && cursor === null) {
      this.evictedReturn = false;
      this.askedBySeed();
      return;
    }
    // **A compacted tail is complete for its two readers and is not a frame
    // sequence for the chat.** `compact()` keeps only the newest chat edge
    // that moves the in-flight state and the newest voice state, and resets
    // `dropped` to 0 because `runningAt` and the voice control fold those two
    // frames - but replaying the one chat frame left attaches a later turn's
    // result to the seed's last turn (the handoff brief): a full tail carries
    // the frames that open its later turns, so its result frame closes its own
    // turn, while the compacted edge has no opening frame and can only attach
    // to the brief. `takePage` then matches the brief to the page row carrying
    // that frame and draws it last, merged. So a compacted tail is not
    // replayed, and this seed owes the newest-page read instead - setting
    // `evictedReturn` is what makes `takePage`'s closing `evictedReturnRead`
    // send that read, and a hidden seed defers it to `showing()`. The read is
    // owed on every fresh Chat seeded from a compacted store, not only an
    // evicted return: a non-Chat page (Board, Review, Files, Document, Share,
    // Terminal) can open a seat's store and compact it on leaving before the
    // seat's first Chat mounts.
    const compacted = store.compacted();
    if (compacted) this.evictedReturn = true;
    // The store's record is the seat's own answer, so its page may steer the
    // walk even with no ask in flight (see takePage's `asked`).
    this.takePage(rows, cursor, 'newest', true, 'seed', named);
    // **A full tail replays; a tail the store dropped the head of does not**,
    // the rule `runningAt` reads too: the frames left are not the whole story,
    // and only a page is. The frames the page already carries are dropped by
    // the same identity every other replay is.
    if (store.dropped() === 0 && !compacted) {
      for (const update of store.updates()) {
        if (variantOf(update) !== 'chat_appended') continue;
        // **Not the reader's own send**: these were written before this column
        // existed, so they must not carry the reader to the foot.
        this.takeUpdate(update, true);
      }
    }
  }

  /**
   * Apply the drained eviction journal once the conversation has loaded.
   *
   * The carry restores unresolved queue holds, client-only rows and released
   * prompt rows before the frames replay, so a live lifecycle drains the row
   * its carry held. Each frame first arrived while no Chat folded it, so its
   * echo settlement runs and only the follow arming stays off. `takeUpdate`'s
   * own `chat_appended` identity guard keeps a row the landing already carries
   * from drawing twice.
   */
  private applyPendingReplay(): void {
    if (this.pendingReplay === null || !this.held.loaded) return;
    const pending = this.pendingReplay;
    this.pendingReplay = null;
    if (pending.carry !== undefined) this.adoptCarry(pending.carry);
    for (const update of pending.frames) this.takeUpdate(update, true);
  }

  /** Restore the live-only state a stopped Chat carried across eviction. */
  private adoptCarry(carry: EvictedCarry): void {
    for (const entry of carry.waiting) {
      const { uuid, ...rest } = entry;
      this.waiting.set(uuid, rest);
    }
    for (const row of carry.drained) this.drained.set(row.uuid, row.message);
    for (const uuid of carry.plainDrawn) this.plainDrawn.add(uuid);
    for (const row of carry.emptied) this.emptied.set(row.uuid, row.key);
    if (carry.unturned.length > 0) this.unturned = [...carry.unturned, ...this.unturned];
    // A row the seed page already carries for a waiting prompt is pulled back
    // into the hold, the reconciliation a live announcement makes.
    for (const entry of carry.waiting) this.retract(entry.uuid);
    // A row the held turns already carry is not drawn again. Client-only rows
    // keep their no-page-restores mark; a connected-released prompt row may be
    // page-restorable, so it takes the normal append path instead.
    for (const row of carry.rows) {
      if (!this.heldCarries(row)) this.appendClient(row);
    }
    for (const row of carry.released) {
      if (!this.heldCarries(row)) this.append(row);
    }
  }

  /**
   * Snapshot the state this held Chat carries out of an eviction.
   *
   * Every field the fresh return cannot rebuild from its seed alone is listed
   * on [`EvictedCarry`] with its own reason. A Chat that never loaded returns
   * the carry on its pending replay exactly as it stands, `released` rows
   * included, or an empty carry when it has none. A loaded Chat has no such
   * pending carry and leaves `released` empty, because only a journal's
   * `connected` moves rows from `drained` into `released`.
   */
  evictCarry(): EvictedCarry {
    // A Chat evicted before its first load hands its undrained batch on:
    // `evictPendingFrames` carries the frames and this the carry.
    if (this.pendingReplay !== null) {
      return this.pendingReplay.carry ?? emptyCarry();
    }
    return {
      waiting: [...this.waiting.entries()].map(([uuid, entry]) => ({ uuid, ...entry })),
      drained: [...this.drained.entries()].map(([uuid, message]) => ({ uuid, message })),
      plainDrawn: [...this.plainDrawn],
      emptied: [...this.emptied.entries()].map(([uuid, key]) => ({ uuid, key })),
      unturned: [...this.unturned],
      rows: this.clientRowRefs.slice(-JOURNAL_CAP),
      released: [],
    };
  }

  /**
   * Frames still buffered from a journal drained before this load: a seat
   * evicted twice before its first load hands its undrained batch on.
   */
  evictPendingFrames(): SessionUpdate[] {
    return this.pendingReplay === null ? [] : [...this.pendingReplay.frames];
  }

  /**
   * Spend the evicted return's one newest-page read so rows that arrived while
   * its conversation was released are not left to the stale seed.
   *
   * **A rebuilt tail window can carry rows; a tail seed that holds rows still
   * takes this newest read.** The frames its ring kept replay into the copy,
   * so a tail is not always empty. A tail seed whose page holds no chat rows
   * carries a floor cursor instead, and its below-floor read against the
   * transcript is the evicted return's catch-up read: `takePage` clears this
   * debt when that landing arrives (rows, a moved floor cursor, or an ended
   * floor). A window already ended empty - or an empty page that left no rows
   * and no cursor - therefore asks no newest page.
   *
   * The read waits for any ask already in flight; an unshown seat or a closed
   * socket hands it to `showing()` or `missed`, so it still goes out once.
   */
  private evictedReturnRead(): void {
    if (this.pendingReplay !== null) return;
    if (!this.evictedReturn || !this.held.loaded) return;
    if (!this.shown) {
      this.evictedReturn = false;
      this.deferredAsk = true;
      return;
    }
    if (this.inFlight !== null) return;
    // **A zero-turn window with no cursor needs no newest read**: either a
    // floor ended (its below-floor read answered nothing below the floor) or
    // an empty page already landed and left no rows and no handle above them.
    if (this.held.turns.length === 0 && this.held.cursor === null) {
      this.evictedReturn = false;
      return;
    }
    this.evictedReturn = false;
    if (!this.ask(null)) this.missed = true;
  }

  /**
   * Ask for the seat's page from the seed, naming what happens when the ask
   * cannot be made: a closed socket answers nothing, and the reconnect's own
   * subscribe is this column's next answer - its snapshot seeds or asks again
   * through `receive`.
   */
  private askedBySeed(): void {
    if (!this.ask(null)) this.missed = true;
  }

  /** The newest row carries the running row while the core says a turn is running. */
  private answered(held: Conversation): Conversation {
    const last = held.turns.length - 1;
    let changed = false;
    const turns = held.turns.map((turn, at) => {
      // **A result the continuation joined is not the turn's end** (#2405):
      // the append marked that row running when a drawn frame joined it, so
      // the mark is kept while the core still says a turn is in flight -
      // cleared when the core answers false, or when a newer row takes over.
      const wanted =
        at === last && this.turnRunning && (!carriesResult(turn) || turn.running === true);
      if ((turn.running === true) === wanted) return turn;
      changed = true;
      return { ...turn, running: wanted };
    });
    return changed ? { ...held, turns } : held;
  }

  /** The conversation, for a component to draw. */
  get value(): Readable<Conversation> {
    return {
      subscribe: (fn) => {
        // **Every reader arrives on the fold as it stands**, not on the last
        // painted state: a frame's draw may still be waiting for its paint,
        // and whoever attaches now must be handed the newest. This flushes
        // for the second reader as much as the first, which the writable's
        // own start hook cannot do.
        this.flush();
        return this.inner.subscribe(fn);
      },
    };
  }

  /**
   * Listen to the seat and take the page its snapshot carries.
   *
   * **The subscription is the seat's own and outlives the page** (the maintainer,
   * 2026-10-25): a visited seat stays subscribed for the life of the
   * connection, so a conversation holds nothing and a page leaving it sends
   * nothing. A held conversation keeps receiving; the DRAW is what waits. A
   * seat evicted from the held set has no Chat until it is shown again.
   *
   * **The snapshot carries the newest page and its cursor, so the switch does
   * not ask for it twice** (#2420). The subscribe's own answer is seeded as
   * this conversation's first page; a `more` is asked only when that answer
   * carries none (an empty seat, or a refused subscribe), and the history
   * above the seed is asked from the cursor the record carries.
   */
  start(): () => void {
    if (this.running !== null) return this.running;
    // Drain the seat's journal before seeding so no frame can append to it
    // while this Chat is live. An empty journal leaves nothing pending.
    const taken = takeJournal(this.connection, this.key);
    this.pendingReplay =
      taken.frames.length > 0 || taken.carry !== undefined
        ? {
            carry: taken.carry,
            frames: taken.frames,
            overflowReported: false,
          }
        : null;
    // Where the seat already is, for a seat a visit has answered before: a
    // return subscribes nothing, so nothing else would say.
    this.heard(this.heldRunning());
    // **A column that mounts on a seat the client already holds seeds from
    // the seat's own record.** A visited seat keeps its subscription (the maintainer,
    // 2026-10-25), so no snapshot follows a return; the record the frames
    // kept current carries the newest page, and taking it here is what makes
    // a Home round trip draw at once with no read of the seat.
    this.seedFromStore();
    const stopMessages = this.connection.onMessage((message: ServerMessage) =>
      this.receive(message),
    );
    // A page is a question asked over one connection, and a dropped socket
    // takes the answer with it - nothing replays a `more`. **The reconnect's
    // own subscribe is the fresh answer** (#2420): its snapshot carries the
    // newest page, so the hold's re-ask is where the conversation is read
    // again rather than a `more` beside it.
    const stopStatus = this.connection.onStatus((status) => {
      // A dropped socket takes any page in flight with it, and the reconnect
      // answers with an ask of its own - so an ask this conversation was told
      // to forget is answered by nothing, and its count must not outlive it.
      if (status !== 'open') {
        // **A new connection generation.** Anything left on the old socket
        // is older than a leave recorded before this drop; an answer arriving
        // later can name a left occupant as a return.
        this.connectionEpoch += 1;
        // Anything the queue settles while the socket is down dies unheard,
        // so the next snapshot is the only word on those holds - `armed`
        // reads this rather than trusting every snapshot's listing.
        this.missed = true;
        // **An unloaded conversation gets no reconnect ask**, so the
        // subscribe's snapshot is the answer its folded numbers are judged
        // against: capture their high-water now, before frames that arrive
        // later on the new socket move it, or a restarted server's lowered
        // count would never clear the old run's folded numbers.
        if (!this.held.loaded) {
          this.askFoldedHigh = this.sequenceHigh();
        }
        this.evictedReturn = false;
        const held = this.inFlight !== null || this.owed.size > 0;
        // **The walk's ask died with the socket.** Its step line would
        // otherwise have no closing line: the walk is closed here, before the
        // ask it was waiting on is forgotten.
        if (this.walkTo !== null) this.stopWalk(this.walkTo, 'lost');
        this.inFlight = null;
        this.inFlightToken = null;
        dropAsks(this.connection);
        this.lastOlderAsk = null;
        // **The cursor an ask went out for goes with the ask** (#2420): a
        // reconnect's page can spell the very cursor the dead ask carried, and
        // a landing read against it would mark the fill's stop on a page the
        // fill never asked for.
        this.askedBefore = null;
        this.lastOlderLanding = null;
        // A held return-want dies with the socket: the reconnect answers with
        // an ask of its own, and firing the want after it would be a second
        // ask for the same page.
        this.returnWanted = false;
        this.returnWantedFloor = false;
        // And the column is TOLD, not left counting: its own twin of this ask
        // is what holds the prepend compensation on, and nothing else drains
        // it. Only an ask actually in flight counts - a closed socket that was
        // already idle has nothing to forget.
        if (held) this.forgot();
      } else {
        // The reconnect is a new read of the seat: the trim guard goes with
        // the window the dead socket left behind.
        this.trimmedCursor = null;
        // **The reconnect reseeds through a page ask** (#2420): the subscribe's
        // snapshot cannot be the answer to an older ask that may be in flight
        // when it lands, so the newest page is asked for as it was before this
        // PR - reserving the slot and taking its answer's own cursor - and the
        // wait is one ask at a time. A FIRST open asks nothing: the subscribe
        // answers it. **A floor-waiting seat walks its below-floor read
        // instead**, and a rows window whose adopted floor cursor still owes
        // its below-floor read walks that cursor too: the reconnect's missed
        // read is that below-floor read, not a newest page that would answer
        // the same tail. When `older()` cannot go out (the empty-page beat or
        // a closed socket), the missed read is held as a floor-sourced return
        // want for the next landing or the beat's retry.
        if (this.missed && this.held.loaded) {
          if (floorWaiting(this.held) || this.adoptedFloorWalkOwed()) {
            if (!this.older()) {
              this.returnWanted = true;
              this.returnWantedFloor = true;
            }
          } else this.ask(null);
        }
      }
    });
    // A dispatch refused before it left the browser draws its line here: the
    // command's own seat is the column it was sent from, so a line for another
    // seat belongs to that seat's conversation, not this one.
    const stopRefusals = onRefusal((line) => {
      if (line.seat !== subjectKey({ session: this.slot })) return;
      // A refusal before the first load takes its place behind the journal
      // frames, as a notice frame the replay folds in order.
      if (this.pendingReplay !== null) {
        pushCapped(
          this.connection,
          this.key,
          this.pendingReplay.frames,
          { notice: { severity: 'warning', text: line.text } },
          this.pendingReplay,
        );
        return;
      }
      // `appendOnce`: the same line twice in a row is one row, so two Enters
      // on a dead socket draw the refusal once.
      this.appendOnce(
        {
          type: 'system',
          subtype: 'forge_notice',
          severity: 'warning',
          text: line.text,
        },
        true,
      );
    });
    // **The page's own returns, which are the recovery no frame can give.** A
    // suspended window loses the armed paint and can take its deadline with
    // it, so the page becoming able to paint is itself the heal: visibility
    // returning (a display coming back on), a bfcache restore, and the window
    // regaining focus - the live case's shape, a switch to another app rather
    // than a page that went hidden.
    const wake = (): void => this.wake();
    const visible = (): void => {
      if (!document.hidden) wake();
    };
    // A node-env caller drives the store with no page at all
    // (`chat/one-row-per-running-turn.test.ts`), so the page is asked for
    // rather than assumed.
    const hasPage = typeof document !== 'undefined' && typeof window !== 'undefined';
    if (hasPage) {
      document.addEventListener('visibilitychange', visible);
      window.addEventListener('pageshow', wake);
      window.addEventListener('focus', wake);
    }
    this.running = () => {
      stopMessages();
      stopStatus();
      stopRefusals();
      if (hasPage) {
        document.removeEventListener('visibilitychange', visible);
        window.removeEventListener('pageshow', wake);
        window.removeEventListener('focus', wake);
      }
      this.deferredAsk = false;
      this.evictedReturn = false;
      this.snapshotExpected = false;
      this.seatRecoveryOwed = false;
      this.adoptedFloorCursor = null;
      this.adoptedFloorOwed = false;
      this.settledPending = [];
      this.pendingReread = false;
      this.pendingReplay = null;
      this.settleLookup = null;
      this.running = null;
    };
    return this.running;
  }

  /**
   * Record that the ask the column just launched is column-issued, so its
   * settlement is the one that drains the column's own outstanding count.
   *
   * Always succeeds right after `older()` or `retryCut()` returns true:
   * `ask` recorded the token in `owed` synchronously before returning, and no
   * answer can settle it in between. The caller must call this synchronously
   * after that true return, with no await between; asks the conversation
   * issues on its own are never marked.
   */
  markColumnAsk(): void {
    if (this.inFlightToken !== null && this.owed.has(this.inFlightToken)) {
      this.columnAsks.add(this.inFlightToken);
    }
  }

  /**
   * Ask for the turns above the oldest held one, answering whether it asked.
   *
   * **The count is the caller's, but for a cut's re-fetch**: the reader's own
   * pull is sized by what the column has measured (a landing's cost is its
   * real height, #2398), and a walk toward a distant row wants the protocol's
   * full page - its pages land on the way to a place the reader asked to go,
   * and a page of three turns would turn a far jump into dozens of round
   * trips. **A cut inside the newest page always asks the full page**: the cut
   * lies inside it, and the column's measured one-and-a-half viewports would
   * answer with the kept suffix alone. **The landing takes the page's own
   * handle** (see `paysCut`), so a page that moved on between the cut and its
   * re-fetch still leaves the walk above the cut's oldest rows.
   *
   * The answer is what the list turns its compensation on with, and it has to
   * be on BEFORE the page lands: the compensation is applied as the rows
   * change, so a caller that switched it on when the answer arrived would be
   * switching it on after the change it exists for.
   */
  older(turns: number = MORE_TURNS): boolean {
    const { cursor, loaded } = this.read();
    // Nothing above the page already drawn is the server's own `null`, and
    // asking again on it would walk the same page forever. **A seeded page's
    // cursor comes from the record itself** (#2420), so its null is the same
    // end.
    if (!loaded || this.inFlight !== null) return false;
    // An empty page kept the walk where it was, and the retry costs the server
    // a transcript read - so one ask a beat, not one per scroll event, and the
    // beat doubles per consecutive empty (on the 84MB seat a futile retry is
    // not cheap: each ask searches back through the transcript). **A cut's
    // re-fetch is paced by the same beat**: a failed page read must not become
    // one transcript read per scroll event.
    if (this.emptyAt !== 0) {
      const beat = Math.min(EMPTY_RETRY_MS * 2 ** (this.emptyBeats - 1), EMPTY_RETRY_MAX_MS);
      if (Date.now() - this.emptyAt < beat) return false;
    }
    // **A newest page a trim cut comes back whole.** Its rows name the place
    // above the page, not the place above the cut, so the cursor walk would
    // skip the dropped turns; `more` with no cursor returns the newest page
    // again and the merge restores them in their place. **The ask is the full
    // page, not the caller's measured size**: the cut lies inside the newest
    // page, and a page of the column's one-and-a-half viewports would answer
    // with the kept suffix alone.
    if (this.pageCut !== null) return this.ask(null, MORE_TURNS);
    if (cursor === null) return false;
    return this.ask(cursor, turns);
  }

  /**
   * Ask for the turns above from the automatic fill, answering whether it
   * asked.
   *
   * **The fill stops where the trim just cut.** A standing `pageCut` is the
   * newest page re-fetched whole by the reader's own pull, not by a fill that
   * would pay the cut and arm another one; and a cursor a trim just dropped
   * would land the same page back over the window to be dropped again. A
   * reader's pull still calls [`older`], which pays a cut and walks the
   * trimmed cursor; only the automatic fill is gated here.
   */
  automaticOlder(turns: number = MORE_TURNS): boolean {
    if (this.pageCut !== null) return false;
    if (this.trimmedCursor !== null && this.held.cursor === this.trimmedCursor) return false;
    return this.older(turns);
  }

  /**
   * Ask again for a cut page whose re-fetch came back empty, answering
   * whether the ask went.
   *
   * **The column's fill refuses to act on an overflowing column** - which is
   * exactly the column a cut leaves - so its reaskAt timer cannot be the
   * cut's retry. The cut's rows are owed regardless of the fit, and the
   * empty-page beat has already paced this retry.
   */
  retryCut(): boolean {
    if (this.pageCut === null) return false;
    return this.older();
  }

  /**
   * Ask for the newest page again: the read a return after a drop or a
   * deferred ask makes.
   *
   * **Only over a loaded conversation.** A settle can land while the
   * subscribe's snapshot is still being encoded - the queued-update race - and
   * the page asked here would cross beside a snapshot that already carries the
   * newest page: two carries on the big seats (#2420). A load in flight is
   * the subscribe's to answer; a swap is not (see `replaced`, which asks
   * directly because no snapshot follows one).
   */
  refresh(): boolean {
    if (!this.held.loaded) return false;
    if (!this.ask(null)) return false;
    this.trimmedCursor = null;
    return true;
  }

  /**
   * Ask a refused conversation again from the reader's retry control - drawn
   * for a refused conversation that draws no rows (zero turns, or held turns
   * folding to no rows) - or a reopen, answering whether the ask went out.
   *
   * **The refused read is the one re-asked**: the floor cursor for a
   * zero-turn window above a floor or an adopted-floor walk still owed, not a
   * newest page that would answer the same empty tail and leave the window
   * floor-waiting again; the refused older cursor when the refused read was
   * older; the newest page otherwise. A refusal is re-asked only by reader
   * action - this control, a pull, a reopen or a reconnect - never by a timer.
   */
  retryRefused(): boolean {
    const sent = this.refusedFloorRead()
      ? this.older()
      : this.held.loaded
        ? this.refresh()
        : this.ask(null);
    if (sent) this.pendingReread = false;
    return sent;
  }

  /**
   * The outcome of the last older page landing, consumed once.
   *
   * Answers `null` when no older page has landed since the last read - an ask
   * that died without an answer leaves none, and any new ask (newest or
   * older) retires a stored outcome, as a dropped socket or an occupant
   * replacement clears it.
   */
  takeOlderLanding(): { before: string | null; result: 'repeated' | 'failed' | 'progress' } | null {
    const outcome = this.lastOlderLanding;
    this.lastOlderLanding = null;
    return outcome;
  }

  /**
   * The cursor the most recent ask attempt that actually went out carried
   * when that ask was older, or `null` when it was newest or no ask went
   * out.
   *
   * An attempt that could not go out clears it, as a dropped socket and an
   * occupant replacement do. A cut's re-fetch goes out through `older()` as a
   * newest ask, so the restore uses this to arm its older-outcome comparison
   * only for a real older ask.
   */
  olderAskBefore(): string | null {
    return this.lastOlderAsk;
  }

  /**
   * Whether a page read that may carry a row still awaited is owed: one on
   * the wire, the evicted return's newest-page read not yet committed, a
   * failed ask the reconnect or retry will answer, or a refusal the reader's
   * retry, pull, reopen or reconnect will answer.
   *
   * While a read is owed, an absent row is not evidence the conversation
   * outlived it.
   */
  readOwed(): boolean {
    return (
      this.inFlight !== null || this.evictedReturn || this.missed || this.held.refused !== null
    );
  }

  /**
   * Answer a `reread: true` delta that waited for the first load.
   *
   * The server could not build the turn end's settled rows, so the client
   * makes exactly one newest-page read (rule 32's data-loss clause); a hidden
   * seat owes that read to its return, and a busy ask is followed by one
   * newest-page read when it settles.
   */
  private fireReread(): void {
    if (!this.pendingReread) return;
    this.pendingReread = false;
    if (!this.held.loaded) return;
    if (!this.shown) {
      this.deferredAsk = true;
      return;
    }
    const sent = this.refresh();
    if (!sent) {
      this.returnWanted = true;
      this.returnWantedFloor = false;
    }
  }

  /**
   * The seat's page has come on screen, which resumes the DRAW. For a held
   * conversation the state never waited: every frame folded wherever the
   * seat was, so a return draws what is already held.
   *
   * **A return to a held seat that owes no floor read reads nothing of its
   * own.** The subscription outlives the page, so the frames never stopped and
   * what is held is current; the read a return used to make was the old
   * subscription's compensation. **Two floor cases are the read-on-return
   * cases**: a loaded zero-turn window above a floor walks its below-floor read
   * here on the return, and a rows window whose adopted floor cursor still
   * owes its below-floor read walks that cursor here; a seat that is neither
   * floor-waiting nor owed an adopted-floor read reads nothing of its own. The
   * read is this call's own: a hidden seat starts no ask of its own (row
   * 193d9eac), and a reconnect's missed read is the existing reconnect
   * re-read, hidden or shown, which walks the floor cursor when the seat is
   * floor-waiting or owes its adopted-floor read. With an ask already in
   * flight these branches send nothing: the settling landing settles the
   * window - rows land, the floor ends, `takePage`'s post-fold floor walk
   * sends the below-floor read (the floor cursor for a floor-waiting window,
   * the adopted floor cursor for a rows window whose read is still owed), or a
   * repeated-cursor page whose rows are all held back leaves the window
   * floor-waiting with `askedFor` on its cursor and sends no ask. A floor read
   * the empty-page beat or a closed socket holds back is held as a
   * floor-sourced want: the settling landing walks the floor cursor while the
   * floor state still holds, and clears the want without asking a newest page
   * once it has served the read.
   * A seat evicted from the held set has no Chat until shown again, and its
   * return starts a fresh Chat that seeds from the store: a seed that holds
   * rows settles its owed newest-page read through `evictedReturnRead`, while
   * a floor-waiting seed's owed read is the floor walk - the below-floor
   * landing clears the debt when the seed is taken shown, and `showing()`
   * walks the floor cursor when the seed landed hidden.
   * A DROP is the one case that lost frames, and `missed` is what records
   * it - the status handler asks on the reconnect, and a return meeting
   * the same in-flight ask holds its want. An ask deferred while the seat
   * was hidden is paid once here and serves the missed reconnect too: when
   * one read is owed for both, one ask goes out and no second read follows
   * it. A deferred ask met while a swap's snapshot is still on its way waits
   * for that snapshot instead (`snapshotExpected`).
   */
  showing(): void {
    this.trimmedCursor = null;
    if (this.shown) return;
    this.shown = true;
    const owed = this.deferredAsk;
    // **A floor-waiting window sends its below-floor read on the return.**
    // `showing()` sends nothing while the seat is hidden (row 193d9eac); this
    // branch is where the return's below-floor read goes out, and it serves
    // an owed or missed refresh too. **With an ask already in flight** this
    // branch sends nothing and holds nothing: the settling landing settles the
    // window - rows land, the floor ends, `takePage`'s post-fold floor walk
    // sends the below-floor read, or a repeated-cursor page whose rows are all
    // held back leaves the window floor-waiting with `askedFor` on its cursor.
    // A read the empty-page beat or a closed socket holds back leaves a
    // floor-sourced return want for the next landing to serve or clear.
    if (floorWaiting(this.held)) {
      this.deferredAsk = false;
      if (this.inFlight === null && !this.older()) {
        this.returnWanted = true;
        this.returnWantedFloor = true;
      }
    } else if (this.adoptedFloorWalkOwed()) {
      // **An adopted-floor rows window loads its history the same way.** A
      // hidden empty newest tail adopted the floor cursor without a read; the
      // return sends the below-floor read the shown landing would have sent,
      // or holds a floor-sourced want when the beat or a closed socket blocks
      // it.
      this.deferredAsk = false;
      if (this.inFlight === null && !this.older()) {
        this.returnWanted = true;
        this.returnWantedFloor = true;
      }
    } else if (!(!this.held.loaded && this.snapshotExpected)) {
      // **A swap's pushed record pays every debt.** While one is expected the
      // return asks nothing: the pushed record's own conversation page lands
      // only when that record arrives.
      this.deferredAsk = false;
      if (owed) {
        if (this.held.refused !== null) {
          // **A refused conversation's owed read retries the refused read**:
          // the floor cursor for a zero-turn window above a floor or an
          // adopted-floor walk still owed, the refused older cursor when the
          // refused read was older, the newest page otherwise.
          const floor = this.refusedFloorRead();
          const sent = this.retryRefused();
          if (!sent) {
            this.returnWanted = true;
            this.returnWantedFloor = floor;
          }
        } else {
          const sent = this.held.loaded ? this.refresh() : this.ask(null);
          if (!sent) {
            this.returnWanted = true;
            this.returnWantedFloor = false;
          }
        }
      } else if (this.missed && !this.refresh()) {
        this.returnWanted = true;
        this.returnWantedFloor = false;
      } else if (this.held.refused !== null && this.inFlight === null) {
        // **A refused conversation is re-asked on the return.** A refusal is
        // drawn and never put on a timer; the reopen retries the refused read
        // the way the retry control does: the floor cursor for a zero-turn
        // window above a floor or an adopted-floor walk still owed, the
        // refused older cursor when the refused read was older, the newest
        // page otherwise.
        const floor = this.refusedFloorRead();
        const sent = this.retryRefused();
        if (!sent) {
          this.returnWanted = true;
          this.returnWantedFloor = floor;
        }
      }
    }
    // **A refusal met while away is drawn, never re-asked by a timer.** The
    // reopen above and the reader's pull or retry control ask the page.
  }

  /**
   * A return whose refresh was swallowed: fire it now that the ask settled.
   *
   * Any pending want tries the floor cursor - the below-floor walk of a
   * floor-waiting window or a rows window whose adopted floor cursor still
   * owes its below-floor read - while that state holds. A floor-sourced want
   * clears without asking a newest page once the settling landing served the
   * read; only a non-floor-sourced want with the floor state gone asks newest.
   * A blocked `older()` (the empty-page beat or a closed socket) spends the
   * want here; only `showing()` re-holds it.
   */
  private returnIfWanted(): void {
    if (!this.returnWanted) return;
    const floorWant = this.returnWantedFloor;
    this.returnWanted = false;
    this.returnWantedFloor = false;
    // A landing for a seat nobody draws asks nothing: the want is owed the
    // next `showing()`, which spends it once.
    if (!this.shown) {
      this.deferredAsk = true;
      return;
    }
    // **A floor-waiting seat walks its floor cursor**: a newest page would
    // answer the same empty tail again. A rows window whose adopted floor
    // cursor still owes its below-floor read walks that cursor the same way.
    if (floorWaiting(this.held) || this.adoptedFloorWalkOwed()) this.older();
    else if (!floorWant) this.ask(null);
  }

  /**
   * Whether the below-floor read of an adopted floor cursor is still owed on
   * a rows window, which walks the cursor on a return, on the reconnect's
   * missed read, on a settling landing while shown, and on a refused retry.
   */
  private adoptedFloorWalkOwed(): boolean {
    return (
      this.adoptedFloorCursor !== null &&
      this.adoptedFloorOwed &&
      this.held.loaded &&
      this.held.turns.length > 0 &&
      this.held.cursor === this.adoptedFloorCursor
    );
  }

  /**
   * Whether a refused conversation's retry walks an older cursor: a
   * zero-turn window holding a floor cursor (its refusal leaves it waiting
   * below a floor), a rows window whose adopted floor cursor still owes its
   * below-floor read, or a refused older read whose cursor was the last ask
   * that went out. Every other refused conversation asks the newest page.
   */
  private refusedFloorRead(): boolean {
    const zeroTurnFloor = this.held.turns.length === 0 && this.held.cursor !== null;
    return zeroTurnFloor || this.adoptedFloorWalkOwed() || this.askedBefore !== null;
  }

  /** The seat's page has gone: the draw stops, the fold does not. */
  leaving(): void {
    this.shown = false;
    // **A walk belongs to the seat's reader** (row 193d9eac): one armed when
    // the page goes would step pages on hidden landings - the whole newest
    // page when a cut stands - for rows nobody draws. It closes with the
    // page; the column's fill walks again when the seat is shown.
    if (this.walkTo !== null) this.stopWalk(this.walkTo, 'hidden');
    // **A seat the reader has left keeps only its newest window** (the maintainer,
    // 2026-10-23) while it stays in the held working set: the conversation goes
    // on folding every frame for the seat, but the history read on the way up
    // is not worth holding for a page nobody is drawing. A return re-reads it
    // from the first kept turn's cursor like any trimmed stretch. A seat the
    // set later evicts stops folding and catches up through one newest-page
    // read on its next show.
    this.trim();
  }

  /**
   * Where the reader is, which decides whether the newest turn is followed.
   *
   * **The rule comes from the view this client replaced, and it is exact.**
   * There, `auto_scroll` was re-engaged by the clamp only at `scroll_offset >=
   * max_scroll`, and disengaged by any scroll up - so a reader parked a few
   * pixels short of the end is reading, not following, and the column may not
   * move under them. A threshold here would pull them down mid-sentence.
   *
   * `bySend` marks the one arm that may move a reader who is not at the foot:
   * the frame carries their own words, so the foot goes under their eyes
   * wherever they were.
   */
  following(follows: boolean, bySend = false): void {
    const armed = follows && bySend;
    this.fold((held) =>
      held.following === follows && held.send_armed === armed
        ? held
        : { ...held, following: follows, send_armed: armed },
    );
  }

  /**
   * Drop the OLDEST rows until the held set is inside the window.
   *
   * **A landing's run is dropped whole, except the newest page's, which may be
   * cut down to the live turn.** A page's rows share the cursor that
   * re-fetches the page, so a row dropped from inside one would be skipped by
   * the cursor walk - and the subscribe seed is the one page `more` can never
   * name again by a cursor, which is why the seed floor bounds the older-run
   * path (the maintainer, 2026-10-23, sharpened in #2532's reviews). The
   * newest page is different: `more` with no cursor returns the newest page
   * again (bounded by `more_page_cap_kb` like any page), so a cut inside it -
   * including a seed that is still the newest page - is paid back with that
   * ask (see `pageCut`) and the dropped turns come back in their place.
   * **The live turn is the floor**: a trim never splits the newest turn,
   * which has no page behind it to re-fetch it (a turn trim is cross-turn
   * only).
   *
   * **The kept top row's `before` is the ask that re-fetches the trimmed
   * stretch** - the page above the kept top - and it is the one the first kept
   * turn carries. **Unless the kept top is the newest page's floor**: a page
   * repeats the held tail, and a repeated row keeps the stamp of the page that
   * first fetched it - which is stale after a refresh - so a kept floor row
   * takes the newest page's own cursor instead (see `pageCursor`).
   *
   * `keepFrom` is the row the column is drawing at its top edge: a fitting
   * column, whose whole conversation is on screen, passes it so nothing under
   * the reader is dropped. Reading back through history may hold more than the
   * window; the column trims where the reader returns to the latest or its
   * latest row lands, leaving an exploration alone while it happens.
   */
  trim(keepFrom: string | null = null): void {
    this.fold((held) => {
      // The held byte count is exact for everything held (see `heldBytes`,
      // which every landing, merge and retraction re-takes), so a window
      // inside the budget costs no scan at all on the hidden-seat path.
      if (held.bytes <= HISTORY_WINDOW_BYTES) return held;
      const rows = held.turns;
      // The count is recomputed from the rows themselves: frames, heals and
      // retractions move messages without touching the running sum, and an
      // over-count would drop a page the window had room for.
      const size = this.heldBytes(rows);
      if (size <= HISTORY_WINDOW_BYTES) return held;
      const indexOf = (key: string | null): number =>
        key === null ? rows.length : rows.findIndex((r) => r.key === key);
      // **The live turn is the floor.** A page cut is re-fetchable; a turn the
      // frames built has no page behind it to re-read it, so it is never split.
      const newest = rows.length - 1;
      // **The newest page is cuttable from its own floor to the live turn.**
      // Keyed on the floor's position, not on the last row's block: a frame or
      // a running mark rebuilds a row as a new object, which loses its block,
      // and a block-identity test would then drop the page's rows through the
      // whole-run path with no cut armed - the row loss this cut exists to
      // prevent.
      const floor = indexOf(this.pageFloor);
      const cutFrom = this.pageFloor !== null && floor >= 0 ? floor : rows.length;
      const keep = indexOf(keepFrom);
      // **The seed floor bounds the older-run path only.** The subscribe's
      // page is the one page `more` can never name again, so a landing's run
      // is never dropped across it - but the newest page BELOW it is cuttable
      // by its own ask, so the cut path is bounded by the reader's row and
      // the live turn instead.
      const runStop = Math.min(
        indexOf(this.seedFloor) < 0 ? rows.length : indexOf(this.seedFloor),
        keep < 0 ? rows.length : keep,
        newest,
      );
      // **An in-play row is not the cut's to take.** A turn the frames built,
      // a running mark or the pile's held send has no page behind it: `more`
      // with no cursor cannot restore it, so the cut stops above the first
      // one after the page's floor.
      let cutStop = Math.min(keep < 0 ? rows.length : keep, newest);
      for (let index = cutFrom; index < cutStop; index += 1) {
        if (inPlayRow(rows[index])) {
          cutStop = index;
          break;
        }
      }
      let bytes = size;
      // The first row the older-run path keeps: the seed it stopped at, or the
      // first row of the newest page when no run could be dropped.
      let runAt = 0;
      // The first row the cut keeps; equal to `cutFrom` while no cut ran.
      let cutEnd = cutFrom;
      let cutPage = false;
      // **The older runs above the page's floor**, dropped whole down to the
      // seed floor or the row the reader is looking at.
      while (runAt < cutFrom && runAt < runStop && bytes > HISTORY_WINDOW_BYTES) {
        const row = rows[runAt];
        const block = row === undefined ? undefined : BLOCK.get(row);
        // A landing's run is contiguous; never split it, and never cross the
        // seed floor, the reader's row, or the newest page's rows.
        let end = runAt + 1;
        while (end < rows.length) {
          const next = rows[end];
          if (next === undefined || BLOCK.get(next) !== block) break;
          end += 1;
        }
        if (end > runStop || end > cutFrom) break;
        for (let index = runAt; index < end; index += 1) {
          const dropped = rows[index];
          if (dropped !== undefined) bytes -= turnBytes(dropped);
        }
        runAt = end;
      }
      // **When the runs stop and the window is still over, the newest page is
      // cut from its own floor** - the seed above it bounds nothing here - one
      // whole turn at a time, down to the reader's row, the first in-play row
      // or the live turn. The rows the run path kept (the seed) stay, so the
      // kept list is that stretch followed by the cut page's newest turns.
      if (bytes > HISTORY_WINDOW_BYTES && cutFrom < cutStop) {
        cutEnd = cutFrom;
        while (cutEnd < cutStop && bytes > HISTORY_WINDOW_BYTES) {
          const row = rows[cutEnd];
          if (row !== undefined) bytes -= turnBytes(row);
          cutEnd += 1;
          cutPage = true;
        }
      }
      if (runAt === 0 && cutEnd === cutFrom) return held;
      if (cutPage && this.pageCut === null) this.pageCut = this.pageFloor;
      const turns =
        cutEnd > cutFrom
          ? [...rows.slice(runAt, cutFrom), ...rows.slice(cutEnd)]
          : rows.slice(runAt);
      const top = turns[0];
      // **A trim may not drop rows no read can restore.** A newest-page cut
      // is re-fetched whole through `pageCut`. A row with no `before` handle
      // - a turn a settled delta or live frame built, with no page behind it -
      // has no cursor to walk back with, so dropping rows under such a kept
      // top arms the same whole newest-page re-fetch instead of leaving the
      // dropped turns unreachable.
      const dropped = runAt > 0 || cutEnd > cutFrom;
      if (dropped && this.pageCut === null && top !== undefined && top.before === undefined) {
        this.pageCut = top.key;
      }
      // **A kept floor row takes the newest page's cursor, not its own.** The
      // row's `before` belongs to the page that first fetched it; the newest
      // page's handle is what names the place above the kept window.
      const cursor =
        top !== undefined && top.key === this.pageFloor && this.pageCursor !== null
          ? this.pageCursor
          : (top?.before ?? held.cursor);
      // **The cursor an automatic fill must not ask straight back.** The trim
      // just dropped the page it names; the fill stays stopped while the held
      // cursor still equals it (see `automaticOlder`).
      if (dropped) this.trimmedCursor = cursor;
      // **The trim is written as it happens.** A window that keeps cutting
      // while a walk keeps feeding it is the 2026-12-06 storm, and without
      // this line the client half of it is only inferable from the server's
      // page pattern. `bytes` is the window before the cut, so the next
      // landing's growth can be read against it.
      noteChatMove(this.slot, {
        what: 'trim',
        bytes: size,
        dropped: rows.length - turns.length,
        page_cut: cutPage,
      });
      return {
        ...held,
        turns,
        bytes: this.heldBytes(turns),
        cursor,
      };
    });
    this.pruneClientRows(this.held.turns);
  }

  /**
   * The window's own count: every held row, plus the frames waiting for a turn.
   *
   * **Exact, by two routes.** A landing, a merge and a retraction re-take the
   * sum from what is held, because each moves the set without moving a
   * counter; a frame that only appends adds its own JSON to the carried count,
   * because re-summing there would walk the whole window on every frame (the
   * fold-cost guard caught exactly that). The per-row sums are cached by
   * message array, so a re-take is a lookup per row, not a re-stringify.
   */
  private heldBytes(turns: readonly { messages: unknown[] }[]): number {
    let bytes = turnsBytes(turns);
    for (const message of this.unturned) bytes += messageBytes(message);
    return bytes;
  }

  private read(): Conversation {
    return this.held;
  }

  /** Claim the outcome of one ask this conversation sent, if `token` is one. */
  private claimAsk(token: number | null): boolean {
    if (token === null) return false;
    return this.owed.delete(token);
  }

  /**
   * Settle one token's column attribution, answering whether the column issued
   * it. A token is claimed once: settlement removes it from the set.
   */
  private settleColumn(token: number | null): boolean {
    if (token === null) return false;
    return this.columnAsks.delete(token);
  }

  /**
   * Clear the column-issued asks on a whole-debt forget, answering whether any
   * was still held.
   */
  private takeColumnAsks(): boolean {
    const column = this.columnAsks.size > 0;
    this.columnAsks.clear();
    return column;
  }

  /**
   * Publish whether a newest-page ask (or a refusal's floor-cursor retry) is
   * in flight, when that changed.
   *
   * **Kept on the record for the Retry control of a refused conversation that
   * draws no rows** (zero turns, or held turns that fold to no rows): a
   * reopen's return read and a `snapshot_push` fault's read are conversation
   * asks rather than column asks, so the column's own count cannot see them.
   */
  private noteAskingNewest(asking: boolean): void {
    if (this.held.newestAskInFlight === asking) return;
    this.fold((held) => ({ ...held, newestAskInFlight: asking }));
  }

  private ask(before: string | null, turns: number = MORE_TURNS): boolean {
    if (this.inFlight !== null) return false;
    // Any new ask retires the previous older landing's outcome, newest asks
    // included: a page-cut re-fetch must not let an unconsumed older outcome
    // decide the restore.
    this.lastOlderLanding = null;
    this.lastOlderAsk = null;
    this.inFlight = before === null ? 'newest' : 'older';
    this.askedBefore = before;
    // A closed socket answers nothing, so the flag must not stay set waiting
    // on a page that was never asked for - and the caller has to know, because
    // what it does with the answer is hold a reader's place while it arrives.
    const page = Math.max(1, Math.min(MORE_TURNS, Math.round(turns)));
    if (this.connection.more(this.slot, before, page)) {
      this.inFlightToken = noteAsk(this.connection, this.key);
      this.owed.add(this.inFlightToken);
      this.lastOlderAsk = before;
      this.askFoldedHigh = this.sequenceHigh();
      // A committed newest-page ask is the evicted return's newest-page read.
      if (before === null) this.evictedReturn = false;
      this.noteAskingNewest(before === null || this.held.refused !== null);
      // The cursor an older ask went out for is the fill's stop until a
      // landing says what came back; a newest ask has none to record.
      if (before !== null) this.fold((held) => ({ ...held, askedFor: before }));
      return true;
    }
    this.inFlight = null;
    this.inFlightToken = null;
    this.askedBefore = null;
    return false;
  }

  /**
   * Fold a refusal into the conversation: the refusal stands as the load, the
   * walk closes, and every ask this seat still held is forgotten so its late
   * answer cannot land on top. Shared by a refused `more` and by the refused
   * subscribe answer to a seat recovery this Chat delegated to its watcher.
   */
  private foldRefusal(why: string): void {
    // **A refused ask leaves the walk with nothing to wait for.** Closing it
    // here is what keeps every step line paired with its closing one: the
    // retry asks the newest page, not the walk's cursor.
    if (this.walkTo !== null) this.stopWalk(this.walkTo, 'lost');
    // A refused ask and every other live ask this seat still had are over;
    // they stay queued as forgotten tombstones so their late answers retire
    // their own tokens (`ask-ledger.ts`).
    this.inFlight = null;
    this.inFlightToken = null;
    forgetAsks(this.connection, this.key);
    // A refusal settles every ask this conversation was holding; the column
    // clears the whole debt, and late answers cannot drain a new ask's count.
    this.owed.clear();
    // A refusal is a settled ask like any other, and what a return wanted is
    // what the retry asks for - the want goes with it rather than riding a
    // second ask at the same refused core.
    this.returnWanted = false;
    this.returnWantedFloor = false;
    this.evictedReturn = false;
    this.fold((held) => ({
      ...held,
      refused: why,
      loaded: true,
      dropped: held.dropped + 1,
      settledAsks: held.settledAsks + (this.takeColumnAsks() ? 1 : 0),
      askedFor: null,
      newestAskInFlight: false,
    }));
    // **The refusal is a load too.** A refusal sets `loaded` without a page
    // landing, so deltas that waited for the first load are applied here
    // rather than stranded until some later page.
    this.drainSettled();
    this.applyPendingReplay();
  }

  private receive(message: ServerMessage): void {
    // Read the retirement for this message. Both transports retire the ask in
    // `deliver` before any listener runs, so this call only reads the result
    // cached for the message; retirement is idempotent per message, and an
    // evicted seat has no `receive` listener of its own.
    const retired = retireFor(this.connection, message);
    switch (message.kind) {
      case 'page': {
        if (!sameSlot(message.conversation, this.slot)) return;
        if (retired === null) {
          // **The ask is what a page's direction is read from, and a page with
          // no ledger token is an UNTRACKED page**: the ledger holds no ask
          // for the seat after `dropAsks` on a dropped socket or a seatless
          // refusal, or the page answered an ask this client never sent. It
          // is still folded - a page is the conversation, and the merge is
          // keyed by what it carries - but with no ask in flight it may not
          // start, stop or advance a walk (`asked` false). It still takes the
          // newest-landing lifecycle path (`crossing` false): its direction
          // defaults to newest, it takes the newest-page floors and cursor
          // under the normal newest cursor rule, advances the landing count
          // and clears a refusal; the ask-gated walk steering, cut pay or
          // clear and `askedFor` stay untouched. That was the second half of
          // the 2026-12-06 storm: a page with no ask folded as an answered
          // newest page recomputed the walk target and re-armed the walk a
          // settle had just ended. A page with no ledger token while an ask is
          // in flight is an untracked answer, and is treated as that ask's
          // answer so the slot cannot stay stuck; it settles the column's
          // count only when that ask was one the column issued.
          const asked = this.inFlight !== null;
          const settles = asked && this.settleColumn(this.inFlightToken);
          if (asked) this.claimAsk(this.inFlightToken);
          this.takePage(
            message.turns,
            message.cursor,
            this.inFlight ?? 'newest',
            asked,
            'page',
            true,
            false,
            null,
            settles,
          );
          return;
        }
        if (retired.state === 'live') {
          const settles = this.settleColumn(retired.token);
          this.claimAsk(retired.token);
          // A live token other than this conversation's in-flight ask is an
          // answer to another ask for the seat - a predecessor's, a stopped
          // one's - and is dropped rather than allowed to clear or steer this
          // conversation's read.
          if (retired.token !== this.inFlightToken) return;
          const asked = this.inFlight !== null;
          this.takePage(
            message.turns,
            message.cursor,
            this.inFlight ?? 'newest',
            asked,
            'page',
            true,
            false,
            null,
            settles,
          );
          return;
        }
        if (retired.state === 'superseded') {
          // A superseded tombstone's late answer folds as a superseded
          // crossing landing by its recorded direction and cursor; no
          // metadata drops it (`ask-ledger.ts`). It settles the column's
          // count only when the tombstone is one this conversation sent, and
          // only when the column issued that ask, not an internal one.
          const meta = retired.meta;
          const settles = this.settleColumn(retired.token);
          this.claimAsk(retired.token);
          if (meta === null) return;
          this.takePage(
            message.turns,
            message.cursor,
            meta.direction,
            false,
            'page',
            true,
            true,
            meta.before,
            settles,
          );
          return;
        }
        // A forgotten ask's answer is dropped.
        this.claimAsk(retired.token);
        this.settleColumn(retired.token);
        return;
      }
      case 'settled_turns': {
        // **The server's folded turn(s), pushed as a delta at turn end**
        // (rule 32: one whole read per subscription, then updates and
        // deltas). The live turn a turn end settled is replaced in place; a
        // conversation still loading holds the delta, because the snapshot it
        // is waiting for was encoded before the turn ended and may not carry
        // these rows.
        if (!sameSlot(message.slot, this.slot)) return;
        if (message.reread === true) {
          // **The server could not build the turn end's settled rows.** The
          // client answers with one newest-page read and settles nothing; an
          // unloaded seat owes that read once the snapshot lands, and a hidden
          // seat owes it to its return.
          if (!this.held.loaded) {
            this.pendingReread = true;
            return;
          }
          if (!this.shown) {
            this.deferredAsk = true;
            return;
          }
          if (!this.refresh()) {
            this.returnWanted = true;
            this.returnWantedFloor = false;
          }
          return;
        }
        if (!this.held.loaded) {
          // **A bounded queue is a defence, not the fix.** An authoritative
          // snapshot loads the conversation even when its page is empty, so
          // settled deltas apply on arrival; a delta arriving before that
          // screenshot lands waits here. The cap only keeps a stuck unloaded
          // seat from holding every turn end's JSON without bound, and the
          // newest deltas are the ones that still matter.
          if (this.settledPending.length >= SETTLED_PENDING_CAP) this.settledPending.shift();
          this.settledPending.push(message.turns);
          return;
        }
        this.takePage(message.turns, null, 'newest', false, 'settled');
        return;
      }
      case 'error':
        // A refusal names what failed rather than which subject, and the
        // socket hands a listener EVERY message it receives - so a page that
        // took any error as its own would draw a refused subscription, or a
        // refused command, as a conversation this forge will not answer for.
        //
        // **A refused subscribe is the one answer that leaves no snapshot**
        // (#2420): whatever this conversation holds is now stale, so the
        // seat's page is asked - the old `more` path - and its own seated
        // answer or refusal draws and retries. The error names the seat it
        // refused, so another seat's refused read is not this conversation's.
        if (message.what === 'subscribe') {
          // A refusal this side attributed to a non-seat subject - the home,
          // a project's board - is not this conversation's, loaded or not.
          if (message.subject !== undefined && seatOfSubject(message.subject) === null) return;
          if (message.seat != null) {
            if (subjectKey({ session: message.seat }) !== this.key) return;
            // **A refused subscribe asks no page.** The refusal is drawn by
            // the seat store, and the pushed record answers when the session
            // appears.
            this.snapshotExpected = false;
            // **A released-before-answer sentence is bookkeeping, not a
            // refusal.** The socket sends it when a refresh or unsubscribe
            // cancelled the superseded ask; it must not fold as the
            // recovery's refusal.
            if (message.why === RELEASED_BEFORE_ANSWER) return;
            if (this.seatRecoveryOwed) {
              // **A refused seat recovery is this conversation's answer
              // too.** The pushed record faulted and the held seat watcher
              // took the recovery read; its subscribe refused, so nothing
              // else will load this chat. Fold the refusal through the same
              // path a refused page takes so the refused state keeps its
              // Retry.
              this.seatRecoveryOwed = false;
              this.foldRefusal(message.why);
            }
            return;
          }
          // **A seatless refusal names no seat**: an older server's, or a
          // non-session subject's. It asks no page either.
          if (!this.held.loaded || this.missed) {
            this.snapshotExpected = false;
          }
          return;
        }
        // **A faulted pushed record after a swap clears the wait and asks the
        // page.** The swap emptied the chat and left its page to the pushed
        // record; the server naming the fault says that record is not coming,
        // so the expectation is cleared and the newest-page read goes out -
        // or is armed for the return when the seat is hidden.
        if (message.what === 'snapshot_push') {
          if (message.seat == null || subjectKey({ session: message.seat }) !== this.key) return;
          this.snapshotExpected = false;
          // **A held seat subscription owns the recovery read.** Its watcher
          // re-reads the record on this same fault, and the fresh snapshot
          // answer carries the conversation page this chat takes in
          // `case 'snapshot'` - a newest-page read here would duplicate that
          // whole encode. Record that this seat's recovery is owed to that
          // watcher so a refused subscribe for it folds here.
          if (this.connection.holds({ session: this.slot })) {
            this.seatRecoveryOwed = true;
            return;
          }
          // A direct recovery answers the fault itself, so no watcher debt
          // stands.
          this.seatRecoveryOwed = false;
          if (!this.shown) {
            this.deferredAsk = true;
            return;
          }
          if (this.inFlight !== null) return;
          const sent = this.held.loaded ? this.refresh() : this.ask(null);
          if (!sent) this.missed = true;
          return;
        }
        if (message.what !== 'more') return;
        // **And a refusal for ANOTHER seat is not this conversation's.** The
        // connection is shared, so every chat hears every error: a background
        // seat's refusal - the everyday no-session-yet state, re-asking every
        // couple of seconds - would otherwise land on THIS seat's column and
        // let the restore run in the middle of a prepend it must leave alone.
        // **A seatless refusal is the wire's null, not an absent field**
        // (#2420) - an older server, or a non-session subject - and is read
        // the old way: it is this seat's.
        if (message.seat != null && subjectKey({ session: message.seat }) !== this.key) return;
        // **A crossing refusal from a stopped or evicted ask is not this ask's
        // answer**: its ledger token differs from the ask in flight (or is a
        // tombstone), so it is consumed and the new ask stays in flight, its
        // walk and its evicted-return read untouched. A seatless refusal
        // retires no token and keeps the old reading: it is this seat's.
        if (
          retired !== null &&
          (retired.state !== 'live' || retired.token !== this.inFlightToken)
        ) {
          // A crossing refusal for one of this conversation's own superseded
          // asks still settles it, though it steers no current ask - and only
          // when that ask was column-issued.
          const column = this.settleColumn(retired.token);
          if (this.claimAsk(retired.token) && column) {
            this.fold((held) => ({ ...held, settledAsks: held.settledAsks + 1 }));
          }
          return;
        }
        // A refusal answers this ask and any other this seat still held.
        this.foldRefusal(message.why);
        return;
      case 'snapshot':
        // The seat's own record, which is where the core's answer for a turn in
        // flight crosses: a page can be taken before this lands - `more` is
        // asked first - so it is read here rather than at the page. **The
        // queue rides it too**, and that is what arms the hold for the reader
        // the hold was built for: a client attaching mid-queue gets no backlog
        // of `prompt_queued` frames - the pending backlog goes to the
        // first-ever subscriber alone - so without this read a fresh load, a
        // refresh or a seat switch mid-queue meets the card and the row at
        // once, the exact duplicate the quieting exists to stop.
        if (subjectKey(message.subject) === this.key) {
          // **A subscribe's answer is the newest page** (#2420): every session
          // subscribe is answered with the page a `more` would fetch, so a
          // switch that asked for both would ship the conversation twice. The
          // first load is seeded from it and a saved conversation refreshed
          // from it - a page opened fresh draws this same answer - and `more`
          // is asked only when the answer brought no page. **An answer for an
          // occupant this conversation has left is a wipe, not a merge** - the
          // rule `session/live.ts` keeps by epoch.
          const fresh = !this.held.loaded;
          const pushed = message.push !== undefined;
          const header = (
            message.data as {
              header?: { session_id?: unknown; seq?: unknown };
            } | null
          )?.header;
          const headerSeq = typeof header?.seq === 'number' ? header.seq : null;
          const occupant =
            typeof header?.session_id === 'string' && header.session_id !== ''
              ? header.session_id
              : null;
          const sameOccupant =
            occupant === null || this.held.sessionId === null || occupant === this.held.sessionId;
          const data = (message.data ?? {}) as { conversation?: unknown };
          const conversation = (data.conversation ?? {}) as {
            turns?: unknown;
            cursor?: unknown;
          };
          const rows = pageTurns(conversation.turns);
          // **A conversation with a cursor is authoritative, even empty.**
          // Missing conversation or cursor is a malformed record, reported
          // rather than repaired by a read.
          const validPage =
            data.conversation !== null &&
            typeof data.conversation === 'object' &&
            Object.hasOwn(conversation, 'cursor');
          const cursor = typeof conversation.cursor === 'string' ? conversation.cursor : null;
          const named = validPage;
          if (pushed) {
            if (occupant !== null && !sameOccupant) {
              if (!validPage) {
                report('a seat snapshot carried no conversation cursor', message.data);
                return;
              }
              // **A pushed record naming another occupant is the swap the
              // page missed**, the server's current record replacing a
              // `session_replaced` frame the wire lost. The swap resets the
              // chat, and the record's own conversation page seeds it.
              this.replaced(occupant);
              this.noteSession(occupant);
              this.heard(runningOf(message.data));
              this.takePage(rows, cursor, 'newest', true, 'snapshot', named);
              this.recordSeq = headerSeq === null ? null : headerSeq - 1;
              this.snapshotExpected = false;
              return;
            }
            if (sameOccupant) {
              this.noteSession(occupant);
              this.heard(runningOf(message.data));
            }
            // **A pushed record's page is the newest window.** An ask in
            // flight when it lands was encoded before it, so it is superseded
            // with its direction and cursor; the pushed page is taken instead.
            if (this.inFlightToken !== null) {
              const token = this.inFlightToken;
              if (this.inFlight !== null) {
                forgetAsk(this.connection, this.key, token, {
                  direction: this.inFlight,
                  before: this.askedBefore,
                });
              }
            }
            forgetAsks(this.connection, this.key);
            this.inFlight = null;
            this.inFlightToken = null;
            this.askedBefore = null;
            if (validPage) {
              this.adoptBoundary(headerSeq, fresh);
              this.takePage(rows, cursor, 'newest', true, 'snapshot', named);
              this.recordSeq = headerSeq === null ? null : headerSeq - 1;
              if (sameOccupant) this.armed(message.data);
              // A pushed record carries its own page and is authoritative even
              // when empty; an empty tail window above a floor walks its
              // below-floor read through `takePage`'s post-fold floor walk.
            } else {
              report('a seat snapshot carried no conversation cursor', message.data);
              this.noteAskingNewest(false);
            }
            if (sameOccupant) {
              this.snapshotExpected = false;
              this.seatRecoveryOwed = false;
            }
            if (this.evictedReturn && this.inFlight === null) this.evictedReturnRead();
            return;
          }
          // **An answer naming an occupant this chat has not held, or left
          // on an earlier connection, is a swap or return.** A reconnect after
          // an offline `/new`, `/resume` or respawn answers the re-subscribe
          // with the new occupant's record; without this the fresh page would
          // be folded onto the occupant the chat left behind. An answer naming
          // an occupant left on THIS connection generation ran before the push
          // that replaced it, so it is dropped below.
          const leftAt = occupant === null ? undefined : this.leftOccupants.get(occupant);
          const staleLeft = leftAt !== undefined && leftAt === this.connectionEpoch;
          if (occupant !== null && !sameOccupant && !staleLeft) {
            if (!validPage) {
              report('a seat snapshot carried no conversation cursor', message.data);
              return;
            }
            this.replaced(occupant);
            this.noteSession(occupant);
            this.heard(runningOf(message.data));
            this.takePage(rows, cursor, 'newest', true, 'snapshot', named);
            this.recordSeq = headerSeq === null ? null : headerSeq - 1;
            this.snapshotExpected = false;
            return;
          }
          if (sameOccupant) {
            this.noteSession(occupant);
            this.heard(runningOf(message.data));
          }
          if (fresh && sameOccupant) {
            // **An authoritative record loads the conversation even when its
            // page is empty** - otherwise a hidden seat sits unloaded while
            // every turn end queues a delta behind it. An empty snapshot asks
            // nothing; a floor-waiting empty tail window walks the below-floor
            // read through `takePage`'s post-fold floor walk instead.
            if (validPage) {
              this.adoptBoundary(headerSeq, fresh);
              this.takePage(rows, cursor, 'newest', true, 'snapshot', named);
            } else {
              report('a seat snapshot carried no conversation cursor', message.data);
            }
          } else if (
            sameOccupant &&
            rows.length === 0 &&
            validPage &&
            (this.inFlight === null || this.inFlight === 'newest')
          ) {
            // A restarted run's empty newest answer lowers the boundary; an answer
            // racing an older-history ask is ignored with its page.
            this.adoptBoundary(headerSeq, fresh);
          } else if (sameOccupant && rows.length > 0 && this.inFlight === null) {
            // **This is what keeps a stale answer out.** `takePage` places the
            // page after everything held, and a snapshot can be a picture the
            // server built before frames this column already has - taken, it
            // inverts the column and moves its trim floor. Only a page newer
            // than the newest held frame is taken, and a stamp-less answer
            // cannot say either way, so no page is taken for it here; when
            // both sides are unstamped the record boundary still advances (the
            // branch below). `inFlight` is this column's own page ask: it
            // keeps a landing it is waiting for from being answered twice, and
            // says nothing about any other read.
            const pageNewest = newestStampMs(rows.flatMap((row) => messagesOf(row)));
            const heldNewest = newestStampMs(this.held.turns.flatMap((turn) => turn.messages));
            if (pageNewest !== null && (heldNewest === null || pageNewest > heldNewest)) {
              if (!validPage) {
                report('a seat snapshot carried no conversation cursor', message.data);
              } else {
                this.adoptBoundary(headerSeq, fresh);
                this.takePage(rows, cursor, 'newest', true, 'snapshot', named);
              }
            } else if (validPage && heldNewest === null && pageNewest === null) {
              // Neither side carries a stamp, so the page is not provably
              // stale; its record still advances the boundary.
              this.adoptBoundary(headerSeq, fresh);
            }
          }
          if (sameOccupant) {
            this.snapshotExpected = false;
            this.seatRecoveryOwed = false;
            this.armed(message.data);
          }
          // A snapshot ignored as stale took no page and asked none, so the
          // seeded record's newest-page read is still owed; an in-flight ask
          // keeps it for that landing's `takePage`.
          if (this.evictedReturn && this.inFlight === null) this.evictedReturnRead();
        }
        return;
      case 'update': {
        // **Every frame folds for seats whose conversation is held** (the
        // maintainer, 2026-10-09): the state is lossless for every held seat,
        // and whether a seat is shown gates only what is DRAWN - the column
        // hands a left seat's value to `kept` rather than to the screen.
        // Dropping frames for an unshown seat made its state the place a
        // conversation was lost: the frames that crossed while a page was
        // suspended or a seat was away were gone, and the return's reads
        // could not restore what the bounded window had itself already
        // dropped. For an evicted seat, transcript rows are restored by its
        // return's newest-page read, and the live-only frames a page cannot
        // restore are journaled on the connection (`eviction-journal.ts`) and
        // replayed on the seed.
        const at = slotOf(message.update);
        const ours = at === null || sameSlot(at, this.slot);
        const seq = ours && typeof message.seq === 'number' ? message.seq : null;
        const span = typeof message.span === 'number' && message.span > 0 ? message.span : 1;
        if (seq !== null) {
          const variant = variantOf(message.update);
          if (variant === 'connected' || variant === 'session_replaced') {
            // **A numbered seal restarts the seat's count at 1.** Its own
            // number closes the old run and is not folded into the new one.
            this.foldedFrames = [];
            this.recordSeq = null;
            this.askFoldedHigh = null;
            if (this.pendingReplay !== null) {
              if (ours) {
                pushCapped(
                  this.connection,
                  this.key,
                  this.pendingReplay.frames,
                  message.update,
                  this.pendingReplay,
                );
              }
              return;
            }
            this.takeUpdate(message.update);
            return;
          }
          if (this.foldedFrame(seq, seq + span - 1)) return;
        }
        if (this.pendingReplay !== null) {
          if (ours) {
            pushCapped(
              this.connection,
              this.key,
              this.pendingReplay.frames,
              message.update,
              this.pendingReplay,
            );
            if (seq !== null) this.noteFoldedFrame(seq, seq + span - 1);
          }
          return;
        }
        this.takeUpdate(message.update);
        if (seq !== null) this.noteFoldedFrame(seq, seq + span - 1);
        return;
      }
      case 'seat_frames':
        // **A repaired stretch folds through the same path a live frame
        // does.** The server answers a range ask with the frames numbered in
        // it, oldest first, and each is taken as the frame it is - its turn,
        // its row, its own identity - so a gap fills underneath the reader
        // rather than arriving as a second kind of drawing. Marked as a
        // repair, so a row the reader wrote before they were away does not
        // bring them to the foot.
        if (subjectKey({ session: message.slot }) !== this.key) return;
        for (const frame of message.frames) {
          const carried = frame as { seq?: unknown; span?: unknown };
          const frameSeq = typeof carried.seq === 'number' ? carried.seq : null;
          const frameSpan = typeof carried.span === 'number' && carried.span > 0 ? carried.span : 1;
          // **A numbered frame Chat already folded is a forwarded duplicate.**
          // The gate passes below-expecting frames through for the seat
          // store's replay; folding one here again would append a
          // non-idempotent client line twice. A number Chat never folded still
          // folds once below.
          if (frameSeq !== null && this.foldedFrame(frameSeq, frameSeq + frameSpan - 1)) continue;
          // **Below the answered record's coverage a numbered repair frame is
          // already in the snapshot record.** Skip the variants the record
          // rebuilds and the snapshot carries (and unknown ones, which live.ts's
          // store rule skips too); a momentary frame in the same stretch still
          // folds, and so does a CHAT_FROM_FRAME variant - the record rebuilds it
          // for the seat store, but Chat draws it into client-only state no
          // snapshot page restores.
          if (frameSeq !== null && this.recordSeq !== null && frameSeq <= this.recordSeq) {
            const variant = variantOf(frame.update);
            if (variant === null || (RECORD_BACKED.has(variant) && !CHAT_FROM_FRAME.has(variant))) {
              this.noteFoldedFrame(frameSeq, frameSeq + frameSpan - 1);
              continue;
            }
          }
          if (this.pendingReplay !== null) {
            pushCapped(
              this.connection,
              this.key,
              this.pendingReplay.frames,
              frame.update,
              this.pendingReplay,
            );
            if (frameSeq !== null) this.noteFoldedFrame(frameSeq, frameSeq + frameSpan - 1);
            continue;
          }
          // **A repaired row the conversation already carries is not drawn
          // again.** A repair is the one path that applies frames numbered
          // below the record's newest - the live stream skips those as already
          // drawn - and the client asks for a stretch it believes it missed,
          // which a page's own read can have filled first. The row's identity
          // is its id, the same key the fold reconciles a prompt by.
          if (this.carries(frame.update)) {
            if (frameSeq !== null) this.noteFoldedFrame(frameSeq, frameSeq + frameSpan - 1);
            continue;
          }
          this.takeUpdate(frame.update, true);
          if (frameSeq !== null) this.noteFoldedFrame(frameSeq, frameSeq + frameSpan - 1);
        }
        return;
      default:
        return;
    }
  }

  /**
   * A page of whole turns, folded into what is held.
   *
   * A turn the page repeats keeps the OBJECT it was, so a row the reader is
   * looking at is not re-rendered by an answer that says nothing new:
   * `virtua` measures a row by its key, and Svelte redraws a block whose value
   * changed identity, so reusing the object is what keeps a repeated turn
   * from being drawn again.
   */
  /**
   * The record with every placed ride the page's own cut accounts for taken
   * back out, and those frames released from the ridden set.
   *
   * A ride parks a frame in whatever row was there to take it, and the page's
   * own copy of the same frame can sit in a row the merge never reconciles -
   * a notice that opened on an empty seat is not live, and only live rows are
   * matched. Removing the parked copy BEFORE the merge runs is what keeps one
   * frame from drawing twice, and it also keeps the parked copy from tying a
   * live row to a page row that ran before it.
   *
   * Answers the record it was handed when the page carries none of them, so a
   * page that heals nothing leaves every row the object it was.
   */
  private healedOf(held: Conversation, fromPage: Frames): Conversation {
    if (this.ridden.size === 0) return held;
    const carried = new Set([...this.ridden].filter((message) => fromPage.carries(message)));
    if (carried.size === 0) return held;
    const turns = held.turns.map((turn) => {
      const kept = turn.messages.filter((message) => !carried.has(message));
      return kept.length === turn.messages.length ? turn : { ...turn, messages: kept };
    });
    for (const message of carried) this.ridden.delete(message);
    return { ...held, turns };
  }

  /**
   * Close the history walk, writing why it stopped.
   *
   * **This line is what a storm is read from**: the target names the turn the
   * walk could not reach, the step count says how far it went, and `stopped`
   * separates a target no page carries (`limit`) from a history that ended.
   */
  private stopWalk(
    target: string,
    why: 'reached' | 'end' | 'limit' | 'cut' | 'replaced' | 'lost' | 'retarget' | 'hidden',
  ): void {
    // **A spent budget stays spent against this target.** The same newest
    // landing can recompute it on the next cut pay; the mark is what keeps
    // that from buying another budget.
    if (why === 'limit') this.walkSpent.add(target);
    noteChatMove(this.slot, { what: 'walk', target, step: this.walkPages, stopped: why });
    this.walkTo = null;
    this.walkBelow = null;
    this.walkPages = 0;
    this.walkCutPaid = false;
  }

  /**
   * Fold a page of whole turns into what is held.
   *
   * `asked` says whether this landing may steer the walk. The answer to an
   * ask this conversation made may, and so may the seat's own record - a
   * subscribe's snapshot or pushed record, the store's seed - whose page is
   * the seat's answer even with no ask in flight. A `more` answer with no ask
   * in flight and no ledger token is an untracked page (see `case 'page'`)
   * and may not: its direction is a guess, and the walk is the one thing that
   * guess must not steer. Every caller passes this explicitly, so a new
   * landing kind has to say which it is.
   *
   * `answer` says what kind of landing this is. `'page'` is a `more` answer;
   * `'snapshot'` is a subscribe, pushed or newer-record page; `'seed'` is
   * the store's record at start; and `'settled'` is the turn-end
   * `settled_turns` delta, which is folded by its own settle-only path
   * (`settlePage`) and not here.
   *
   * `named` says the landing carried a usable newest-page handle: a snapshot
   * from an older server names no `conversation.cursor` field at all, and a
   * rows-but-no-handle record leaves a deferred ask owed until a real page
   * lands.
   *
   * `crossing` marks a SUPERSEDED CROSSING: a late answer to an ask this
   * conversation stopped waiting for (a superseded tombstone's answer; an
   * untracked page with no ledger token is not a crossing and takes the
   * `crossing` false path). It still folds its rows in `direction` (and
   * `crossingBefore` for the block handle an older page names) as an unasked
   * landing, but it must not clear or steer the ask in flight now - no token
   * is forgotten, `inFlight`, `inFlightToken` and `askedBefore` stay, no
   * `askedFor` is set, and it neither pays nor starts a deferred ask, an
   * evicted return or a walk. It also leaves the newest-landing lifecycle
   * state alone - the page floors, seed floor, empty-page beat, refusal, page
   * count and deferred asks.
   *
   * A crossing landing's cursor and prepend count follow its matched side:
   * - older: `crossingBefore` must equal `held.cursor` (null matches null);
   *   a matched older crossing counts one prepend and takes the page's
   *   cursor (unless it is empty, which keeps `held.cursor` like any failed
   *   read);
   * - newest: the normal newest cursor rule - a page that does not reach the
   *   held rows takes its own cursor, one that reaches them keeps
   *   `held.cursor` (falling back to its own when that is null), and an empty
   *   page keeps `held.cursor` - and it counts no prepend.
   * A crossing whose cursor (older) or stamps (newest) do not validate is
   * placed into position by origin, stamp and key and leaves the held cursor
   * and prepend count alone.
   *
   * `settles` marks a landing that settles a `more` ask the COLUMN issued - a
   * live answer or its own superseded tombstone's crossing - so the settlement
   * count advances once even when the landing leaves `prepends` where it was.
   */
  private takePage(
    rows: unknown,
    cursor: string | null,
    direction: 'newest' | 'older',
    asked: boolean,
    answer: 'page' | 'snapshot' | 'seed' | 'settled' = 'page',
    named = true,
    crossing = false,
    crossingBefore: string | null = null,
    settles = false,
  ): boolean {
    if (answer === 'settled') return this.settlePage(rows);
    if (!crossing) {
      // A newest snapshot page is the newest-page read an evicted return owed.
      if (answer === 'snapshot') this.evictedReturn = false;
      // Supersede an in-flight ask with its direction and cursor so its late
      // answer folds as an unasked crossing landing; a page answer already
      // retired its token in `retireFor`, so `forgetAsk` is then a no-op
      // (`ask-ledger.ts`).
      if (this.inFlightToken !== null) {
        const token = this.inFlightToken;
        if (this.inFlight !== null) {
          forgetAsk(this.connection, this.key, token, {
            direction: this.inFlight,
            before: this.askedBefore,
          });
        }
      }
      this.inFlight = null;
      this.inFlightToken = null;
    }
    // A landed page is the refusal's ask answered, and the page's cursor is
    // what the walk uses.
    const askedBefore = crossing ? crossingBefore : this.askedBefore;
    // A landing answers the adopted-floor read when it is the older page
    // asked for the floor cursor the held window adopted, whether it is the
    // live answer or a superseded ask's late crossing answer.
    const adoptedFloorLanding =
      direction === 'older' &&
      this.adoptedFloorCursor !== null &&
      this.held.cursor === this.adoptedFloorCursor &&
      askedBefore === this.adoptedFloorCursor;
    if (!crossing) {
      this.askedBefore = null;
    }
    const pageRows = pageTurns(rows);
    // **A newest landing answers the newest-page debt when it carries a
    // usable handle.** A real page's rows answer it whatever its cursor; a
    // snapshot names no handle when the server is older, so its rows load the
    // conversation while the debt stays owed for the return's own ask. A
    // crossing landing answers no ask this conversation is waiting on.
    if (
      !crossing &&
      direction === 'newest' &&
      pageRows.length > 0 &&
      (answer === 'page' || named)
    ) {
      this.deferredAsk = false;
    }
    // **No rows and no cursor is a read that failed, not an end.** The seat's
    // below-floor read answers exactly this way when it cannot resolve an
    // anchor the window names; the merge below keeps the walk's cursor for it,
    // and this is the beat the retry is paced and widened by. A page of rows
    // that carry nothing to draw is the OTHER shape - the transcript answered
    // it, so its own cursor is taken, and a null one ends the walk as always.
    // **A zero-turn window above a floor is the exception**: `floorEnd` below
    // clears its cursor on this landing instead of keeping it, ending the
    // floor. **A subscribe snapshot is not a `more` answer**: an empty record
    // loads the seat without spending an empty-page beat or arming the retry.
    // A crossing landing is no `more` answer either, so it stamps no beat.
    const emptied = answer === 'page' && pageRows.length === 0 && cursor === null;
    // **A zero-turn window above a floor ends when its below-floor read is
    // empty (no rows) and answers no cursor or repeats the cursor it asked
    // with.** A repeated-cursor page that carries rows does not end the floor,
    // even when every row is held back and the window still draws nothing: the
    // transcript answered, so the floor cursor stays askable. The empty
    // transcript holds no rows to show for this seat, the landings name no
    // further cursor to try, and the window holds no rows to keep reachable,
    // so keeping the floor cursor would leave the column in its read wait,
    // with the composer blocked, for good. A window with rows keeps the
    // failed-read and repeated-cursor rules below unchanged.
    const stopped =
      !crossing &&
      answer === 'page' &&
      pageRows.length === 0 &&
      cursor !== null &&
      cursor === askedBefore &&
      this.held.turns.length === 0 &&
      this.held.cursor !== null;
    const floorEnd =
      !crossing &&
      this.held.turns.length === 0 &&
      this.held.cursor !== null &&
      (emptied || stopped);
    if (!crossing) {
      if (emptied && !floorEnd) this.emptyBeats += 1;
      else this.emptyBeats = 0;
      this.emptyAt = emptied && !floorEnd ? Date.now() : 0;
    }
    const reask =
      !crossing && emptied && !floorEnd
        ? Date.now() + Math.min(EMPTY_RETRY_MS * 2 ** (this.emptyBeats - 1), EMPTY_RETRY_MAX_MS)
        : null;
    // The page's frames, indexed once for everything below that asks what the
    // page carries: the heal, the ride, and the walk's own check.
    const fromPage = new Frames(pageRows.flatMap((row) => messagesOf(row)));
    /**
     * What this landing found, read after the fold for the walk's own step.
     *
     * A holder rather than two `let`s: the fold writes them from its closure,
     * and TypeScript does not widen a captured `let` after the call - the
     * reads below would be narrowed to `never`.
     */
    const walk: {
      key: string | null;
      below: Set<string> | null;
      reached: Set<string> | null;
      fill: boolean;
    } = {
      key: null,
      below: null,
      reached: null,
      fill: false,
    };
    const floorBefore = floorWaiting(this.held);
    // **An empty newest tail over uncursed rows adopts its floor cursor as a
    // plain below-floor older read.** Those rows carry no handle of their own.
    // While the seat is shown the landing adopts the floor cursor and sends
    // that below-floor read at once, with no gap-walk target and no automatic
    // chain; a hidden landing sends nothing and leaves the read owed until
    // `showing()`, the reconnect's missed read or a settling landing while
    // shown walks it. The page that answers it can repeat held rows,
    // carry rows older than some or all held rows (which land above them), or
    // carry stamped rows newer than the held rows (which land after them); a
    // clockless page row lands before the unstamped held rows it cannot be
    // ordered against. Its landing places its rows into the held order.
    const adoptedFloor =
      !crossing &&
      this.held.loaded &&
      direction === 'newest' &&
      pageRows.length === 0 &&
      this.held.turns.length > 0 &&
      this.held.cursor === null &&
      cursor !== null;
    this.fold((held) => {
      const first = !held.loaded;
      const healed = this.healedOf(held, fromPage);
      // **One prompt carries one id on both paths** (#3073). A prompt pressed
      // into a running turn comes back from the read under the CLI's own id;
      // the server puts the delivery id back on that row before it serves the
      // page (`transcript::rekey_delivered`), so the page row and the live
      // display row share an id and the id-keyed reconcile below is the whole
      // merge. Nothing here matches a page row to a held row by its words.
      const known = new Map(healed.turns.map((turn) => [turn.key, turn]));
      // A turn a page has settled is also known by the page's own name for it,
      // which is what the next page repeats it under.
      for (const turn of healed.turns) {
        for (const alias of turn.also ?? []) known.set(alias, turn);
      }
      const taken = new Set(known.keys());
      const named: Turn[] = [];
      /** Each row's messages after the reconciliation, which hold the page's own. */
      const copies: unknown[][] = [];
      /**
       * The held turn a row the loop matched by NAME already answers for, one
       * entry per `named` row.
       *
       * An array rather than a map of indices: the quiet splice below drops
       * rows the pile pulled, and an index kept across it names the row that
       * moved into that place rather than the one that was there.
       */
      const namedTurn: Array<Turn | null> = [];
      for (const row of pageRows) {
        // What the turn is held under: the fold's own name where it gave one,
        // and the name this conversation gave it where it did not. Reading
        // only the fold's name makes every unnamed turn a stranger on the way
        // back in, so the page draws it twice - once where it already was and
        // once where the page put it.
        const name = row.key ?? nameOf(row.messages);
        const repeated = known.get(name);
        if (repeated !== undefined) {
          // A repeated row is handed back as the object already held, and the
          // page's copy of it can be the NEWER of the two - a read taken after
          // frames the held row was built before. So the two are reconciled by
          // what each is missing, and the held object is kept only where the
          // page says nothing new: a row the reader is looking at is not drawn
          // again by an answer that says nothing.
          const held = new Frames(repeated.messages);
          const page = new Frames(row.messages);
          const missed = repeated.messages.filter((message) => !page.carries(message));
          const adds = row.messages.filter((message) => !held.carries(message));
          // **The same pairing as every other landing.** A repeated page can
          // carry a run's copy the held row has already adopted live, and the
          // ids never meet: without the pairing the run draws twice on an
          // ordinary reconnect or refresh.
          const messages = outsidePage(
            pairHookRuns(
              adds.length === 0
                ? repeated.messages
                : missed.length === 0
                  ? row.messages
                  : interleave(row.messages, repeated.messages),
            ),
            page,
            fromPage,
          );
          // **A settled delta has its own settle-only path** (`settlePage`),
          // which marks every row it carries settled even without a result
          // frame on the wire; a page landing keeps the held row's flags.
          const settled: Turn =
            messages === repeated.messages ? repeated : { ...repeated, messages };
          named.push(settled);
          copies.push(settled.messages);
          namedTurn.push(repeated);
          continue;
        }
        // **A page row is a turn of its own.** The scanner serves a queued
        // prompt at the CLI's start - after the turn it was typed into, or
        // absorbed into it - which is where the live path draws it, so no row
        // here belongs to the turn above.
        const key = nameIn(row, taken);
        taken.add(key);
        const fresh: Turn = { key, messages: messagesOf(row), live: false };
        known.set(key, fresh);
        named.push(fresh);
        copies.push(fresh.messages);
        namedTurn.push(null);
      }
      // **A page can carry the row the pile is already drawing.** The
      // transport keeps the forged turn it was sent, so a read taken while the
      // prompt still waits hands the words back as conversation - and a reader
      // attaching mid-queue would meet the card and the row at once. The
      // page's copies are quieted the same way the live frame is: a message
      // under a queued id is pulled back into the hold. **The splice fires on
      // ANY pull, not only on a row that emptied**: the ordinary shape is a
      // turn opening at the forged row with the running frames joined to it,
      // so the row survives the pull - and a copy kept while its words went
      // into the hold would draw beside the card AND drain a second time.
      const quiet: unknown[][] = [];
      const quietNamed: Turn[] = [];
      const quietNamedTurn: Array<Turn | null> = [];
      let pulled = false;
      // Rows by `named`, which `copies` and `namedTurn` are pushed in lockstep
      // with: one guard keeps all three spliced to the same length.
      for (let at = 0; at < named.length; at += 1) {
        const row = named[at];
        if (row === undefined) continue;
        const copy = copies[at] ?? [];
        const kept = copy.filter((message) => !this.heldBack(message));
        if (kept.length !== copy.length) pulled = true;
        if (kept.length === 0) continue;
        quietNamed.push({ ...row, messages: kept });
        quiet.push(kept);
        quietNamedTurn.push(namedTurn[at] ?? null);
      }
      if (pulled) {
        named.splice(0, named.length, ...quietNamed);
        copies.splice(0, copies.length, ...quiet);
        namedTurn.splice(0, namedTurn.length, ...quietNamedTurn);
      }
      // A row the page settled: a turn the server has an END for, which is a
      // `result` frame where the wire carries one and any row but the last
      // otherwise - the last row is the transcript's own tail, and that is the
      // one turn a page can have been read while it was still being written.
      const settledRow = (index: number): boolean =>
        copies[index]?.some(
          (message) => (message as { type?: unknown } | null)?.type === 'result',
        ) === true || index !== named.length - 1;
      // A live turn and a page row are the same exchange when they share a
      // frame: frames belong to one turn, so a shared id is that turn.
      //
      // **A row with no id at all reconciles on its prose**, which is the only
      // thing its two copies agree on - a delivery row is forged rather than
      // read off the wire, and an id invented for it would read as a match
      // where there is none. That path is taken only for the row a page can
      // have been read while it was still being written: the LAST row, with no
      // result frame. A settled row is an exchange that is over, so it cannot
      // be the turn still arriving - and matching it replaces the live row
      // with an older one that merely says the same words, which drops the row
      // the reader just received.
      const shares = (held: Frames, turn: Turn, unsettled: boolean): boolean => {
        // **The no-id arms are for the turn a frame with no id OPENED**, and
        // for nothing else. A turn an id-bearing frame opened is reconciled by
        // ids, and a prose match hands it a row that is not its own: a repeat
        // takes the exchange's row and gives it the repeat's opening frame,
        // which in the shorter shape leaves the exchange with no row at all.
        const prose = unsettled && uuidOf(turn.messages[0]) === null;
        // A frame the ride PLACED is already gone from these rows when the
        // page carries its own copy: `healedOf` took it back out before this
        // match runs, which is what keeps the parked copy from tying a live
        // row to a page row that ran before it.
        return turn.messages.some((message) => held.carries(message, prose));
      };
      /**
       * Where a held turn's copy landed in `drawn`, by the turn.
       *
       * **A page can cut one exchange into two rows**: a prompt that arrived
       * mid-turn opens a row of its own on the read path, and the question's
       * assistant frames ride it while the prompt that opened the exchange
       * stays above. One exchange is one row here, so the first row places it
       * and every later one joins it rather than drawing it twice (#2458).
       */
      const placed = new Map<Turn, number>();
      /**
       * Each placed exchange's row BEFORE the frames a later page row carries
       * are taken out of it.
       *
       * **The anchor a frame keeps when it comes back in its own row** (#3073):
       * a carried frame is lifted out of this row and re-joined from the later
       * row, and where it sat here is the only thing that says it may not jump
       * a frame the page cannot place - a folded counter run, say.
       */
      const beforeOutside = new Map<Turn, unknown[]>();
      const drawn: Turn[] = [];
      /**
       * The page's own flattened messages, up to and including each row, by
       * the row's own message array.
       *
       * **What says where a frame sits across a page-row boundary** (#3073): a
       * delivery the read cut into a later row belongs after the frames the
       * rows before it end on, and a row-local order cannot see that. **Keyed
       * by the array, not by an index**: the pile's splice drops rows from
       * `named`, so an index kept beside the loop names a row that moved. A
       * repeated row carries the held array instead, which misses here on
       * purpose - its own order is the held one.
       */
      const pageThrough = new Map<unknown[], unknown[]>();
      {
        let through: unknown[] = [];
        for (const row of pageRows) {
          through = [...through, ...messagesOf(row)];
          pageThrough.set(messagesOf(row), through);
        }
      }
      for (let index = 0; index < named.length; index += 1) {
        const row = named[index];
        if (row === undefined) continue;
        // The exchange is the row's messages AFTER the reconciliation above,
        // which hold the page's own copy of it: a repeated row is handed back
        // as the held object, whose messages can be the older of the two, so a
        // row taken before that reconciliation reads as not carrying what the
        // page plainly carries.
        const copy = copies[index] ?? [];
        // This row's frames, indexed once for both asks below: the match,
        // which runs per turn held, and the growth, which runs once.
        const carried = new Frames(copy);
        // **A turn and a page row are one exchange when they share a frame**,
        // whatever the row is called: frames belong to one turn, and a page
        // that could not name a row - a turn still being written - names it by
        // its own clock on a later read. Matching by name alone drew that
        // exchange a second time, with the answer on the older copy.
        const byName = namedTurn[index] ?? undefined;
        // **A front-cut row has neither the held turn's name nor a frame it
        // shares.** The window's front cut inside the running turn, so the
        // page's row opens on a counter, carries no prompt and no result, and
        // `nameOf` calls it after that counter - while the held turn is named
        // for its prompt. The counters' ranges are then the only identity the
        // two copies share, and **only an overlap is one**: the page's first
        // counter has to fall INSIDE the held run, or a page cut after all the
        // held content would swallow a gap the walk exists to fetch. Only the
        // newest held turn can be the suffix, and a frame shared with any turn
        // is a stronger match than a range, so this is a last resort.
        const continues = (turn: Turn): boolean => {
          const first = copy[0] === undefined ? null : counterStampMs(copy[0]);
          if (first === null) return false;
          const last = turn.messages[turn.messages.length - 1];
          if (last === undefined) return false;
          const held = foldedRunMs(last);
          return held !== null && held.from <= first && first <= held.through;
        };
        const newest = healed.turns[healed.turns.length - 1];
        const continued = newest !== undefined && continues(newest) ? newest : undefined;
        // **The newest match is the one being referred to.** `turns` is held
        // oldest first, and two deliveries can say the same words with both
        // turns still live - so the oldest-first walk handed a repeat's row
        // the exchange it repeats, with the answer that exchange already had
        // (#1443). A page is the conversation as the CLI has it now, so
        // where two candidates are indistinguishable by content, the later
        // one is the copy the row is talking about.
        const match =
          byName ??
          healed.turns.findLast((turn) => turn.live && shares(carried, turn, !settledRow(index))) ??
          healed.turns.findLast((turn) => shares(carried, turn, false)) ??
          continued;
        if (match === undefined) {
          drawn.push(row);
          continue;
        }
        const placedAt = placed.get(match);
        if (placedAt !== undefined) {
          // The same exchange cut again: its frames join the row already
          // drawn rather than opening a second one - placed by the exchange's
          // own order, so nothing drawn moves (see `rejoin`).
          const target = drawn[placedAt];
          if (target === undefined) continue;
          const messages = pairHookRuns(
            rejoin(
              target.messages,
              copy,
              pageThrough.get(copy) ?? match.messages,
              beforeOutside.get(match),
            ),
          );
          const also = target.also ?? [];
          const later = also.includes(row.key) ? also : [...also, row.key];
          drawn[placedAt] =
            messages === target.messages && later === also
              ? target
              : {
                  ...target,
                  ...(messages === target.messages ? {} : { messages }),
                  ...(later === also ? {} : { also: later }),
                };
          continue;
        }
        if (byName !== undefined) {
          // Reconciled against this turn above already: the name it matched
          // under is one `known` holds, so the row is ready as it stands.
          placed.set(match, drawn.length);
          drawn.push(row);
          continue;
        }
        // A page row can carry two exchanges; split it so the earlier turn
        // keeps its place.
        const borrowed = carriedBefore(copy, healed.turns, match, placed);
        const pieces = borrowed.length === 0 ? [] : splitCarried(copy, [...borrowed, match]);
        const own = pieces.find((piece) => piece.turn === match)?.messages ?? copy;
        const ownFrames = borrowed.length === 0 ? carried : new Frames(own);
        for (const piece of pieces) {
          if (piece.turn === match) continue;
          const segment = new Frames(piece.messages);
          drawn.push({
            ...piece.turn,
            messages: outsidePage(
              pairHookRuns(interleave(piece.messages, piece.turn.messages)),
              segment,
              fromPage,
            ),
          });
        }
        placed.set(match, drawn.length);
        // **The row keeps the name it already had.** A page that settles a
        // turn the frames built is an account of the SAME exchange, and a list
        // keys its rows by that name - so handing it the page's own unmounts
        // the row and draws a fresh one, which closes every disclosure the
        // reader had open and reopens every one they had closed. The page's own
        // name is kept beside: the next page repeats the turn under it, and a
        // turn that cannot be found by the name the page uses is drawn again
        // beside the row already held.
        const later = match.also ?? [];
        const also = later.includes(row.key) ? later : [...later, row.key];
        const merged = interleave(own, match.messages);
        beforeOutside.set(match, merged);
        if (!match.live) {
          // A held turn this page renews under a name it did not have when the
          // first read cut it - a name it did have would have been found
          // through `known` - and the page is the fuller account: the frames
          // it lacks arrived after its read.
          drawn.push({
            ...match,
            messages: outsidePage(pairHookRuns(merged), ownFrames, fromPage),
            also,
          });
          continue;
        }
        // A copy read while the turn was still being written carries both the
        // words no frame did (the CLI never echoes a prompt) and the frames
        // the page was read too early to have - so the frames still to come
        // join it rather than opening a second row.
        //
        // **A page's settle is a positional guess, and a parked turn proves it
        // wrong.** A row reads as settled when it is not the page's last or it
        // carries a result - and a turn parked on a question keeps taking
        // frames, so a row cut above one that arrived later reads settled
        // while the frames are still writing it. Dropping what the page does
        // not carry is what lost the question from its own row, and with it
        // the answer (#2458).
        const grown = match.messages.filter((message) => !ownFrames.carries(message));
        drawn.push(
          settledRow(index) && grown.length === 0 && borrowed.length === 0
            ? {
                ...row,
                key: match.key,
                also,
              }
            : {
                key: match.key,
                messages: outsidePage(pairHookRuns(merged), ownFrames, fromPage),
                live: !settledRow(index),
                // **The record's mark survives a landing.** A rebuilt turn
                // that forgot it would draw the bar again for a turn the core
                // has ended, which is what the mark exists to stop.
                ...(match.running === undefined ? {} : { running: match.running }),
                also,
              },
        );
      }
      // Frames that waited for a turn, against this page: one the page already
      // carries is the SAME frame read back, so its copy here is let go; the
      // rest are newer than the page's cut, and they ride its newest row -
      // which is the exchange that was being written when they arrived. An
      // older page takes none of them: they are newer than everything in it.
      if (direction === 'newest' && this.unturned.length > 0) {
        const newest = drawn[drawn.length - 1];
        const riding: unknown[] = [];
        let landed = newest;
        for (const message of this.unturned) {
          if (fromPage.carries(message)) continue;
          // **A run the page already carries its copy of takes that place**,
          // the same pairing an appended frame gets: riding it would draw the
          // run twice, once from each carrier.
          const adopted = landed === undefined ? null : this.adoptInTurn(landed, message);
          if (adopted !== null) {
            landed = adopted.turn;
            continue;
          }
          riding.push(message);
        }
        if (newest === undefined) {
          // Nothing on this page to ride; the next turn that opens takes them.
          this.unturned = riding;
        } else {
          for (const frame of riding) this.ridden.add(frame);
          const merged = landed ?? newest;
          drawn[drawn.length - 1] = {
            ...merged,
            ...(riding.length > 0 ? { messages: [...merged.messages, ...riding] } : {}),
          };
          this.unturned = [];
        }
      }
      // **Every row this page carried names the page above it, and the landing
      // it came from.** `before` is the landing page's own response cursor -
      // the ask that returns the page above this one - for both directions, so
      // a trimmed stretch re-fetches from its first kept row without repeating
      // the page that row came from. `page` makes the block a run a trim can
      // drop whole (#2532 review). A turn already stamped keeps the first page
      // that fetched it: asking for the page that held it re-reads a turn or
      // two already held, which the merge reconciles by key, and never skips
      // the stretch between. The block is re-labelled as this landing's because
      // the rows are placed as one contiguous run.
      const above = cursor;
      const block = (this.landing += 1);
      for (let at = 0; at < drawn.length; at += 1) {
        const row = drawn[at];
        if (row === undefined) continue;
        // A row already stamped keeps its object: the list keys rows by it and
        // the fold hands held objects back, so a replacement here would re-draw
        // a row the reader is looking at. The block is a side record for that
        // reason, not a field.
        const placed = row.before === undefined ? { ...row, before: above } : row;
        drawn[at] = placed;
        BLOCK.set(placed, block);
      }
      // The page's own names count as being on the page: a turn it settled is
      // held under the name its row already had, and the copy the page carried
      // is the same turn rather than another row to keep beside it.
      const inPage = new Set(drawn.flatMap((turn) => [turn.key, ...(turn.also ?? [])]));
      // **A newest page that shares no frame with what was held is a
      // different reach of the conversation**, matched by the merge's own
      // frame carries - a repeated row, a live row's copy, a row the fold cut
      // at a mid-turn prompt. The turns in between are in no page, and
      // `older()` walks from the OLDEST held - so keeping the stale tail
      // above the new page stranded them mid-column for good (rule 25's
      // rows). The page's own cursor is the walk-back, so the held turns go
      // with this merge and a reader scrolling up loads the history again
      // from the transcript.
      const reachesHeld =
        direction === 'older' ||
        healed.turns.some((turn) => turn.messages.some((message) => fromPage.carries(message)));
      // A row being written is not the page's to drop either way: `live` is a
      // turn the frames built, `running` is the newest row of a seat the core
      // says has a turn in flight, and a `held` row is the pile's own send
      // waiting for its drain. **A held row has no frames for a page to match
      // it by**, so `rest` would place it ABOVE a newest page - the reader's
      // own send drifting to the oldest end of the window, where a trim can
      // drop it.
      const inPlay = (turn: Turn): boolean =>
        turn.live || turn.running === true || turn.held === true;
      const rest = healed.turns.filter((turn) => !inPlay(turn) && !inPage.has(turn.key));
      // **A newest page that does not reach the held state starts the walk.**
      // The held tail is never dropped for it (the maintainer, 2026-10-09): the compare
      // names the newest held turn no page has covered yet, the pages between
      // come from the transcript - `older()` walks from the page's own cursor
      // - and the tail keeps drawing throughout rather than waiting on a
      // scroll. The stops are a page reaching that turn, the history's end or
      // a repeated cursor, the step budget, a second standing cut, a
      // retarget, and every clear (a swap, a lost ask) - see `walkTo`.
      //
      // **Only a turn a page can carry is a target.** A `forge_notice` line
      // is written here and nowhere else - no read restores it - so a tail of
      // nothing but notices has nothing to walk for, and targeting one would
      // fetch the whole history one page per landing for a turn no page will
      // ever carry. **The same hole swallowed forge's own prompts**: a nudge
      // delivered into a running turn is a `queued_command` attachment in the
      // transcript, not a row, so a held tail keyed by its id is no target
      // either - the 2026-12-06 storm walked the whole history for one. The
      // walk's own reach is the turns a file writes rows for (`carriable`).
      // **An unasked page does not compute a walk.** Its direction is the
      // default, not an answer, and a newest reading of an untracked page is
      // exactly what re-armed the walk mid-storm on 2026-12-06.
      //
      // **And a seat nobody is drawing walks nothing** (row 193d9eac): its
      // landing cannot show the rows a page brings, and on a trimmed seat the
      // walk pays the cut with the whole newest page - ~1 MB re-encoded on
      // the server and parsed here, three times in 35 s on the measured seat.
      // The column's own fill and retry pay when the seat is shown.
      // **An empty page carries no anchor to walk to, so no gap walk is armed
      // for it**: the newest-page handling or the floor read owns that result.
      // Uncursed rows are handled by the adopted-floor older read (the
      // post-fold `older()` call below), not the gap walk.
      if (asked && direction === 'newest' && !reachesHeld && this.shown && pageRows.length > 0) {
        // **A target that spent its budget is not walked again.** Only the
        // newest carriable turn bounds the gap; if that one is spent, stepping
        // to an older one would fetch past the bound, so the walk stays off.
        // The marks go when their turn leaves the held set.
        for (const spent of this.walkSpent) {
          if (!rest.some((turn) => turn.key === spent)) this.walkSpent.delete(spent);
        }
        const targets = rest.filter((turn) => turn.messages.some(carriable));
        const newestTarget = targets[targets.length - 1] ?? null;
        // **The block is the target's, not the seat's.** A newer gap above the
        // spent stretch is a walk of its own; only the spent turn itself is
        // off, so one give-up does not silence every later walk on the seat.
        walk.key =
          newestTarget !== null && !this.walkSpent.has(newestTarget.key) ? newestTarget.key : null;
        walk.below = walk.key === null ? null : new Set(rest.map((turn) => turn.key));
      }
      // The fresh fill: a FIRST landing that brought nothing but one running
      // turn has history above it that no reader can reach without a scroll.
      // **`drawn` counts rows, so a page whose split rows joined reads as
      // one** and may ask for a page it did not strictly need - a read rather
      // than a wrong row, and the guard is what keeps the history reachable.
      // **An empty snapshot is not walked by this fill**: a floor-waiting
      // landing sends the below-floor read, and any other empty snapshot is
      // authoritative and asks nothing.
      walk.fill =
        !crossing &&
        direction === 'newest' &&
        first &&
        drawn.length <= 1 &&
        cursor !== null &&
        !(answer === 'snapshot' && pageRows.length === 0);
      walk.reached = inPage;
      // A turn being written that no row of this page accounts for is kept - a
      // page of OLDER turns, or one serialized before those frames landed -
      // because dropping it leaves the reader's own words nowhere, with nothing
      // asking for them again.
      //
      // **A row the page DID account for goes with it, by key**, which is what
      // the page's own names cover: a row the core says is running but the
      // frames did not build would otherwise be drawn beside its own repeat,
      // under one key - which a keyed list throws on.
      //
      // **And a page can account for a live turn under a row that is not its
      // own.** The fold opens no turn at an envelope row the CLI pressed into
      // a running turn - it wrote the prompt into the turn it was writing -
      // while a frame that lands just after that turn's result builds one
      // here. The page's row for the turn above carries the same message under
      // the prompt's id and neither name finds the other, so the delivery drew
      // twice: once in the turn carrying it and once below that turn's report
      // (#2390). The frames the read came too early for join that row.
      //
      // By the prompt's id, never by words: a delivery repeating earlier words
      // is still the reader's new row.
      // **`drawn`, not `copies`**: a copy that joined an earlier row has no
      // row of its own here, and an index read off the page's copies would
      // grow a later turn with a frame the row above already carries.
      const rowOf = new Map<string, number>();
      drawn.forEach((row, index) => {
        for (const message of row.messages) {
          const id = uuidOf(message);
          if (id !== null && !rowOf.has(id)) rowOf.set(id, index);
        }
      });
      /** Take `turn` into the page row carrying its opening, if any row does. */
      const absorbed = (turn: Turn): boolean => {
        const opening = turn.messages[0];
        const id = opening === undefined ? null : uuidOf(opening);
        if (id === null) return false;
        const index = rowOf.get(id);
        if (index === undefined) return false;
        const row = drawn[index];
        if (row === undefined) return false;
        const carried = new Frames(row.messages);
        const grown = turn.messages.filter((message) => !carried.carries(message));
        if (grown.length > 0) drawn[index] = { ...row, messages: [...row.messages, ...grown] };
        return true;
      };
      // **A newest page that runs past a turn the frames built settles it**
      // (#2503). The page is the conversation as the CLI has it now, so a turn
      // whose last row is older than the page's is one a newer turn follows -
      // a resume's page is exactly that, and no result frame settles it. It
      // lands above the page's rows and stops being written; a page genuinely
      // older than the live turn (a read serialized before its frames) does not.
      const pageNewest =
        direction === 'newest' ? newestStampMs(pageRows.flatMap((row) => messagesOf(row))) : null;
      const pageOldest =
        direction === 'older' ? oldestStampMs(pageRows.flatMap((row) => messagesOf(row))) : null;
      const heldNewest =
        crossing && direction === 'newest'
          ? newestStampMs(held.turns.flatMap((turn) => turn.messages))
          : null;
      const aheadFloor = direction === 'older' ? pageOldest : null;
      const loose: Turn[] = [];
      const overtaken: Turn[] = [];
      const ahead: Turn[] = [];
      const settledAhead: Turn[] = [];
      /**
       * The in-play turns a newest page cannot place, kept in held order.
       *
       * **A page that stamps nothing has no `overtaken` routing.** Its rows
       * cannot say what they ran past, and `loose` draws after every held row
       * - which put an in-play turn below rows held after it (#2643). With no
       * page rows to draw between them, the held order is the only order such
       * a landing leaves standing, so the seam keeps it.
       *
       * **Only the empty page.** A landing with rows is drawn in the page's
       * own order, and putting a held row above it would file the reader's
       * own drained send above rows the page is carrying.
       */
      const unordered = direction === 'newest' && pageNewest === null && drawn.length === 0;
      const restrained: Turn[] = [];
      let leading = aheadFloor !== null;
      for (const turn of healed.turns) {
        const onPage = inPage.has(turn.key);
        if (inPlay(turn)) {
          if (onPage) continue;
          if (absorbed(turn)) continue;
          const end = newestStampMs(turn.messages);
          const opening = aheadFloor !== null ? oldestStampMs(turn.messages) : null;
          if (pageNewest !== null && end !== null && end < pageNewest) {
            overtaken.push({ ...turn, live: false, running: false });
          } else if (leading && aheadFloor !== null && opening !== null && opening < aheadFloor) {
            ahead.push({ ...turn, live: false, running: false });
          } else {
            leading = false;
            if (unordered) {
              restrained.push(turn);
            } else {
              loose.push(turn);
            }
          }
          continue;
        }
        if (onPage) continue;
        if (leading && aheadFloor !== null) {
          const opening = oldestStampMs(turn.messages);
          if (opening !== null && opening < aheadFloor) {
            settledAhead.push(turn);
            ahead.push(turn);
            continue;
          }
        }
        leading = false;
      }
      // **The turns a newest page does not carry keep the order they were
      // held in.** A settled turn and one still in play are not two ranks
      // here: a turn can settle while a later one is still running, and
      // placing every settled turn above every in-play one lifted the later
      // turn over the one it follows (#2639). The seam is one stretch of
      // held order.
      //
      // **An older landing's page is normally older than every held turn,
      // but an evicted-return seed can be older than the pages fetched
      // after it**: its successor's brief is stamped at the swap, so the
      // pages walked are newer than the seed and the brief must draw above
      // them, not sink below them. The opening-based ahead rule lifts such
      // held turns - settled or still in play, settled like `overtaken` -
      // above the arriving page on every older landing, and takes only a
      // leading run of the held turns the page does not carry: an unstamped
      // turn, or one opening at or after the page oldest, ahead of a stamped
      // one keeps the held order and stops the lift for what follows. The
      // adopted-floor landing still places the rest of its page into the
      // held order through `placeCrossing` below.
      const behind = rest.slice(settledAhead.length);
      const keptByKey = new Map(
        [...rest, ...overtaken, ...restrained].map((turn) => [turn.key, turn]),
      );
      const aboveHeld = healed.turns
        .map((turn) => keptByKey.get(turn.key))
        .filter((turn): turn is Turn => turn !== undefined);
      // **A superseded crossing's recorded direction is not trust enough to
      // place it at the far side.** The cursor the ask went out for names the
      // place just above the held window only if `held.cursor` still names
      // it; a newest answer belongs at the end only when both sides carry
      // stamps and the page's newest turn is not older than what is held. A
      // newest crossing with a missing stamp on either side cannot be
      // validated, so it takes the same in-position path and leaves the
      // cursor alone rather than assuming the far side. When they disagree
      // the page goes into position by origin, stamp and key, and it leaves
      // the cursor and prepend count alone.
      const crossingMismatch =
        crossing &&
        (direction === 'older'
          ? askedBefore !== held.cursor
          : pageNewest === null || heldNewest === null || pageNewest < heldNewest);
      const heldForPage =
        direction === 'older'
          ? this.walkTo !== null && this.walkBelow !== null
            ? [
                ...behind.filter((turn) => this.walkBelow?.has(turn.key) === true),
                ...behind.filter((turn) => this.walkBelow?.has(turn.key) !== true),
                ...loose,
              ]
            : [...behind, ...loose]
          : [...aboveHeld, ...loose];
      const turns = crossingMismatch
        ? [...ahead, ...placeCrossing(heldForPage, drawn, healed.turns)]
        : direction === 'older'
          ? adoptedFloorLanding
            ? [
                // **The adopted-floor page places into the held order.** The
                // server answers its below-floor read from the transcript's
                // newest rows, so the page can repeat held rows, carry rows
                // older than some or all held rows (which land above them), or
                // carry stamped rows newer than the held rows (which land
                // after them); a clockless page row lands before the unstamped
                // held rows it cannot be ordered against. An older held turn
                // (ahead) is placed above the page, and an in-play turn
                // already lifted ahead does not stay at the tail.
                ...ahead,
                ...placeCrossing(behind, drawn, healed.turns, true),
                ...loose,
              ]
            : this.walkTo !== null && this.walkBelow !== null
              ? [
                  // **A walk page lands in the middle, not at the front.**
                  // The plain older landing prepends above everything held,
                  // which is true for a scroll (its page is older than all of
                  // it) and false for a walk (its page is newer than the held
                  // tail it walks toward). The tail's keys split the held
                  // turns, and the page lands between them - so the recovered
                  // stretch draws where it happened, not above the history.
                  ...ahead,
                  ...behind.filter((turn) => this.walkBelow?.has(turn.key) === true),
                  ...drawn,
                  ...behind.filter((turn) => this.walkBelow?.has(turn.key) !== true),
                  ...loose,
                ]
              : [...ahead, ...drawn, ...behind, ...loose]
          : [...aboveHeld, ...drawn, ...loose];
      // **A newest page that landed whole pays a standing cut.** It was asked
      // for with no cursor (or arrived in a snapshot), so the page as it
      // stands now is the whole newest window and the cut is over - including
      // an empty one, which must not send the next pull back for it forever.
      // **A cut's landing is a prepend to the column**: it restores rows above
      // the kept top, so the column's outstanding count drains on it like any
      // older page's.
      // **Only an answered landing pays or clears a cut.** An untracked page
      // with no ask is not the page the cut asked for, so a standing cut
      // stays armed for the answer it is owed.
      const paysCut =
        asked && direction === 'newest' && askedBefore === null && this.pageCut !== null;
      // **A failed cut re-fetch keeps the cut.** An empty answer restored
      // nothing; clearing it here would leave the cursor walk to ask the page
      // above and skip the dropped turns for the seat's life. The empty-page
      // beat paces the retry instead.
      if (asked && direction === 'newest' && askedBefore === null && !(paysCut && emptied)) {
        this.pageCut = null;
      }
      if (!crossing && direction === 'newest' && drawn[0] !== undefined) {
        this.pageFloor = drawn[0].key;
        this.pageCursor = cursor;
      }
      if (!crossing && first && turns[0] !== undefined) this.seedFloor = turns[0].key;
      // **A newest landing that brings no page rows is no new anchor on a
      // loaded window that has a handle to protect.** Taking its cursor would
      // overwrite the cursor a floor walk set (or a null ended floor) with the
      // rebuilt tail's own cursor, and the next walk would ask that floor
      // again. A window that holds rows and has no cursor yet has no anchor to
      // protect: the empty tail's floor cursor is its only handle above those
      // rows, so it is adopted and walked.
      const emptyNewest =
        held.loaded &&
        direction === 'newest' &&
        pageRows.length === 0 &&
        (held.cursor !== null || held.turns.length === 0);
      const landed = this.answered({
        ...healed,
        loaded: true,
        turns,
        // **Every landed turn counts**, the newest page's included: a
        // reconnect's newest page carries turns this client missed, and a
        // count that only took the walk's pages left the window blind to them,
        // so repeated reconnects grew past it (#2532 review). The sum is cached
        // per turn, so this is a lookup per held row, not a re-stringify.
        bytes: this.heldBytes(turns),
        // A page that lands is the ask the refusal spoke for, answered - the
        // refusal is about THAT ask rather than about the conversation, and
        // one that outlived its ask leaves every later page undrawable.
        refused: crossing ? held.refused : null,
        // The empty-page beat, on the record so a column that cannot scroll
        // can wait it out and ask again (#2411); a page with rows clears it.
        reaskAt: crossing ? held.reaskAt : reask,
        // A page that answers with the cursor it was asked with is the
        // walk's stop, and the fill's with it; any other landing frees the
        // next read - moved, or empty and keeping the walk's cursor.
        askedFor: asked && cursor !== null && cursor === askedBefore && !floorEnd ? cursor : null,
        pages: crossing ? held.pages : held.pages + 1,
        // The newest page's own handle names a place just above itself, which
        // is no use to a reader who has walked further back: taking it would
        // send the walk to the top of the conversation and fetch every page
        // between a second time. Only a page asked for BY cursor moves the
        // walk, and the first page establishes it.
        //
        // **And an EMPTY page is a failed read, not the history's end.** The
        // seat's below-floor read answers zero rows with a null cursor when it
        // cannot resolve an anchor the window names - measured on the
        // playground orchestrator seat as `transcript_page_unavailable` plus
        // `page_boundary_unresolved` - and a null cursor taken from it ends the
        // walk for the life of the conversation: `older()` refuses forever
        // after, so the reader's next pull is never asked and everything above
        // stays unreachable. The cursor the walk arrived with is kept instead,
        // and `emptyAt` paces the retry; a page that DID carry rows and no
        // cursor is the honest end and still ends the walk.
        // **A cut's landing takes the page's own handle.** The page it asked
        // for can have moved since the cut (new turns pushed its window on),
        // and the held cursor names the place above the OLD page - taking it
        // would start the walk above the cut's oldest rows and skip them.
        // **A held cursor of `null` is no handle at all**, so the answer's
        // own is taken instead: a fresh record can carry rows and no
        // `conversation.cursor` (an older server, a cut page), and keeping
        // the null would leave `older()` refusing forever with the history
        // above unreachable.
        cursor: crossing
          ? crossingMismatch || emptied || emptyNewest
            ? held.cursor
            : direction === 'older' || !held.loaded || !reachesHeld
              ? cursor
              : (held.cursor ?? cursor)
          : floorEnd
            ? null
            : emptied || emptyNewest
              ? held.cursor
              : direction === 'older' || !held.loaded || !reachesHeld || paysCut
                ? cursor
                : (held.cursor ?? cursor),
        prepends: crossing
          ? crossingMismatch
            ? held.prepends
            : held.prepends + (direction === 'older' ? 1 : 0)
          : held.prepends + (direction === 'older' || paysCut ? 1 : 0),
        settledAsks: held.settledAsks + (settles ? 1 : 0),
        // A superseded crossing answer leaves the ask in flight alone; a
        // non-crossing landing is the ask's answer and clears the wait. A
        // refusal's floor-cursor retry counts as an ask the Retry control
        // draws work for.
        newestAskInFlight:
          this.inFlight !== null && (this.inFlight === 'newest' || held.refused !== null),
      });
      // **A landing that moves the window on retires the trim guard.** While
      // the held cursor still names the page the trim dropped, the automatic
      // fill stays stopped (see `automaticOlder`); any other cursor is a
      // different window.
      if (this.trimmedCursor !== null && landed.cursor !== this.trimmedCursor) {
        this.trimmedCursor = null;
      }
      return landed;
    });
    // The below-floor read is the evicted return's catch-up read: once it
    // lands while the window was floor-waiting, the newest-page debt is spent.
    if (!crossing && floorBefore) this.evictedReturn = false;
    this.pruneClientRows(this.held.turns);
    // The restore reads its own older ask's landing outcome rather than
    // comparing cursor values: a reconnect or snapshot page can land with the
    // cursor unchanged without being the restore's answer.
    if (!crossing && answer === 'page' && direction === 'older') {
      const result: 'repeated' | 'failed' | 'progress' = emptied
        ? 'failed'
        : askedBefore !== null && this.held.cursor === askedBefore
          ? 'repeated'
          : 'progress';
      this.lastOlderLanding = { before: askedBefore, result };
    }
    // A reread that waited for this load answers before the walk's own asks:
    // its newest-page read serves the load, and the fills below see the slot
    // held rather than starting a second read. A crossing landing answers no
    // ask this conversation is waiting on, so it fires no reread either.
    if (!crossing) this.fireReread();
    // The walk's own step, after the fold: the held tail is never dropped,
    // and when this landing did not cover the newest held turn the next page
    // down is asked now - one page per landing, so the socket is never
    // flooded. The stops are a page reaching that turn, the history's end or
    // a repeated cursor, the step budget, a second standing cut, a retarget,
    // and every clear (a swap, a lost ask) - see `walkTo`.
    if (walk.key !== null) {
      // **A new target is a new walk, and only a new one resets the budget.**
      // The trim's cut re-fetch lands as a newest page too, and it recomputes
      // the target this walk is already on; resetting there would let every
      // cut pay for a fresh budget, which is the loop the bound exists for.
      // The one-cut allowance is per target for the same reason.
      // **The armed target closes before a different one is adopted**, or its
      // step lines would stand with no closing line.
      if (this.walkTo !== null && this.walkTo !== walk.key) {
        this.stopWalk(this.walkTo, 'retarget');
      }
      if (this.walkTo === null || this.walkTo !== walk.key) {
        this.walkPages = 0;
        this.walkCutPaid = false;
      }
      this.walkTo = walk.key;
      this.walkBelow = walk.below;
    }
    // **A hidden landing steps nothing**, and `leaving()` closes the walk, so
    // this is the belt to that brace: an answer for a walk whose seat went
    // away mid-flight must not ask the next page (row 193d9eac).
    if (asked && this.shown && this.walkTo !== null) {
      const target = this.walkTo;
      if (walk.reached !== null && walk.reached.has(target)) {
        this.stopWalk(target, 'reached');
      } else if (cursor === null || cursor === askedBefore) {
        // **A zero-row page with no cursor is a failed read, not the
        // history's end.** The fold keeps the walk's cursor for it (see
        // `emptied`) and the empty-page beat paces the retry, so the closing
        // line says the walk lost its read rather than naming an end that was
        // never reached.
        this.stopWalk(target, cursor === null && emptied ? 'lost' : 'end');
      } else if (this.walkPages >= WALK_PAGES) {
        // **The target was never carried.** A walk already at its budget is
        // one whose gap is not closing page by page; the stretch it could not
        // reach stays askable by a scroll or the fill, so it gives up rather
        // than fetch the rest of the history.
        this.stopWalk(target, 'limit');
      } else if (this.pageCut !== null) {
        // **A standing cut is paid, not stepped over.** `older()` answers it
        // with the newest page whole; that landing restores the trimmed rows
        // and can arm the cut again, so a walk spending its budget on it would
        // move the head - and the foot - once a step for nothing. One pay per
        // target; a second standing cut ends the walk. **The pay's ask is
        // checked like a step's**: when it does not go out, no landing is
        // coming and the walk closes instead of staying armed.
        if (this.walkCutPaid) {
          this.stopWalk(target, 'cut');
        } else if (this.older()) {
          this.walkCutPaid = true;
        } else {
          this.stopWalk(target, 'lost');
        }
      } else if (this.older()) {
        // **A step is a page the walk actually asked for.** The count and the
        // line are written only once `older()` answers true; an ask the
        // socket refused would otherwise claim a page that is not on its way
        // and spend budget on it.
        this.walkPages += 1;
        noteChatMove(this.slot, { what: 'walk', target, step: this.walkPages });
      } else {
        // Nothing asked, so no landing is coming to re-enter here: the walk
        // closes rather than stay armed over an answer nobody asked for.
        this.stopWalk(target, 'lost');
      }
    }
    // **One pull on a fresh open, not a chain.** A first landing that brought
    // nothing but one running turn asks once for the history above it - enough
    // to show there is something up - and the reader's own walking fills as
    // they move (the maintainer, 2026-10-09: "it should pull at least something so that I
    // know that there is something up. And as I move up, it should start
    // filling up"). The ask guard makes a second call a no-op when the walk
    // above already asked.
    // **An unshown seat pulls nothing** (row 193d9eac): the fill's purpose is
    // the reader's fresh open, and its page is the domino that arms the walk
    // and pays a cut nobody sees. The column fills when the seat is shown.
    // **And a landing that leaves a floor-waiting window sends the
    // below-floor read.** Every landing kind and an already loaded window are
    // covered, not only a fresh page. `askedFor` is the guard: an empty page
    // answer repeating the cursor it was asked with ended the floor in
    // `floorEnd`, while a repeated-cursor page that carries rows does not end
    // the floor (even when every row is held back and leaves zero turns) and
    // can leave a floor-waiting window with `askedFor` on that cursor; a
    // non-page answer can leave `askedFor` there too, and re-asking it here
    // would fetch the same answer.
    const floorWalk =
      !crossing && floorWaiting(this.held) && this.held.askedFor !== this.held.cursor;
    // The adopted floor cursor lives while the held window's cursor equals
    // it, whether the tail landed shown or hidden; it clears when the window's
    // cursor moves or clears, and the below-floor read is owed until one
    // answers it.
    if (adoptedFloor && cursor !== null) {
      this.adoptedFloorCursor = cursor;
      this.adoptedFloorOwed = true;
    } else if (this.adoptedFloorCursor !== null) {
      if (this.held.cursor !== this.adoptedFloorCursor) {
        this.adoptedFloorCursor = null;
        this.adoptedFloorOwed = false;
      } else if (adoptedFloorLanding) {
        this.adoptedFloorOwed = false;
      }
    }
    // **An adopted-floor read still owed after a landing goes out while the
    // seat is shown.** The adopting landing sets the debt; the answering
    // landing clears it in the post-fold block above, as does a cursor that
    // moves or clears. The walk's guards are `!crossing`,
    // `adoptedFloorWalkOwed()`, `askedFor !== cursor` and a shown seat; a
    // hidden landing leaves it for the next `showing()` or the reconnect's
    // missed read.
    const owedFloorWalk =
      !crossing && this.adoptedFloorWalkOwed() && this.held.askedFor !== this.held.cursor;
    // **An empty newest tail over uncursed rows sends its plain below-floor
    // older read here.** Its landing places the page into the held order (see
    // `adoptedFloorCursor`) with no gap-walk target or automatic chain.
    if ((walk.fill || floorWalk || adoptedFloor || owedFloorWalk) && this.shown) {
      this.older();
    }
    this.drainSettled();
    this.applyPendingReplay();
    if (!crossing) this.returnIfWanted();
    // **A seat nobody is drawing settles on every landing.** A seat the reader
    // has left still receives its frames, and a page that lands while it is
    // away must not grow it past the window - nothing else would trim it until
    // the reader came back. The shown-and-following case is the column's,
    // which is what knows whether its whole conversation is on screen.
    if (!this.shown) this.trim();
    if (!crossing) this.evictedReturnRead();
    return true;
  }

  /**
   * The key/alias and turn-to-index lookup over `turns`.
   *
   * Cached on the chat and kept current by `settlePage` for the rows a delta
   * changes, so repeated deltas pay only for the rows they touch; any other
   * path that replaces `held.turns` leaves a different array behind and the
   * next delta rebuilds once.
   */
  private lookupOf(turns: readonly Turn[]): {
    turns: readonly Turn[];
    byName: Map<string, Turn>;
    at: Map<Turn, number>;
  } {
    const cached = this.settleLookup;
    if (cached !== null && cached.turns === turns) return cached;
    const byName = new Map<string, Turn>();
    const at = new Map<Turn, number>();
    turns.forEach((turn, index) => {
      at.set(turn, index);
      byName.set(turn.key, turn);
      for (const alias of turn.also ?? []) byName.set(alias, turn);
    });
    const built = { turns, byName, at };
    this.settleLookup = built;
    return built;
  }

  /**
   * Fold a turn-end `settled_turns` delta into what is held.
   *
   * The delta is the server's folded turns, pushed at turn end (rule 32: one
   * whole read per subscription, then updates and deltas). It is not an
   * answer to any ask, so it leaves `inFlight`, `askedBefore`, `askedFor`,
   * the refusal, the empty-page beat, the cursor, the page count, the
   * floor/cursor handles and the walk untouched, and it folds even after an
   * occupant swap while an old ask is still outstanding (the server guards
   * the occupant; the delta answers no ask).
   *
   * **Only the matched turns are rebuilt.** Locating a held turn by the
   * delta row's key or alias, or by the first frame id it shares, and merging
   * only that turn keeps every unrelated held row the object it was and moves
   * `bytes` by the changed turns' own messages instead of re-summing the
   * window. Every row the delta carries is settled (`live: false`) even when
   * the wire carries no result frame for it; `running` is preserved so the
   * record's own `turn_in_flight` answer decides the mark.
   *
   * Returns whether the delta was accepted; a caller queuing deltas keeps an
   * unaccepted one rather than losing it.
   */
  private settlePage(rows: unknown): boolean {
    if (!this.held.loaded) return false;
    const pageRows = pageTurns(rows);
    if (pageRows.length === 0) return true;
    const fromPage = new Frames(pageRows.flatMap((row) => messagesOf(row)));
    const pageThrough = new Map<unknown[], unknown[]>();
    {
      let through: unknown[] = [];
      for (const row of pageRows) {
        through = [...through, ...messagesOf(row)];
        pageThrough.set(messagesOf(row), through);
      }
    }
    this.fold((held) => {
      const healed = this.healedOf(held, fromPage);
      let bytes = held.bytes;
      if (healed !== held) {
        for (let spot = 0; spot < healed.turns.length; spot += 1) {
          const before = held.turns[spot];
          const after = healed.turns[spot];
          if (before !== undefined && after !== undefined && before !== after) {
            bytes += turnBytes(after) - turnBytes(before);
          }
        }
      }
      const turns = healed.turns;
      const lookup = this.lookupOf(turns);
      const { byName, at: heldAt } = lookup;
      // Copy-on-write: `working` aliases the held list until a row actually
      // changes and only changed rows are replaced, so every unrelated turn
      // keeps its object identity across a delta.
      let working = turns;
      const touched = new Set<number>();
      const editable = (): Turn[] => {
        if (working === turns) working = turns.slice();
        return working;
      };
      const replaceAt = (index: number, next: Turn): void => {
        const prev = working[index];
        if (prev === undefined) {
          editable()[index] = next;
          bytes += turnBytes(next);
          touched.add(index);
          return;
        }
        if (prev === next) return;
        if (prev.messages !== next.messages) bytes += turnBytes(next) - turnBytes(prev);
        editable()[index] = next;
        touched.add(index);
      };
      type Prepared = {
        /** Stable identity for this row's place, shared by later same-key pieces. */
        token: Turn;
        /** The turn this row's name already resolved to, when it had one. */
        named: Turn | undefined;
        row: Turn;
        copy: unknown[];
        through: unknown[];
      };
      const overlay = new Map<string, Turn>();
      const freshNames = new Set<string>();
      const prepared: Prepared[] = [];
      for (const raw of pageRows) {
        const order = messagesOf(raw);
        const through = pageThrough.get(order) ?? [];
        const name = raw.key ?? nameOf(raw.messages);
        const repeated = overlay.get(name) ?? byName.get(name);
        if (repeated !== undefined) {
          const existing = framesFor(repeated);
          const page = new Frames(raw.messages);
          const missed = repeated.messages.filter((message) => !page.carries(message));
          const adds = raw.messages.filter((message) => !existing.carries(message));
          const messages = outsidePage(
            pairHookRuns(
              adds.length === 0
                ? repeated.messages
                : missed.length === 0
                  ? raw.messages
                  : interleave(raw.messages, repeated.messages),
            ),
            page,
            fromPage,
          );
          const settled: Turn =
            messages === repeated.messages && !repeated.live
              ? repeated
              : { ...repeated, messages, live: false };
          const copy = settled.messages.filter((message) => !this.heldBack(message));
          if (copy.length === 0) continue;
          const row =
            copy.length === settled.messages.length ? settled : { ...settled, messages: copy };
          prepared.push({ token: repeated, named: repeated, row, copy: row.messages, through });
        } else {
          const taken = {
            has: (candidate: string): boolean => freshNames.has(candidate) || byName.has(candidate),
          };
          const key = nameIn(raw, taken);
          freshNames.add(key);
          const fresh: Turn = { key, messages: order, live: false };
          const copy = fresh.messages.filter((message) => !this.heldBack(message));
          if (copy.length === 0) continue;
          const row = copy.length === fresh.messages.length ? fresh : { ...fresh, messages: copy };
          overlay.set(key, row);
          prepared.push({ token: row, named: undefined, row, copy: row.messages, through });
        }
      }
      const placed = new Map<Turn, number>();
      const slotToken = new Map<number, Turn>();
      const drawnOrder: number[] = [];
      const beforeOutside = new Map<number, unknown[]>();
      const continues = (copy: unknown[], turn: Turn): boolean => {
        const first = copy[0] === undefined ? null : counterStampMs(copy[0]);
        if (first === null) return false;
        const last = turn.messages[turn.messages.length - 1];
        if (last === undefined) return false;
        const run = foldedRunMs(last);
        return run !== null && run.from <= first && first <= run.through;
      };
      const lastHeld = turns[turns.length - 1];
      const mergeInto = (index: number, copy: unknown[], through: unknown[], row: Turn): void => {
        const target = working[index];
        if (target === undefined) return;
        const messages = pairHookRuns(
          rejoin(target.messages, copy, through, beforeOutside.get(index)),
        );
        const current = target.also ?? [];
        const later = current.includes(row.key) ? current : [...current, row.key];
        const next: Turn =
          messages === target.messages && later === current
            ? target
            : {
                ...target,
                ...(messages === target.messages ? {} : { messages }),
                ...(later === current ? {} : { also: later }),
              };
        replaceAt(index, next);
      };
      for (const item of prepared) {
        const { token, named, row, copy, through } = item;
        if (named !== undefined) {
          // A same-key later piece resolves against where the prepared row
          // itself was placed: an earlier piece may have matched a held live
          // turn under a different key.
          const placedAt = placed.get(named);
          if (placedAt !== undefined) {
            mergeInto(placedAt, copy, through, row);
            placed.set(token, placedAt);
            placed.set(named, placedAt);
            continue;
          }
          const atNamed = heldAt.get(named);
          if (atNamed !== undefined) {
            replaceAt(atNamed, row);
            placed.set(named, atNamed);
            placed.set(token, atNamed);
            slotToken.set(atNamed, named);
            drawnOrder.push(atNamed);
            continue;
          }
          // A named identity never placed (defensive): fall through to the
          // frame scan like an unnamed row.
        }
        const carried = new Frames(copy);
        const rowIds = new Set<string>();
        for (const message of copy) {
          const id = uuidOf(message);
          if (id !== null) rowIds.add(id);
        }
        const foldedRow = copy.some((message) => foldedRunMs(message) !== null);
        const shares = (turn: Turn): boolean =>
          turn.messages.some((message) => carried.carries(message, false));
        const hits = (turn: Turn): boolean => {
          if (rowIds.size === 0) return false;
          const ids = heldIds(turn);
          for (const id of rowIds) if (ids.has(id)) return true;
          return false;
        };
        type Found = { turn: Turn; index: number };
        // Match against the working rows as well as the pre-delta turns: a
        // distinct-key piece with no held match must join the row an earlier
        // piece of this same delta placed.
        const scan = (test: (turn: Turn) => boolean): Found | undefined => {
          for (let spot = working.length - 1; spot >= 0; spot -= 1) {
            const original = spot < turns.length ? turns[spot] : undefined;
            if (original !== undefined && test(original)) return { turn: original, index: spot };
            const current = working[spot];
            if (current !== undefined && current !== original && test(current)) {
              return { turn: current, index: spot };
            }
          }
          return undefined;
        };
        let found = scan((turn) => turn.live && hits(turn) && shares(turn));
        if (found === undefined) found = scan((turn) => hits(turn) && shares(turn));
        if (found === undefined && foldedRow) {
          found = scan((turn) => turn.live && shares(turn));
          if (found === undefined) found = scan((turn) => shares(turn));
        }
        if (found === undefined && lastHeld !== undefined && continues(copy, lastHeld)) {
          found = { turn: lastHeld, index: turns.length - 1 };
        }
        if (found === undefined) {
          const index = working.length;
          replaceAt(index, row);
          placed.set(token, index);
          slotToken.set(index, token);
          drawnOrder.push(index);
          continue;
        }
        const foundToken = slotToken.get(found.index);
        const placedAt =
          placed.get(found.turn) ?? (foundToken !== undefined ? found.index : undefined);
        if (placedAt !== undefined) {
          mergeInto(placedAt, copy, through, row);
          placed.set(token, placedAt);
          if (!slotToken.has(placedAt)) slotToken.set(placedAt, found.turn);
          continue;
        }
        const match = found.turn;
        const atHeld = heldAt.get(match);
        if (atHeld === undefined) continue;
        const borrowed = carriedBefore(copy, turns, match, placed);
        const pieces = borrowed.length === 0 ? [] : splitCarried(copy, [...borrowed, match]);
        const own = pieces.find((piece) => piece.turn === match)?.messages ?? copy;
        const ownFrames = borrowed.length === 0 ? carried : new Frames(own);
        for (const piece of pieces) {
          if (piece.turn === match) continue;
          const segment = new Frames(piece.messages);
          const pieceTurn: Turn = {
            ...piece.turn,
            messages: outsidePage(
              pairHookRuns(interleave(piece.messages, piece.turn.messages)),
              segment,
              fromPage,
            ),
            live: false,
          };
          const pieceAt = heldAt.get(piece.turn);
          if (pieceAt !== undefined) {
            replaceAt(pieceAt, pieceTurn);
            placed.set(piece.turn, pieceAt);
            slotToken.set(pieceAt, piece.turn);
            drawnOrder.push(pieceAt);
          } else {
            const index = working.length;
            replaceAt(index, pieceTurn);
            placed.set(piece.turn, index);
            slotToken.set(index, piece.turn);
            drawnOrder.push(index);
          }
        }
        const later = match.also ?? [];
        const also = later.includes(row.key) ? later : [...later, row.key];
        const merged = interleave(own, match.messages);
        beforeOutside.set(atHeld, merged);
        let next: Turn;
        if (!match.live) {
          next = {
            ...match,
            messages: outsidePage(pairHookRuns(merged), ownFrames, fromPage),
            also,
          };
        } else {
          const grown = match.messages.filter((message) => !ownFrames.carries(message));
          if (grown.length === 0 && borrowed.length === 0) {
            next = {
              ...row,
              key: match.key,
              also,
              live: false,
              ...(match.before === undefined ? {} : { before: match.before }),
              ...(match.held === undefined ? {} : { held: match.held }),
              ...(match.running === undefined ? {} : { running: match.running }),
            };
          } else {
            next = {
              key: match.key,
              messages: outsidePage(pairHookRuns(merged), ownFrames, fromPage),
              live: false,
              ...(match.before === undefined ? {} : { before: match.before }),
              ...(match.held === undefined ? {} : { held: match.held }),
              ...(match.running === undefined ? {} : { running: match.running }),
              also,
            };
          }
        }
        replaceAt(atHeld, next);
        placed.set(match, atHeld);
        placed.set(token, atHeld);
        slotToken.set(atHeld, match);
        drawnOrder.push(atHeld);
      }
      if (this.unturned.length > 0) {
        const lastDrawn = drawnOrder.length > 0 ? drawnOrder[drawnOrder.length - 1] : undefined;
        const newest = lastDrawn === undefined ? undefined : working[lastDrawn];
        const oldUnturnedBytes = this.unturned.reduce(
          (sum: number, message: unknown) => sum + messageBytes(message),
          0,
        );
        const riding: unknown[] = [];
        let landed = newest;
        for (const message of this.unturned) {
          if (fromPage.carries(message)) continue;
          const adopted = landed === undefined ? null : this.adoptInTurn(landed, message);
          if (adopted !== null) {
            landed = adopted.turn;
            if (lastDrawn !== undefined) replaceAt(lastDrawn, landed);
            continue;
          }
          riding.push(message);
        }
        if (newest === undefined) {
          this.unturned = riding;
        } else {
          for (const frame of riding) this.ridden.add(frame);
          const merged = landed ?? newest;
          const withRiding: Turn = {
            ...merged,
            ...(riding.length > 0 ? { messages: [...merged.messages, ...riding] } : {}),
          };
          if (lastDrawn !== undefined) replaceAt(lastDrawn, withRiding);
          this.unturned = [];
        }
        const newUnturnedBytes = this.unturned.reduce(
          (sum: number, message: unknown) => sum + messageBytes(message),
          0,
        );
        bytes += newUnturnedBytes - oldUnturnedBytes;
      }
      const block = (this.landing += 1);
      for (const spot of drawnOrder) {
        const placedTurn = working[spot];
        if (placedTurn !== undefined) BLOCK.set(placedTurn, block);
      }
      // Keep the cached lookup current for the rows this delta changed, so the
      // next delta does not rebuild it over the whole held window.
      if (working !== turns) {
        for (const index of touched) {
          const before = turns[index];
          const after = working[index];
          if (before === after) continue;
          if (before !== undefined) {
            if (heldAt.get(before) === index) heldAt.delete(before);
            for (const name of [before.key, ...(before.also ?? [])]) {
              if (byName.get(name) === before) byName.delete(name);
            }
          }
          if (after !== undefined) {
            heldAt.set(after, index);
            byName.set(after.key, after);
            for (const alias of after.also ?? []) byName.set(alias, after);
          }
        }
      }
      lookup.turns = working;
      return { ...held, turns: working, bytes, loaded: true };
    });
    this.pruneClientRows(this.held.turns);
    if (!this.shown) this.trim();
    return true;
  }

  /**
   * Apply the turn-end deltas that arrived before the first page loaded.
   *
   * Called once an accepted landing has loaded the conversation, in arrival
   * order. A delta `settlePage` does not accept stays queued for the next
   * landing rather than being dropped with the rest of the batch. A swap
   * clears the queue, so a previous occupant's delta never folds into the
   * next conversation.
   */
  private drainSettled(): void {
    if (!this.held.loaded || this.settledPending.length === 0) return;
    const pending = this.settledPending;
    this.settledPending = [];
    const kept: unknown[][] = [];
    for (const turns of pending) {
      if (!this.settlePage(turns)) kept.push(turns);
    }
    if (kept.length > 0) this.settledPending = [...kept, ...this.settledPending];
  }

  /**
   * Start over for the occupant that just arrived.
   *
   * **The occupant may be the same conversation.** A re-spawn that resumes
   * the same claude session id keeps the transcript, and the reader's place
   * with it; only an id that moved is a different conversation. The turns are
   * dropped either way, because a page that answered before the announcement
   * is the OLD occupant's and nothing in a page says which occupant it came
   * from - so what is held is nothing, and the ask goes out after it.
   */
  private replaced(next: unknown): void {
    const nextId = typeof next === 'string' && next !== '' ? next : null;
    const leaving = this.held.sessionId;
    // Adopt the successor before recording the occupant it replaces, so a
    // returning id frees its own ring slot before the new entry can evict
    // the oldest genuinely-left id.
    this.adoptOccupant(nextId);
    if (leaving !== null && leaving !== nextId) this.leaveOccupant(leaving);
    if (leaving !== nextId) {
      this.foldedFrames = [];
      this.recordSeq = null;
      this.askFoldedHigh = null;
    }
    // **A replacement is not proof the conversation changed.** A re-spawn that
    // resumes the same claude session announces one with the SAME id, and the
    // transcript the reader's place belongs to is still its own - so only an
    // id that moved takes the place, and `settle` is what tells the two
    // apart. (The column's entry and its restore compare the ids too, for a
    // place taken before the record named one.)
    places.settle(this.key, nextId);
    const held = this.inFlight !== null || this.owed.size > 0;
    this.inFlight = null;
    this.inFlightToken = null;
    // The old occupant's outstanding asks are abandoned, tombstones included,
    // so their late answers drop instead of folding into the successor
    // (`ask-ledger.ts`).
    abandonAsks(this.connection, this.key);
    // The occupant that left took its answer with it, and nothing about the new
    // one is known until its own record or frames say - the queue it held
    // included.
    this.waiting.clear();
    this.drained.clear();
    this.emptied.clear();
    this.plainDrawn.clear();
    this.turnRunning = false;
    // Frames the last occupant's run left waiting for a turn go with it: they
    // are its conversation, and the new one's rows are not where they belong.
    // The rides it left behind go too - their rows are gone with the swap, and
    // the record is only ever read against rows this conversation holds. The
    // read answers go the same way: they are about calls the new occupant
    // never made.
    this.unturned = [];
    this.ridden.clear();
    this.clientRowRefs = [];
    this.clientRowSet = new Set();
    // A turn-end delta queued for the occupant that left is not the next
    // one's rows: it goes with the rest of the previous conversation.
    this.settledPending = [];
    this.pendingReread = false;
    // A journal replay waiting for a load belongs to the occupant that left.
    this.pendingReplay = null;
    // A walk was walking toward a turn of the conversation that is gone: it
    // closes with a line naming the swap, and the targets it spent its budget
    // on went with the rest of them.
    if (this.walkTo !== null) this.stopWalk(this.walkTo, 'replaced');
    this.walkBelow = null;
    this.walkPages = 0;
    this.walkCutPaid = false;
    this.walkSpent.clear();
    this.askedBefore = null;
    this.adoptedFloorCursor = null;
    this.adoptedFloorOwed = false;
    this.lastOlderAsk = null;
    this.lastOlderLanding = null;
    // A return's want is about a conversation that is gone.
    this.returnWanted = false;
    this.returnWantedFloor = false;
    this.deferredAsk = false;
    // A recovery owed to the occupant that left belongs to it too.
    this.seatRecoveryOwed = false;
    // The swap's own newest-page ask is the evicted return's newest-page read.
    this.evictedReturn = false;
    outputs.clear(this.key);
    // A swap is not a frame's draw: the reset lands now, whatever any paint
    // was waiting for. The fill's mark and landing count go with it - they
    // name the occupant that is gone.
    // The floors named rows of the conversation that is going.
    this.pageFloor = null;
    this.pageCursor = null;
    this.pageCut = null;
    this.trimmedCursor = null;
    this.seedFloor = null;
    // **A swap opens a new chat.** The successor's transcript is its own, so
    // nothing the previous occupant drew is carried across. The settlement and
    // forgotten-ask counts survive the reset unchanged, so the reset reports
    // no settlement by itself.
    const settledAsks = this.held.settledAsks;
    const dropped = this.held.dropped;
    this.held = { ...NOTHING, settledAsks, dropped };
    // The lookup indexed the turns that just left; drop it with them so its
    // maps and turns are not held until the next delta rebuilds it.
    this.settleLookup = null;
    this.flush();
    // **The swap forgets every ask the outgoing occupant still owed.** The
    // reset above reports no settlement by itself, so `forgot` is what drains
    // the column's count: it bumps `dropped` to reset the whole debt and
    // advances `settledAsks` once when a column ask was still held.
    if (held) this.forgot();
    // **And the empty-page beat goes with it.** The backoff belonged to the
    // walk over the occupant that left, and the new one decides its own pacing
    // from its own first page. Defensive rather than load-bearing today: every
    // landing re-stamps `emptyAt`, and `older()` cannot run before one,
    // because the swap leaves `loaded` false - so no test can tell this line
    // from its absence, and it stays for the path that would.
    this.emptyAt = 0;
    this.emptyBeats = 0;
    // **A swap asks no page of its own.** A numbered `session_replaced`
    // arrives on the subscription the client already holds and the server
    // pushes the new occupant's full record on it; that record's conversation
    // pushes the page, visible or hidden. `snapshotExpected` waits for that
    // pushed record and keeps a deferred ask from asking beside it.
    this.snapshotExpected = true;
  }

  /**
   * Whether the conversation already holds the row a `chat_appended` frame
   * carries, by the id the fold reconciles on.
   *
   * **Asked of each turn's own index, not of its frames** (#2326): this runs
   * on every arriving frame, so walking the held turns here is the O(turn)
   * shape the fold's carry exists to delete. Each turn's ids are built once
   * and carried as it grows, which leaves one lookup per turn.
   */
  private carries(update: SessionUpdate): boolean {
    return this.heldCarries((update as { chat_appended?: { msg?: unknown } }).chat_appended?.msg);
  }

  /** Whether a held turn already carries a row with this message's id. */
  private heldCarries(message: unknown): boolean {
    const id = uuidOf(message);
    if (id === null) return false;
    return this.held.turns.some((turn) => heldIds(turn).has(id));
  }

  /**
   * One frame, folded into the turn it belongs to.
   *
   * `replayed` says the frame is one this seat's stream emitted earlier and is
   * being folded in now - a repaired stretch from `seat_frames`, a journal
   * frame replayed on return from eviction, or the store tail's `chat_appended`
   * frames seeded on mount (`seedFromStore`). It is still unseen news (its echo
   * settlement runs), but it is not a send arriving now: the words may be the
   * reader's own and still must not carry them to the foot.
   */
  private takeUpdate(update: SessionUpdate, replayed = false): void {
    // An update naming a seat that is not this one is another conversation's.
    // **A KEYLESS update is everyone's** - the service report is app-level
    // and arrives on the connection's home read, which the page's connection
    // always holds - so it passes this door and the arms below decide whether
    // it draws here.
    const at = slotOf(update);
    if (at !== null && !sameSlot(at, this.slot)) return;
    const variant = variantOf(update);
    if (variant === 'prompt_queued') {
      const uuid = textIn(update, 'prompt_queued', 'uuid');
      const words = textIn(update, 'prompt_queued', 'text');
      const from = textIn(update, 'prompt_queued', 'source');
      if (uuid !== null) {
        // **The press this client made, not merely a person's words.** The
        // echo carries the prompt id minted where the send left, so a queued
        // prompt from the reader's phone is `you` and not this client's. A
        // replayed frame is still the reader's own send, so it keeps `mine`
        // for a later live drain to arm the follow on, but it arms nothing
        // itself: it is not the press arriving now.
        const mine = this.ownSend(uuid);
        this.waiting.set(uuid, { since: Date.now(), text: words ?? '', source: from, mine });
        // **The card is what carries a waiting prompt's words, so the send's
        // own mark goes with them.** The mark stands in for the row the words
        // will occupy, and while the prompt waits the pile's card IS that row -
        // left up, the mark draws the words a second time, in the chat, saying
        // "sending" over a card already showing them (the maintainer, 2026-10-04). Ids
        // only: two sends of the same text compare equal by words - and only
        // the echo this announcement names, or a send from another surface
        // would clear the composer's mark and take its refusal. A replayed
        // announcement is the only frame a still-pending send will get, so its
        // echo settles on replay too.
        if (echoes.isPending(this.key, uuid)) echoes.take(this.key, uuid);
        // **A row the seat already drew is pulled back into the hold.** A page
        // read can carry a prompt's own row while the queue still lists it -
        // the transcript gained it before this view heard the announcement -
        // and the card is what carries the words while they wait. The
        // announcement retracts that copy, and the drain draws it once when
        // the CLI starts it.
        //
        // **And a queued send is the reader acting, so the column follows it.**
        // A prompt the CLI queues never folds as a user unit - which is the one
        // thing that engages the follow - so sending mid-turn left the column
        // wherever the reader had it while their words went to the pile below
        // (the maintainer, 2026-10-11: "the chat does not scroll to my message"). The same
        // rule as a folded user frame: their own message arriving puts the foot
        // under their eyes, and here the pile's card IS that message's row.
        //
        // **But the same frame announces prompts that are nobody's send**: a
        // cron fire, a peer message, a gotify or slack delivery, forge's own
        // continuation. Those arrive while the reader is mid-read, and arming
        // on one carries them to the bottom on the next pass (#1614). **And
        // the reader's own press from ANOTHER client is nobody here's**: it is
        // `you` on the wire, but the id is not the one this client minted, so
        // it stays where the reader is parked and the badge counts it.
        if (mine && !replayed) this.following(true, true);
        this.retract(uuid);
      }
      return;
    }
    // The seat's rows are the pile's, and nothing about a lifecycle frame is
    // conversation - but its id is what lets a held row go.
    if (variant === 'prompt_lifecycle') {
      this.advanced(update, replayed);
      return;
    }
    // **A confirmed cancel settles the hold on its own.** The CLI's terminal
    // lifecycle frame usually follows, but this control's answer is the one
    // word the client asked for: a stream that lost the other frame must not
    // leave a held row no read will ever drain. `cancelled: false` means the
    // CLI had taken it, so the prompt's own `sent` settles the row instead.
    if (variant === 'prompt_cancel_resolved') {
      const resolved = (
        update as { prompt_cancel_resolved?: { uuid?: unknown; cancelled?: unknown } }
      ).prompt_cancel_resolved;
      const uuid = typeof resolved?.uuid === 'string' ? resolved.uuid : null;
      if (uuid === null || resolved?.cancelled !== true) return;
      if (echoes.isPending(this.key, uuid)) echoes.take(this.key, uuid);
      this.waiting.delete(uuid);
      this.drained.delete(uuid);
      this.dropEmptied(uuid);
      return;
    }
    if (variant === 'chat_appended') {
      const message = (update as { chat_appended?: { msg?: unknown } }).chat_appended?.msg;
      if (message === undefined) return;
      // The forged row for a prompt the pile is drawing waits with it: the
      // card holds the words while the CLI queues them, and this row draws
      // them the moment it starts. Only a user turn counts: a dispatch is the
      // one thing that forges a prompt id onto a frame.
      const id = uuidOf(message);
      if (id !== null && (message as { type?: unknown }).type === 'user') {
        if (this.waiting.has(id)) {
          this.drained.set(id, message);
          return;
        }
        // **The drain can beat the frame that forged this row** - the
        // lifecycle frames and the forged frame are one stream - and the
        // words already drew from the announcement, so this frame is the
        // same row by id rather than a second one.
        if (this.plainDrawn.delete(id)) return;
      }
      // **A row the conversation already carries is not drawn again.** A
      // replayed or re-delivered frame names a row the column has - the same
      // identity a repaired stretch is gated on - and drawing it again is one
      // row told twice, on the live path this time.
      if (this.carries(update)) return;
      // Stepped BEFORE the row is written, so a row that opens or grows answers
      // from the new state rather than the one before the frame.
      this.turnRunning = inFlightOf(this.turnRunning, message);
      // **The source is whose words the frame carries**, and it is what the
      // follow's arm reads: forge's own machinery forges prose as the reader's
      // own row on this same frame, and only a person's send may carry them to
      // the foot (#1614, #2198).
      // **The press this client made, not merely a person's words**: the echo
      // holds the prompt id this client minted, and a send from the reader's
      // phone carries its own. Only the former carries them to the foot; the
      // latter lands where they are parked and the badge counts it.
      const mine =
        !replayed && textIn(update, 'chat_appended', 'source') === 'you' && this.ownSend(id);
      this.append(message, mine);
      return;
    }
    // The seat changed occupant under this column - a `/new`, a `/resume`, a
    // login or a logout - so what is drawn is another session's conversation.
    if (variant === 'session_replaced') {
      const next = textIn(update, 'session_replaced', 'session_id');
      this.replaced(next);
      this.noteSession(next);
      return;
    }
    // A process that is gone takes its queue with it: no lifecycle frame is
    // coming for anything it held, so the waits go rather than standing
    // forever. A fresh connect is the same fact from the other side.
    if (variant === 'connected') {
      // A process that is gone takes its queue with it - and a row the hold
      // already emptied is drawn bare rather than left standing empty: cleared
      // bookkeeping alone strands it, no drain fills it, and the page that
      // later carries the prompt draws it a second time beside the blank row.
      this.releaseHeld();
      this.waiting.clear();
      this.drained.clear();
      this.emptied.clear();
      this.plainDrawn.clear();
      this.noteSession(textIn(update, 'connected', 'session_id'));
      return;
    }
    // The answer to the row's own ask, kept where the row reads it: by the
    // call's id, in the store the row holds, because it is content of a row
    // and not a frame of any turn - no page will carry it back.
    if (variant === 'call_output') {
      const answered = (update as { call_output?: { call_id?: unknown; output?: unknown } })
        .call_output;
      const callId = answered?.call_id;
      if (typeof callId === 'string') {
        outputs.post(this.key, callId, callOutputOf(answered?.output));
      }
      return;
    }
    // The failure itself is drawn, not only the roster row's reason: the
    // view this client replaced answered one with a chat line - the rate-limit
    // explainer when the accounts are exhausted, the raw why otherwise
    // (#1638). Its input-lock tail is deliberately not ported: "Press Ctrl+Q"
    // is that view's input model, and the page's box is its own.
    if (variant === 'connection_failed') {
      this.waiting.clear();
      this.drained.clear();
      this.emptied.clear();
      this.plainDrawn.clear();
      const failed = (update as { connection_failed?: { message?: unknown } }).connection_failed;
      const why = failed?.message;
      if (typeof why === 'string' && why !== '') {
        this.appendClient(
          rateLimitedFailure(why)
            ? {
                type: 'system',
                subtype: 'forge_notice',
                severity: 'warning',
                text: 'Waiting for account reset; click another project or wait.',
              }
            : {
                type: 'system',
                subtype: 'forge_notice',
                severity: 'error',
                text: `Connection failed: ${why}`,
              },
        );
      }
      return;
    }
    // The service status the core watches for the whole install (#1638). It is
    // keyless on the wire, so every open conversation draws it as the view
    // this client replaced pushed it - one line per report, and a repeat is
    // one row.
    if (variant === 'service_status') {
      const report = reportFrom((update as { service_status?: unknown }).service_status);
      if (report !== null) {
        this.appendOnce(
          {
            type: 'system',
            subtype: 'forge_notice',
            severity: report.severity,
            text: report.message,
          },
          true,
        );
      }
      return;
    }
    // A turn end is the server's fold's to draw, and the frames that drew it
    // were only ever a stand-in for it.
    if (variant === 'turn_complete' || variant === 'turn_cancelled' || variant === 'turn_error') {
      // **The record is the truth for a turn_complete, not this frame.** The
      // CLI ends a turn per delivered prompt, so a mid-turn message turns one
      // outward turn into several CLI turns - each turn_complete fires here
      // while the seat is still running, so the mark is kept from the record.
      // **A turn_cancelled is an end in itself.** The settled rows for either
      // turn end arrive as the server's `settled_turns` delta, never a page
      // read (rule 32): neither frame asks a page. **`turn_error` is not a
      // turn end**: it names a dispatch that failed - a peer's row pressed
      // into the chat before it was sent, a thread's kick - so it says
      // nothing about the seat's own turn, and the turn that row opened has no
      // mark to clear; it gets neither the settled delta nor a page read. The
      // record's own running answer is still read for the bar.
      if (variant === 'turn_cancelled') {
        this.heard(false);
      } else {
        this.heard(this.heldRunning());
      }
      // The plan-limit next steps ride the turn's own failure (#1638), where
      // the core's class is known: the words and numbered steps of the view
      // this client replaced, reflowed onto the one line this page's notices
      // draw, with the core's own message where that view's summary rode - it
      // is not drawn a line above when the refusal never reached the CLI.
      // Class-only deliberately: that view's fallback classifier is its own,
      // and a hint the core did not classify stays off. The auth and
      // input-lock hints stay unported: the auth line names a command that
      // view had where the page has a sign-in state, and Ctrl+Q is that
      // view's input model.
      const failed = (update as { turn_error?: { class?: unknown; message?: unknown } }).turn_error;
      if (variant === 'turn_error' && failed?.class === 'plan_limit') {
        const why =
          typeof failed.message === 'string' && failed.message !== '' ? `: ${failed.message}` : '';
        this.appendOnce(
          {
            type: 'system',
            subtype: 'forge_notice',
            severity: 'error',
            text: `Turn blocked by account or plan limits${why}. Next steps: 1. Wait a few minutes and retry. 2. Reduce request size or request frequency. 3. Check quota/billing for your account or switch plans.`,
          },
          true,
        );
      }
    }
    // The core's own line: a command's answer, or why one did not run. It is
    // drawn here because this store is the conversation the page draws, and the
    // record's copy of the transcript is not. **The core holds the same line as
    // a message of the seat's conversation**, so this frame and the copy a
    // later read serves are one row: `uuid` is the notice's id, which is what
    // keys both. A notice with no id comes from a core older than the field or
    // from this client's synthetic refusal (a refused dispatch journaled in
    // `eviction-journal.ts`); both go through `appendOnce`, so adjacent
    // identical lines stay one row.
    if (variant === 'notice') {
      const line = (update as { notice?: { id?: unknown; severity?: unknown; text?: unknown } })
        .notice;
      const text = line?.text;
      if (typeof text !== 'string' || text === '') return;
      const id = typeof line?.id === 'string' && line.id !== '' ? line.id : undefined;
      const notice = {
        type: 'system',
        subtype: 'forge_notice',
        severity: line?.severity,
        text,
        ...(id === undefined ? {} : { uuid: id }),
      };
      if (id === undefined) this.appendOnce(notice, true);
      else this.append(notice);
      return;
    }
    // A thread's review turn ended and the core batched the tally onto this
    // session's line, which the view this client replaced drew as an info line
    // on the reviewer's own chat; the same line here, for the same reason - no
    // transcript row holds it (#1776). The tally itself (which that view also
    // parked for its badge) has no client surface to draw on.
    if (variant === 'review_activity_notice') {
      const notice = (update as { review_activity_notice?: { message?: unknown } })
        .review_activity_notice;
      const text = notice?.message;
      if (typeof text !== 'string' || text === '') return;
      this.appendClient({ type: 'system', subtype: 'forge_notice', severity: 'info', text });
      return;
    }
    // A mode or a model the CLI refused. It answers through no frame of its
    // own either, so it is the same line: what was asked for, and the CLI's own
    // words for the refusal.
    if (variant === 'set_mode_failed' || variant === 'set_model_failed') {
      const payload = (update as { set_mode_failed?: FailedLine; set_model_failed?: FailedLine })[
        variant
      ];
      if (payload === undefined) return;
      const asked = typeof payload.mode === 'string' ? payload.mode : payload.model;
      const why = typeof payload.message === 'string' ? payload.message : '';
      const what = typeof asked === 'string' && asked !== '' ? asked : 'the session';
      this.appendClient({
        type: 'system',
        subtype: 'forge_notice',
        severity: 'error',
        text: `${what} was refused: ${why}`.trimEnd(),
      });
    }
  }

  /**
   * Reconcile the hold against the read's own queue, which is the reader the
   * hold was built for and the invariant that keeps it from stranding.
   *
   * **The hold must never outlive the queue's listing of the id.** A socket
   * drop loses the lifecycle frames of anything that settles during the gap,
   * and the reconnect's snapshot is the first word after it - so a uuid the
   * snapshot no longer lists has settled, and its held row releases: the
   * words draw rather than being filtered from every surface forever with
   * the card gone too. In the other direction a listed uuid ARMS - the read
   * that hands an attacher its card is the only word that reader gets - and
   * any copy a page drew before this snapshot arrived is pulled back into
   * the hold, the same way the live retraction pulls one.
   */
  private armed(data: unknown): void {
    // **Only the snapshots that are the ONLY word on a uuid reconcile it: the
    // first after a start (a fresh attacher is handed no `prompt_queued`
    // backlog) and the first after a drop (the lifecycle frames of anything
    // that settled in the gap died with the socket).** A later healthy
    // snapshot can be older than the live frames it meets - a read the server
    // built before a send can be delivered after it - and acting on its
    // listing would undo what the frames just settled: releasing a hold draws
    // a row the pile is still drawing, and arming one retracts a row that
    // already started.
    //
    // **A return is not one of them.** The socket stayed open while the page
    // was away, so a prompt queued meanwhile reached this column as its own
    // `prompt_queued` frame and armed the hold there (`connect/resync.ts`
    // reads nothing on a return).
    const fresh = !this.landed || this.missed;
    this.landed = true;
    // `state` is the wire's own record inside the snapshot, the same nesting
    // `sessionFrom` reads: the queue is a sibling of `scan_cwd` there.
    const root = (data ?? {}) as { state?: unknown };
    const state = (root.state ?? {}) as { queue?: unknown };
    const queue = state.queue;
    if (!Array.isArray(queue)) return;
    const listed = new Set<string>();
    for (const row of queue) {
      const entry = row as { uuid?: unknown; text?: unknown; source?: unknown } | null;
      if (typeof entry?.uuid !== 'string' || entry.uuid === '') continue;
      listed.add(entry.uuid);
      if (!fresh) continue;
      if (this.waiting.has(entry.uuid) || this.drained.has(entry.uuid)) continue;
      this.waiting.set(entry.uuid, {
        since: Date.now(),
        text: typeof entry.text === 'string' ? entry.text : '',
        source: typeof entry.source === 'string' ? entry.source : null,
        // The same id test the live announcement makes: a read that lands
        // while this client's own send still waits keeps the press its own.
        mine: this.ownSend(entry.uuid),
      });
      // A page asked before this snapshot landed draws the forged row
      // unfiltered; arming now pulls that copy back into the hold.
      this.retract(entry.uuid);
    }
    if (!fresh) return;
    for (const uuid of [...this.waiting.keys()]) {
      if (!listed.has(uuid)) this.release(uuid);
    }
    for (const uuid of [...this.drained.keys()]) {
      if (!listed.has(uuid)) this.release(uuid);
    }
    this.missed = false;
  }

  /**
   * A held prompt the read no longer lists: it settled while this page was
   * not listening, so its row draws - bare, because nothing here observed
   * whether a turn took it - and a later page pairs with it by id.
   *
   * **Only a pulled copy draws.** A uuid that only ever ARMED - the snapshot
   * listed it, and no page or frame has carried it yet - releases to nothing,
   * which is right for a cancelled prompt and self-healing for one that
   * completed: the page's own copy reaches the conversation on the next read.
   */
  private release(uuid: string): void {
    const held = this.drained.get(uuid);
    const into = this.emptied.get(uuid) ?? null;
    this.waiting.delete(uuid);
    this.drained.delete(uuid);
    this.emptied.delete(uuid);
    if (held !== undefined) this.append(held, false, into);
  }

  /**
   * Draw every held row bare, its queue forgotten.
   *
   * A hold whose bookkeeping is being cleared - a reconnect, a failed
   * connection - would otherwise leave an emptied row that no drain fills and
   * no page reconciles. The words come back the way a settled ask's do.
   */
  private releaseHeld(): void {
    for (const uuid of [...this.drained.keys()]) this.release(uuid);
    for (const uuid of [...this.waiting.keys()]) this.release(uuid);
  }

  /**
   * Whether this message is the row of a prompt the pile is still holding,
   * taking it into the hold on the way.
   *
   * Whichever pull names a uuid last holds the frame that draws at the
   * drain - the pulls do not order themselves, and every copy says the same
   * words, so the choice only decides which one stands.
   */
  private heldBack(message: unknown): boolean {
    const id = uuidOf(message);
    if (id === null || !this.waiting.has(id)) return false;
    this.drained.set(id, message);
    return true;
  }

  /**
   * Pull back a row the seat drew for a prompt the pile has just claimed, so
   * one prompt is not drawn by the chat and the pile at once.
   *
   * A turn the retraction empties stays, marked held, and the drain fills that
   * very turn when the prompt starts - the row the reader ends up seeing is
   * the row the words left.
   */
  private retract(uuid: string): void {
    let pulled: unknown;
    const emptied: { key: string | null } = { key: null };
    this.stream((held) => {
      let changed = false;
      const turns: Turn[] = [];
      for (const turn of held.turns) {
        const hit = turn.messages.find((message) => uuidOf(message) === uuid);
        if (hit === undefined) {
          turns.push(turn);
          continue;
        }
        changed = true;
        pulled = hit;
        const messages = turn.messages.filter((message) => uuidOf(message) !== uuid);
        // **The emptied row stays, marked held.** Dropped, the list splices its
        // size away and the drain's re-add flashes (#1890); kept, the row holds
        // its measured space and the words land back in it.
        if (messages.length === 0) emptied.key = turn.key;
        turns.push(messages.length > 0 ? { ...turn, messages } : { ...turn, messages, held: true });
      }
      return changed ? { ...held, turns, bytes: this.heldBytes(turns) } : held;
    });
    if (pulled === undefined) return;
    this.drained.set(uuid, pulled);
    if (emptied.key === null) this.emptied.delete(uuid);
    else this.emptied.set(uuid, emptied.key);
  }

  /**
   * Let go of a row a pull emptied, for a prompt whose words will never draw.
   *
   * A cancelled prompt reaches no turn, so nothing refills the row; nothing is
   * spliced back in, so #1890's flash has no second half.
   */
  private dropEmptied(uuid: string): void {
    const key = this.emptied.get(uuid);
    this.emptied.delete(uuid);
    if (key === undefined) return;
    this.stream((held) => {
      const at = held.turns.findIndex(
        (turn) => turn.key === key && turn.held === true && turn.messages.length === 0,
      );
      if (at < 0) return held;
      const turns = [...held.turns.slice(0, at), ...held.turns.slice(at + 1)];
      return {
        ...held,
        turns,
        bytes: this.heldBytes(turns),
        ...(turns.length === 0 ? { reaskAt: null } : {}),
      };
    });
    this.wakeFloorWalk();
  }

  /**
   * Settle a zero-turn window a fold outside `takePage` left behind.
   *
   * A prompt cancel or `not_sent` can drop the last held rows of a loaded
   * window through `dropEmptied`. The empty-page beat belonged to the rows
   * window and is cleared with them, whatever the seat's visibility or an ask
   * in flight. While that ask is in flight the floor end waits for its
   * landing. When the window is floor-waiting and no ask is in flight, if
   * `askedFor === cursor` - the older ask went out for this floor cursor and
   * came back repeating it - the floor ends here the way an empty
   * repeated-cursor landing ends it: the cursor and ask mark clear and no beat
   * is armed, so the empty copy draws. A dropped socket clears the mark only
   * when an ask was in flight or owed (`forgot()`); a refusal or a swap clears
   * it unconditionally. Otherwise a shown seat starts the below-floor read
   * `takePage` walks on a landing.
   */
  private wakeFloorWalk(): void {
    if (this.held.turns.length === 0) {
      this.emptyAt = 0;
      this.emptyBeats = 0;
    }
    if (this.inFlight !== null || !floorWaiting(this.held)) return;
    if (this.held.askedFor === this.held.cursor) {
      this.fold((held) => ({ ...held, cursor: null, askedFor: null, reaskAt: null }));
      return;
    }
    if (this.shown) this.older();
  }

  /**
   * The prompt moved, from the frame that names only its id, state and the
   * core's word for how it learned it.
   *
   * **`sent` is the drain**: the held row draws, carrying how long the prompt
   * waited - the wait being the whole difference between the card's "queued"
   * and the row's "sent", and the reason the row was held at all. Where the
   * core drew the state itself because no CLI frame was coming, the row's
   * detail carries the core's sentence instead, so a fallback never reads as
   * a CLI fact.
   *
   * **`not_sent` draws no chat row at all.** Nothing reached a model, so the
   * words are the pile's ending line, in the item's own reason - a cancel
   * included, because a row that disappears silently reads as delivered.
   * Anything else keeps the hold.
   */
  private advanced(update: SessionUpdate, replayed = false): void {
    const frame = promptLifecycleFrame(update);
    if (frame === null) return;
    const { uuid, state, origin } = frame;
    if (state.kind === 'unknown' || state.kind === 'queued') return;
    if (state.kind === 'not_sent') {
      // A send this client still holds and the core refused before the pile
      // ever listed it: the pending row is where its reason lands. A replayed
      // frame is the only frame a still-pending send will get, so its refusal
      // runs too; `refuse` leaves a send already taken as it is.
      echoes.refuse(this.key, uuid, state.reason);
      this.waiting.delete(uuid);
      this.drained.delete(uuid);
      this.dropEmptied(uuid);
      return;
    }
    const entry = this.waiting.get(uuid);
    const held = this.drained.get(uuid);
    if (entry === undefined && held === undefined) return;
    this.waiting.delete(uuid);
    this.drained.delete(uuid);
    const into = this.emptied.get(uuid) ?? null;
    this.emptied.delete(uuid);
    // **A trigger the queue alone carried draws from the announcement's own
    // words**: a prompt can start a turn with no frame forging it a row - the
    // CLI never echoes a stdin prompt, and forge's own chase dispatches one -
    // so the announcement's words are the only copy this side holds.
    const row = held ?? (entry === undefined ? undefined : triggerRow(uuid, entry.text));
    if (row === undefined) return;
    if (held === undefined) this.plainDrawn.add(uuid);
    const waited = entry === undefined ? 0 : Date.now() - entry.since;
    // **The drain is the append path's other arm, and it arms the same way**:
    // the row draws whatever the sender, and only the press THIS client made
    // carries the reader to the foot. The fact is kept in the hold - the row
    // it draws may be built from the announcement's words alone, with no
    // frame to read an id off - and a phone's send is `you` without being it.
    // A replayed lifecycle is not the press arriving now, so it arms nothing.
    const note = origin.kind === 'forge' ? origin.note : null;
    this.append(this.noted(row, waited, note), !replayed && entry?.mine === true, into);
  }

  /**
   * The row with its wait written on it, in the pile's own vocabulary.
   *
   * A wait under a second is the idle send, where the frames land inside one
   * beat and naming a wait would invent one: the note is "sent" alone.
   *
   * **A state the core drew itself says so instead.** Where no CLI frame was
   * coming, the row's detail carries the core's own sentence, so a fallback
   * never masquerades as the CLI's word in the line.
   */
  private noted(message: unknown, waitedMs: number, fallback: string | null): unknown {
    if (typeof message !== 'object' || message === null) return message;
    if (fallback !== null && fallback !== '') return { ...message, forge_note: fallback };
    const seconds = Math.floor(waitedMs / 1000);
    const note =
      seconds < 1
        ? 'sent'
        : `queued ${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')} · sent`;
    return { ...message, forge_note: note };
  }

  /**
   * One arriving message, into the turn it belongs to.
   *
   * Where it goes is the `opens` below, read there rather than restated here:
   * the row above takes it, one opens for it, or it is held nowhere.
   *
   * **What a person said joins a turn being written like anything else.** The
   * CLI fuses a mid-turn prompt into the turn it interrupted rather than
   * opening one, and the view this client replaced kept its clock: a mid-turn
   * submit there carried the live bar onto a fresh tail placeholder instead of
   * restarting it. One turn stays one row here, with the words drawn inside it
   * and the clock the row opened with; a row of its own leaves one turn as two
   * rows, both counting - which is the whole of what the join decides.
   *
   * **A frame the fold draws nothing out of never opens a row: it joins the
   * turn it arrived in, settled or not, and is held nowhere when there is
   * none.** Such a row holds a row's space while drawing nothing, and a row
   * the reader never scrolls to keeps the list's estimate rather than its own
   * height - a blank row per tool call on a running seat, and thousands a
   * minute from the CLI's thinking-token counter.
   *
   * Holding a frame that belongs to no turn loses nothing informative: a page
   * carries a turn's messages from its first, so the opening rows ride the
   * first page. That page is `start`'s ask, a reconnect, or the turn end's
   * `settled_turns` delta - so the window is a round trip rather than a turn.
   */
  /**
   * The same line twice in a row is one row: a repeated plan-limited turn
   * reports the same incident, and the page keeps one line for it - the same
   * upsert the view this client replaced used, at the grain this page draws.
   */
  private appendOnce(message: unknown, clientOnly = false): void {
    const last = this.held.turns.at(-1)?.messages.at(-1);
    if (last !== undefined && JSON.stringify(last) === JSON.stringify(message)) return;
    if (clientOnly) this.markClient(message);
    this.append(message);
  }

  /** Mark a row no page can restore, so an eviction carries it. */
  private markClient(message: unknown): void {
    if (typeof message !== 'object' || message === null) return;
    if (this.clientRowSet.has(message)) return;
    this.clientRowSet.add(message);
    this.clientRowRefs.push(message);
  }

  /**
   * Drop carried-row references whose messages are no longer in the kept
   * turns, after a landing, delta or trim rebuilt the turns.
   */
  private pruneClientRows(turns: readonly Turn[]): void {
    if (this.clientRowRefs.length === 0) return;
    const present = new Set<unknown>();
    for (const turn of turns) {
      for (const message of turn.messages) present.add(message);
    }
    const kept = this.clientRowRefs.filter((message) => present.has(message));
    if (kept.length === this.clientRowRefs.length) return;
    this.clientRowRefs = kept;
    this.clientRowSet = new Set(kept);
  }

  /** Append a client-only row: a notice, refusal or status line the page lacks. */
  private appendClient(message: unknown): void {
    this.markClient(message);
    this.append(message);
  }

  /**
   * Replace a held transcript copy of one hook run with the live frame, in
   * place.
   *
   * **The frame can arrive after its copy.** The transport flushes the updates
   * it holds before it asks for a seat's record, so a run completing between
   * the ask and the read lands after the page that already carries its copy -
   * and the two carriers name different ids, so nothing else would pair them.
   * The copy's own place is where the live frame belongs: replacing it there
   * keeps the row where the reader has it rather than moving it to the end.
   */
  private adoptInTurn(turn: Turn, message: unknown): { turn: Turn; bytes: number } | null {
    const run = hookRunName(message);
    if (run === null || isTranscriptCopy(message)) return null;
    // **One live run adopts one copy.** A run's started and response frames
    // share its id; the first of them takes the copy, and the next frame of
    // the same run joins the row it built rather than pairing a second copy of
    // another run.
    const id = liveHookId(message);
    if (
      id !== null &&
      turn.messages.some(
        (held) => !isTranscriptCopy(held) && hookRunName(held) === run && liveHookId(held) === id,
      )
    ) {
      return null;
    }
    const at = turn.messages.findIndex(
      (held) => isTranscriptCopy(held) && hookRunName(held) === run,
    );
    if (at < 0) return null;
    const replaced = turn.messages[at];
    const messages = [...turn.messages];
    messages[at] = message;
    return { turn: { ...turn, messages }, bytes: messageBytes(message) - messageBytes(replaced) };
  }

  /**
   * Where a live hook frame belongs: the turn already holding its run, or the
   * last turn where a copy of it can be adopted.
   *
   * **Adoption belongs to the LAST turn alone.** A system frame joins the
   * newest turn, so that is where a copy of the same run waits for it - a
   * same-named copy in an older turn is an older run of the hook, and taking
   * it splits one run across two rows and loses the older copy. A run already
   * held is found by its live id wherever it sits, so its response joins the
   * row its start built.
   */
  private adoptRun(
    turns: Turn[],
    message: unknown,
  ): { at: number; turn: Turn; bytes: number } | null {
    const run = hookRunName(message);
    const id = liveHookId(message);
    if (run === null || id === null || isTranscriptCopy(message)) return null;
    for (let at = turns.length - 1; at >= 0; at -= 1) {
      const turn = turns[at];
      if (turn === undefined) continue;
      const holds = turn.messages.some(
        (held) => !isTranscriptCopy(held) && liveHookId(held) === id && hookRunName(held) === run,
      );
      if (!holds) continue;
      return {
        at,
        turn: { ...turn, messages: [...turn.messages, message] },
        bytes: messageBytes(message),
      };
    }
    const last = turns[turns.length - 1];
    if (last === undefined) return null;
    const adopted = this.adoptInTurn(last, message);
    if (adopted === null) return null;
    return { at: turns.length - 1, turn: adopted.turn, bytes: adopted.bytes };
  }

  private append(message: unknown, own = false, into: string | null = null): void {
    // **A row appended live may rise into place on its first mount.** The
    // window is short and one-shot, so a row the reader later scrolls to
    // arrives still.
    const arriving = uuidOf(message);
    if (arriving !== null) noteArrival(arriving);
    this.stream((held) => {
      const last = held.turns[held.turns.length - 1];
      // What a row of its own would hold, asked of the fold rather than of the
      // frame's shape: a frame it draws nothing out of is never a row, whatever
      // its type or subtype, because such a row holds a row's space and draws
      // nothing - and a row the reader never scrolls to keeps the list's
      // estimate rather than its own height. A tool result is one of these, and
      // it arrives on a running seat between one turn and the next.
      const units = fold([message]);
      const draws = units.length > 0;
      // **A live run takes over its read copy where the copy sits.** The two
      // are one run, and the frame arriving second must not draw beside it.
      const adopted = this.adoptRun(held.turns, message);
      if (adopted !== null) {
        return this.answered({
          ...held,
          bytes: held.bytes + adopted.bytes,
          turns: [
            ...held.turns.slice(0, adopted.at),
            adopted.turn,
            ...held.turns.slice(adopted.at + 1),
          ],
        });
      }
      // **A prompt brings the reader back to the end.** The view this client
      // replaced engaged its follow on the prompt path for the same reason:
      // they have just asked for something to arrive, so a column left where
      // they had scrolled to would hide the very answer they are waiting on.
      //
      // **`own` is what says the words are the reader's, and it is not the
      // fold's to decide**: the frame a person's send forges is the same frame
      // forge's own machinery forges prose on - an auto-continue, a thread
      // kick, a board notice - so a follow armed off the folded shape alone
      // carries a parked reader to the foot for words that are nobody's
      // (#1614, #2198). Only the sender's own frame may arm it.
      const ownSend = own && units.some((unit) => unit.kind === 'user');
      const follow = held.following || ownSend;
      const armed = held.send_armed || ownSend;
      // **The drain returns to the row it was pulled from**, wherever that row
      // sits: a row the READ built carries neither `live` nor `running`, so the
      // settled-turn test below would open a second row under it and leave the
      // emptied one drawing nothing (#1890's kept row, refilled nowhere).
      //
      // **The filled row is live**, the shape the append-open arm would have
      // given it: the transcript never carries a stdin prompt back, so its
      // frames are this client's, and a page that does not carry it must keep
      // it at the tail rather than filing it above as another reach.
      if (into !== null) {
        const at = held.turns.findIndex(
          (turn) => turn.key === into && turn.held === true && turn.messages.length === 0,
        );
        const target = at < 0 ? undefined : held.turns[at];
        if (target !== undefined) {
          const grown: Turn = { ...target, messages: [message], held: false, live: true };
          return this.answered({
            ...held,
            following: follow,
            send_armed: armed,
            bytes: held.bytes + messageBytes(message),
            turns: [...held.turns.slice(0, at), grown, ...held.turns.slice(at + 1)],
          });
        }
      }
      // **A skill's body belongs to the turn whose `Skill` call loaded it.**
      // The CLI injects the frame mid-turn, but it can arrive above a settled
      // turn, and a row of its own is a second telling of the same thing under
      // the reader's name. The turn is found by the skill's own name, the same
      // match the fold pairs the two by.
      const skill = skillNameOf(message);
      if (skill !== null) {
        for (let at = held.turns.length - 1; at >= 0; at -= 1) {
          const target = held.turns[at];
          if (target === undefined || !holdsSkillCall(target, skill)) continue;
          const grown: Turn = { ...target, messages: [...target.messages, message] };
          return this.answered({
            ...held,
            bytes: held.bytes + messageBytes(message),
            turns: [...held.turns.slice(0, at), grown, ...held.turns.slice(at + 1)],
          });
        }
      }
      // **The harness's image line joins the turn that read the picture**, for
      // the same reason: it is that call's row caption, and a turn of its own
      // draws it as a separating row of the reader's.
      if (isImageNote(message)) {
        for (let at = held.turns.length - 1; at >= 0; at -= 1) {
          const target = held.turns[at];
          if (target === undefined || !holdsImageResult(target)) continue;
          const grown: Turn = { ...target, messages: [...target.messages, message] };
          return this.answered({
            ...held,
            bytes: held.bytes + messageBytes(message),
            turns: [...held.turns.slice(0, at), grown, ...held.turns.slice(at + 1)],
          });
        }
      }
      // **The CLI's interrupt marker joins the newest turn** (#1323): it is
      // the row the interrupt wrote inside the turn it ended, and that turn
      // is the newest there is - however settled it reads, a page carrying
      // it has no result frame, so nothing else would keep the marker out of
      // a row of its own. The server's transcript fold keeps the same rule
      // (`is_interrupt_marker` in conversation_turns.rs).
      if (isInterruptMarker(message)) {
        const newest = held.turns[held.turns.length - 1];
        if (newest !== undefined) {
          const grown: Turn = { ...newest, messages: [...newest.messages, message] };
          return this.answered({
            ...held,
            bytes: held.bytes + messageBytes(message),
            turns: [...held.turns.slice(0, -1), grown],
          });
        }
        // No turn to join: held rather than opening a row of its own, the
        // way every frame with nothing to attach to is - the interrupt
        // belongs to a turn this page has not seen yet.
        this.unturned.push(message);
        return { ...held, bytes: held.bytes + messageBytes(message) };
      }
      // A frame opens a row of its own only where no turn is being written,
      // and only where it is a frame a turn opens at. **The transcript fold
      // opens a turn at a user row, at a background completion, and at
      // nothing else** (`TurnScan::opens` in forge-workspace answers false for
      // every Assistant frame), so above a settled row an assistant frame is
      // the continuation of that turn, not the head of the next - the delivery
      // the CLI pressed in after a result, whose page the client has already
      // settled (#2405). A user row still opens the next turn's row wherever
      // the row above it stands. A row the core says is running is being
      // written without opening a second one, whichever way the client learned
      // it: a seat reached mid-turn has its row from a page, and a frame that
      // opened a row beside it would be one turn in two.
      //
      // **Being written is asked of the record as well as of `live`**
      // (#1486, `inFlight`): a turn the frames built stays live until a page
      // or a `settled_turns` delta settles it, so a row that carries the
      // frame it ended on is over whatever the flags say, and one the core
      // has ended - with no Result in it - stops taking prompts, which is the
      // transcript fold's own rule.
      //
      // **And a compaction's continuation is the exception**, in the fold and
      // here alike: it belongs in the turn holding its boundary, so a turn of
      // its own would draw the boundary's row and a second, summary-only one.
      const writing = last !== undefined && inFlight(last) && !carriesResult(last);
      const joinsBoundary =
        last !== undefined && isContinuationPrompt(message) && holdsBoundary(last);
      // **An agent's ending owns no head of its own.** Its row is the dispatch
      // row, in the turn that opened the instance - so the same set that keeps
      // the notice off the page here keeps the turn from opening. A command's
      // completion opens one: its notice is the row the turn starts from.
      const endedCall = completesTask(message) ? completedCall(message) : null;
      const agentEnding = endedCall !== null && pageFactsOf(held.turns).dispatches.has(endedCall);
      // **The read fold's pressed guard, not "the turn is writing".** A
      // completion stays in the turn above only while that turn has a call
      // still out; with no call out it is a head on both paths. Guarding on
      // `writing` instead joined completions arriving mid-stream that a
      // re-read cuts, which is the live/read divergence this cut removes.
      const pressed = completesTask(message) && last !== undefined && waitsOnACall(last);
      const opens =
        (draws &&
          !isSystem(message) &&
          !joinsBoundary &&
          (last === undefined || (!writing && opensATurn(message)))) ||
        // **A background completion opens the turn the CLI ran for it**, the
        // live face of the read fold's cut and under the same pressed guard.
        (completesTask(message) && !agentEnding && !pressed);
      // **The core's own line is the one `system` frame that opens a row**, and
      // only where there is no turn to join. Its only copy is this frame - the
      // CLI wrote none - so on a seat with no turn yet, which is every fresh
      // one, holding it back drops it rather than placing it, and the reader's
      // own words draw with no answer under them.
      if (!opens && !(last === undefined && draws && isForgeNotice(message))) {
        if (last === undefined) {
          // No turn to join yet - and no row of its own to open. Held rather
          // than dropped (rule 25): the turn that will carry it is the one
          // still coming.
          this.unturned.push(message);
          return { ...held, bytes: held.bytes + messageBytes(message) };
        }
        // **A result goes back to the turn holding the call it answers.**
        // The newest turn is where a drawn-nothing frame usually belongs (a
        // delivery opened a turn while a call was out), and joining it there
        // is what left the call unanswered (#2201) - so a frame that names a
        // call goes to that call's own turn wherever it sits.
        const home = draws ? null : answersAt(held.turns, message);
        const at = home ?? held.turns.length - 1;
        const target = held.turns[at];
        if (target === undefined) {
          this.unturned.push(message);
          return { ...held, bytes: held.bytes + messageBytes(message) };
        }
        // The newest turn draws again with what joined it, so a hold taken by
        // the pile is released; an older turn is not the pile's, and its own
        // flag stands.
        // **A drawn frame joining the newest row is that row being written
        // again** (#2405): the continuation arrives after the page settled the
        // turn, so the row carries a result `answered`'s own rule would read
        // as the end. The core's running answer is what says otherwise - it
        // marks the row here, and its next answer clears the mark when the
        // turn really ends.
        const continues =
          draws && !isSystem(message) && at === held.turns.length - 1 && this.turnRunning;
        const grown: Turn =
          at === held.turns.length - 1
            ? {
                ...target,
                messages: [...target.messages, message],
                held: false,
                ...(continues ? { running: true } : {}),
              }
            : { ...target, messages: [...target.messages, message] };
        return this.answered({
          ...held,
          following: follow,
          send_armed: armed,
          bytes: held.bytes + messageBytes(message),
          turns: [...held.turns.slice(0, at), grown, ...held.turns.slice(at + 1)],
        });
      }
      const taken = new Set(held.turns.map((turn) => turn.key));
      // The frames that waited for a turn ride ahead of the one that opened:
      // they arrived first, and a counter or a task fact reads in the turn it
      // was reported for.
      const riding = this.unturned;
      this.unturned = [];
      for (const frame of riding) this.ridden.add(frame);
      const key = nameIn({ key: liveName(message, held.turns.length), messages: [message] }, taken);
      // **A row opened for the core's own line is not a turn being written.**
      // The line is a command's answer, so there is no turn in flight and the
      // core's own header says so; a live row would draw the running strip and
      // its clock for it, which nothing would clear but a later page. It is
      // also what the page's next account replaces a live row with - so a row
      // marked live here would be consumed by a turn settling that has nothing
      // to do with it.
      const live = !isForgeNotice(message);
      // Every turn above it is the object it was: only the row that grew is
      // rebuilt, so growing one turn does not re-render the conversation.
      return this.answered({
        ...held,
        following: follow,
        send_armed: armed,
        // The riding frames are already in `bytes`: they were counted when
        // they were held back for this row.
        bytes: held.bytes + messageBytes(message),
        turns: [...held.turns, { key, messages: [...riding, message], live }],
      });
    });
  }
}

/** One frame's own JSON, as the window counts it; `0` when it has no size. */
function messageBytes(message: unknown): number {
  if (message === null || message === undefined) return 0;
  try {
    return JSON.stringify(message)?.length ?? 0;
  } catch {
    // A frame JSON cannot represent is one no page ever carried whole; it
    // weighs nothing against the window rather than failing the landing.
    return 0;
  }
}

/**
 * A turn's frames summed once, by the array that holds them.
 *
 * The window sums a page's rows on every landing, and the trim sums the held
 * rows again when the reader comes back to the latest - against arrays that
 * do not change between the two, so the second pass is a lookup rather than a
 * re-stringify of the whole window.
 */
const TURN_BYTES = new WeakMap<unknown[], number>();

/**
 * The landing that placed a turn, as a run a trim can drop whole.
 *
 * **A page's rows share a cursor that re-fetches the page** - except the newest
 * page's, which name the place above it - so a row dropped from inside a page
 * would be skipped by the re-fetch. The rows one landing placed are contiguous,
 * so the side record is what says where a page's run starts and ends without
 * re-cutting the objects the list and the fold hand back by identity.
 */
const BLOCK = new WeakMap<object, number>();

/**
 * The turn lists whose HEAD moved when the fold built them.
 *
 * **A row list keys its measured heights by position**, so a change at the
 * head hands every row its neighbour's height and the rows draw over one
 * another until each re-measures. The list compensates only for a change it is
 * told was a prepend, and it reads that as a fact about the change - which is
 * why a flag describing a moment cannot stand in for it: held on for a page's
 * whole flight, it marks every turn that opens at the tail inside it as a
 * prepend too, and every row below lands on the row above's offset (the maintainer,
 * 2026-10-28: two rows in one band, text over text, gone later in the same
 * view). Stamped where the list is built, the flag says what the change was.
 */
const HEAD_MOVED = new WeakSet<readonly unknown[]>();

/** Whether `turns` is a list whose head moved when the fold built it. */
export function headMoved(turns: readonly unknown[]): boolean {
  return HEAD_MOVED.has(turns);
}

/**
 * Whether a change moved the list's head, which is what the mark says.
 *
 * **Every way the held rows move goes through `fold` or `stream`**, so marking
 * there cannot be forgotten by one of them. What counts is the head itself
 * moving - a page landing above, a trim that cuts the front, `dropEmptied`
 * removing the row a cancelled prompt left (a retraction keeps its row, so it
 * only moves the head when that row was the first) - while a turn opening at
 * the tail is the one change that must not be read as the same fact.
 * (`replaced`, the occupant swap, is the exception: it writes a whole new
 * conversation rather than moving rows in the one already drawn.)
 *
 * **A list built from nothing is not a head move.** The first page has nothing
 * above the reader to hold, and the list fills an empty one row by row.
 */
function movedHead(before: Conversation, next: Conversation): boolean {
  return (
    next.turns !== before.turns &&
    before.turns.length > 0 &&
    (next.turns[0]?.key ?? null) !== (before.turns[0]?.key ?? null)
  );
}

/** The message JSON one turn holds. */
function turnBytes(turn: { messages: unknown[] }): number {
  const held = TURN_BYTES.get(turn.messages);
  if (held !== undefined) return held;
  let bytes = 0;
  for (const message of turn.messages) bytes += messageBytes(message);
  TURN_BYTES.set(turn.messages, bytes);
  return bytes;
}

/** The message JSON a set of held turns carries. */
function turnsBytes(rows: readonly { messages: unknown[] }[]): number {
  let bytes = 0;
  for (const row of rows) bytes += turnBytes(row);
  return bytes;
}

/** The turns a page carried, as the shape above, with anything else dropped. */
function pageTurns(rows: unknown): PageTurn[] {
  if (!Array.isArray(rows)) return [];
  const out: PageTurn[] = [];
  for (const row of rows) {
    if (row === null || typeof row !== 'object') continue;
    const { key, messages } = row as { key?: unknown; messages?: unknown };
    if (!Array.isArray(messages)) continue;
    out.push({ key: typeof key === 'string' ? key : null, messages });
  }
  return out;
}

/** Whether an update or a page belongs to one seat. */
function sameSlot(one: SessionSlot | null, other: SessionSlot): boolean {
  if (one === null) return false;
  return one.org === other.org && one.project === other.project && one.label === other.label;
}
