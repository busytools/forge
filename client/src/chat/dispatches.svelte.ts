/**
 * The transcript an expanded agent row reads on demand, and watches while open.
 *
 * **The chat window carries main frames only; a dispatched agent's frames
 * arrive here instead.** Expanding a row asks for that dispatch's newest page
 * and starts a watch on the same connection; while the row is open new frames
 * append live; collapsing ends the watch and drops what was fetched. A
 * reconnect refetches every watched dispatch, because the server's watch is
 * connection-scoped and the new link knows none of the old one's.
 *
 * **The fetched page and the live stream overlap.** A frame can arrive on the
 * watch while the page that carries it is still in flight, so both are joined
 * by frame identity - the CLI's own top-level `uuid` when it carries one, the
 * serialised frame otherwise - and one frame draws one line.
 *
 * Keyed by the seat and the dispatch id, so two seats (or two agents on one
 * seat) never share an entry.
 */

import { SvelteMap } from 'svelte/reactivity';

import { subjectKey, type DispatchPageState, type ServerMessage } from '../protocol';
import type { Connection, ConnectionStatus } from '../socket';
import type { SessionSlot } from '../wire/types';

/** What an open row draws for its dispatch. */
export interface DispatchEntryView {
  /** The frames fetched and watched so far, oldest first. */
  messages: unknown[];
  /** The server's ask for the page above, or `null` when none remains. */
  cursor: string | null;
  state: 'loading' | 'ready' | 'empty' | 'unavailable' | 'failed';
  /** Whether the connection should be tailing this dispatch. */
  watched: boolean;
  /** Whether an earlier page is in flight. */
  earlierInFlight: boolean;
  /** Whether the first page has answered (and a page has replaced the entry). */
  loaded: boolean;
}

/** The four things a row's column hands it for its dispatch. */
export interface DispatchAccess {
  open(id: string): void;
  close(id: string): void;
  earlier(id: string): void;
  view(id: string): DispatchEntryView | undefined;
}

/** The store's own entry: the view plus what the store needs to route answers. */
interface Entry extends DispatchEntryView {
  connection: Connection;
  slot: SessionSlot;
  dispatch: string;
  /** `subjectKey({ session: slot })`, for matching a refused seat's error. */
  seat: string;
  /** Live frames that landed before the first page answered. */
  buffered: unknown[];
}

function keyOf(slot: SessionSlot, dispatch: string): string {
  return `${subjectKey({ session: slot })}|${dispatch}`;
}

/**
 * A frame's identity for the page/watch join.
 *
 * The CLI stamps its top-level frames with a `uuid`; a frame without one is
 * joined on its own serialised shape, which is the most two copies can share.
 */
function identityOf(frame: unknown): string {
  if (typeof frame === 'object' && frame !== null) {
    const uuid = (frame as { uuid?: unknown }).uuid;
    if (typeof uuid === 'string' && uuid !== '') return uuid;
  }
  return JSON.stringify(frame) ?? String(frame);
}

/** Concatenate two frame runs, keeping the first occurrence of each identity. */
function joinFrames(older: readonly unknown[], newer: readonly unknown[]): unknown[] {
  const seen: string[] = [];
  const out: unknown[] = [];
  for (const frame of [...older, ...newer]) {
    const id = identityOf(frame);
    if (seen.includes(id)) continue;
    seen.push(id);
    out.push(frame);
  }
  return out;
}

/**
 * The state a first page puts the row in.
 *
 * `empty` is the server saying the dispatch has no frames at all; a live frame
 * buffered while the page was in flight means it has one now, so the row draws
 * the timeline rather than the empty words (rule 25).
 */
function firstState(state: DispatchPageState, count: number): Entry['state'] {
  if (state === 'unavailable') return 'unavailable';
  if (count > 0) return 'ready';
  return state === 'empty' ? 'empty' : 'ready';
}

/** The connection's page ask, answering `false` for a connection double that omits it. */
function askPage(
  connection: Connection,
  slot: SessionSlot,
  dispatch: string,
  before: string | null,
): boolean {
  return connection.dispatchPage?.(slot, dispatch, before) ?? false;
}

/** The connection's watch ask, answering `false` for a connection double that omits it. */
function askWatch(
  connection: Connection,
  slot: SessionSlot,
  dispatch: string,
  watch: boolean,
): boolean {
  return connection.watchDispatch?.(slot, dispatch, watch) ?? false;
}

class Dispatches {
  #entries = new SvelteMap<string, Entry>();
  /** The onMessage/onStatus unsubscribers, one per connection with an entry. */
  #stops = new Map<Connection, () => void>();

  /**
   * Open a row's dispatch: a loading entry, the newest page, and a watch.
   *
   * A fresh entry replaces any earlier one for the same seat and dispatch, and
   * a send that could not cross (a closed socket) fails the entry at once so
   * the row says so rather than waiting on an answer that is not coming.
   */
  open(connection: Connection, slot: SessionSlot, dispatch: string): void {
    const key = keyOf(slot, dispatch);
    const previous = this.#entries.get(key);
    this.#entries.set(key, {
      connection,
      slot,
      dispatch,
      seat: subjectKey({ session: slot }),
      messages: [],
      cursor: null,
      state: 'loading',
      watched: true,
      earlierInFlight: false,
      loaded: false,
      buffered: [],
    });
    this.#attach(connection);
    if (previous !== undefined && previous.connection !== connection) {
      this.#detachIfIdle(previous.connection);
    }
    const sent = askPage(connection, slot, dispatch, null);
    askWatch(connection, slot, dispatch, true);
    if (!sent) {
      const current = this.#entries.get(key);
      if (current !== undefined && current.connection === connection) {
        this.#entries.set(key, { ...current, state: 'failed', earlierInFlight: false });
      }
    }
  }

  /** Collapse a row's dispatch: end the watch and drop the fetched frames. */
  close(connection: Connection, slot: SessionSlot, dispatch: string): void {
    const key = keyOf(slot, dispatch);
    const entry = this.#entries.get(key);
    if (entry === undefined) return;
    askWatch(connection, slot, dispatch, false);
    this.#entries.delete(key);
    this.#detachIfIdle(entry.connection);
    if (entry.connection !== connection) this.#detachIfIdle(connection);
  }

  /**
   * Ask for the page above the oldest held frame, when there is one and no
   * earlier ask is already in flight.
   */
  earlier(connection: Connection, slot: SessionSlot, dispatch: string): void {
    const key = keyOf(slot, dispatch);
    const entry = this.#entries.get(key);
    if (entry === undefined || entry.cursor === null || entry.earlierInFlight) return;
    const cursor = entry.cursor;
    this.#entries.set(key, { ...entry, earlierInFlight: true });
    if (!askPage(connection, slot, dispatch, cursor)) {
      const current = this.#entries.get(key);
      if (current !== undefined) {
        this.#entries.set(key, { ...current, state: 'failed', earlierInFlight: false });
      }
    }
  }

  /** What an open row's dispatch currently holds, or `undefined` when closed. */
  view(slot: SessionSlot, dispatch: string): DispatchEntryView | undefined {
    return this.#entries.get(keyOf(slot, dispatch));
  }

  /** Route one server message into its entry. */
  ingest(connection: Connection, message: ServerMessage): void {
    if (message.kind === 'dispatch_page') {
      this.#page(connection, message);
    } else if (message.kind === 'dispatch_frame') {
      this.#frame(connection, message);
    } else if (message.kind === 'error') {
      this.#refusal(message);
    }
  }

  #page(connection: Connection, message: Extract<ServerMessage, { kind: 'dispatch_page' }>): void {
    const key = keyOf(message.conversation, message.dispatch);
    const entry = this.#entries.get(key);
    if (entry === undefined || entry.connection !== connection) return;
    if (!entry.loaded) {
      const messages = joinFrames(message.messages, entry.buffered);
      this.#entries.set(key, {
        ...entry,
        messages,
        cursor: message.cursor,
        state: firstState(message.state, messages.length),
        loaded: true,
        earlierInFlight: false,
        buffered: [],
      });
      return;
    }
    if (message.state === 'unavailable') {
      this.#entries.set(key, {
        ...entry,
        state: 'unavailable',
        cursor: message.cursor,
        loaded: true,
        earlierInFlight: false,
      });
      return;
    }
    if (message.state === 'empty') {
      // Reached the start of the dispatch: the drawn timeline stays and the
      // load-earlier control goes.
      this.#entries.set(key, {
        ...entry,
        cursor: null,
        loaded: true,
        earlierInFlight: false,
      });
      return;
    }
    this.#entries.set(key, {
      ...entry,
      messages: joinFrames(message.messages, entry.messages),
      cursor: message.cursor,
      state: 'ready',
      loaded: true,
      earlierInFlight: false,
    });
  }

  #frame(
    connection: Connection,
    message: Extract<ServerMessage, { kind: 'dispatch_frame' }>,
  ): void {
    const key = keyOf(message.conversation, message.dispatch);
    const entry = this.#entries.get(key);
    if (entry === undefined || entry.connection !== connection) return;
    if (!entry.loaded) {
      if (entry.buffered.some((frame) => identityOf(frame) === identityOf(message.msg))) return;
      this.#entries.set(key, { ...entry, buffered: [...entry.buffered, message.msg] });
      return;
    }
    if (entry.messages.some((frame) => identityOf(frame) === identityOf(message.msg))) return;
    this.#entries.set(key, {
      ...entry,
      messages: [...entry.messages, message.msg],
      // A live frame on a dispatch the first page found empty is no longer
      // empty: the row draws the frame rather than the empty words.
      state: entry.state === 'empty' ? 'ready' : entry.state,
    });
  }

  /** A refused seat fails every loading entry for that seat. */
  #refusal(message: Extract<ServerMessage, { kind: 'error' }>): void {
    if (message.what !== 'dispatch' || message.seat === null || message.seat === undefined) return;
    const seat = subjectKey({ session: message.seat });
    for (const [key, entry] of [...this.#entries]) {
      if (entry.seat !== seat || entry.state !== 'loading') continue;
      this.#entries.set(key, { ...entry, state: 'failed', earlierInFlight: false });
    }
  }

  /**
   * A reconnect is a new server-side watch list: every watched entry asks for
   * its newest page and its watch again, and the next page answers as the
   * first.
   */
  #status(connection: Connection, status: ConnectionStatus): void {
    if (status !== 'open') return;
    for (const [key, entry] of [...this.#entries]) {
      if (entry.connection !== connection || !entry.watched) continue;
      this.#entries.set(key, { ...entry, loaded: false, earlierInFlight: false });
      const sent = askPage(connection, entry.slot, entry.dispatch, null);
      askWatch(connection, entry.slot, entry.dispatch, true);
      if (!sent) {
        const current = this.#entries.get(key);
        if (current !== undefined) {
          this.#entries.set(key, { ...current, state: 'failed', earlierInFlight: false });
        }
      }
    }
  }

  /** Listen to a connection while it holds at least one entry. */
  #attach(connection: Connection): void {
    if (this.#stops.has(connection)) return;
    const stopMessage = connection.onMessage((message) => this.ingest(connection, message));
    const stopStatus = connection.onStatus((status) => this.#status(connection, status));
    this.#stops.set(connection, () => {
      stopMessage();
      stopStatus();
    });
  }

  /** Stop listening to a connection once no entry is left on it. */
  #detachIfIdle(connection: Connection): void {
    for (const entry of this.#entries.values()) {
      if (entry.connection === connection) return;
    }
    const stop = this.#stops.get(connection);
    if (stop === undefined) return;
    this.#stops.delete(connection);
    stop();
  }
}

/** One per client, as the seat records are. */
export const dispatches = new Dispatches();
