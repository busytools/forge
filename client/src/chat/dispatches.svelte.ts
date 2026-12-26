/**
 * The transcript an expanded agent row reads on demand, and watches while open.
 *
 * **The chat window carries main frames only; a dispatched agent's frames
 * arrive here instead.** Expanding a row starts a watch on the same connection
 * and asks for that dispatch's newest page; while the row is open new frames
 * append live; collapsing ends the watch and drops what was fetched. A
 * reconnect refetches every open dispatch, because the server's watch is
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

import { SvelteMap, SvelteSet } from 'svelte/reactivity';

import { subjectKey, type DispatchPageState, type ServerMessage } from '../protocol';
import type { Connection, ConnectionStatus } from '../socket';
import type { SessionSlot } from '../wire/types';
import { identityOf } from './timeline';

/** What an open row draws for its dispatch. */
export interface DispatchEntryView {
  /** The frames fetched and watched so far, oldest first. */
  messages: unknown[];
  /** The server's ask for the page above, or `null` when none remains. */
  cursor: string | null;
  state: 'loading' | 'ready' | 'empty' | 'unavailable' | 'failed';
  /** Whether an earlier page is in flight. */
  earlierInFlight: boolean;
  /** Whether the first page has answered (and a page has replaced the entry). */
  loaded: boolean;
  /** Why the last earlier-page ask failed, drawn beside Load earlier; `null` when none. */
  earlierError: string | null;
  /**
   * The server's sentence when a refusal failed the entry, drawn under the
   * failed line; `null` or absent when none was given.
   */
  failure?: string | null;
}

/** The words an earlier-page failure draws beside the control. */
const EARLIER_ERROR = 'Could not load earlier frames';

/**
 * The protocol that added dispatch client frames and page answers.
 *
 * A server older than this refuses `dispatch`/`watch_dispatch` as unknown
 * `client_message`; a server at or past it sends that error for some other
 * frame and must not spend the page ask.
 */
const DISPATCH_PROTOCOL = 65;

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
  /** The entry incarnation asks are matched against; a new open or reconnect bumps it. */
  generation: number;
  /** Live frames that landed before the first page answered. */
  buffered: unknown[];
  /** How many open rows hold this entry; the watch ends at the last close. */
  owners: number;
  /** The refusal sentence on this entry, always held on the store's own record. */
  failure: string | null;
}

/** One dispatch ask in flight on a connection, in the order it was sent. */
interface PendingAsk {
  slot: SessionSlot;
  dispatch: string;
  before: string | null;
  generation: number;
}

/** The next generation number a new entry incarnation takes. */
let nextGeneration = 0;

function keyOf(slot: SessionSlot, dispatch: string): string {
  return `${subjectKey({ session: slot })}|${dispatch}`;
}

/** Concatenate two frame runs, keeping the first occurrence of each identity. */
function joinFrames(older: readonly unknown[], newer: readonly unknown[]): unknown[] {
  const seen = new SvelteSet<string>();
  const out: unknown[] = [];
  const add = (frames: readonly unknown[]): void => {
    for (const frame of frames) {
      const id = identityOf(frame);
      if (seen.has(id)) continue;
      seen.add(id);
      out.push(frame);
    }
  };
  add(older);
  add(newer);
  return out;
}

/**
 * The state a first page puts the row in.
 *
 * `empty` is the server saying the answer carries no frames at all, and
 * `unavailable` that the read could not be served; either is overridden when
 * frames are held (a live frame buffered while the page was in flight, or kept
 * on an unavailable answer), because frames always draw (rule 25).
 */
function firstState(state: DispatchPageState, count: number): Entry['state'] {
  if (count > 0) return 'ready';
  if (state === 'empty') return 'empty';
  if (state === 'unavailable') return 'unavailable';
  return 'ready';
}

/** Whether a first-page answer left the entry with nothing more coming. */
function isTerminal(state: Entry['state']): boolean {
  return state === 'empty' || state === 'unavailable' || state === 'failed';
}

/** The connection's page ask. */
function askPage(
  connection: Connection,
  slot: SessionSlot,
  dispatch: string,
  before: string | null,
): boolean {
  return connection.dispatchPage(slot, dispatch, before);
}

/** The connection's watch ask. */
function askWatch(
  connection: Connection,
  slot: SessionSlot,
  dispatch: string,
  watch: boolean,
): boolean {
  return connection.watchDispatch(slot, dispatch, watch);
}

class Dispatches {
  #entries = new SvelteMap<string, Entry>();
  /** The onMessage/onStatus unsubscribers, one per connection with an entry. */
  #stops = new Map<Connection, () => void>();
  /**
   * Each connection's dispatch asks still awaiting an answer, oldest first.
   *
   * **Answers arrive in ask order**, and no page answer echoes its ask; the
   * queue is how the store tells a page for the ask in flight from a stale
   * answer to an ask whose entry was closed or replaced.
   */
  #pending = new WeakMap<Connection, PendingAsk[]>();

  #enqueue(connection: Connection, ask: PendingAsk): void {
    const queue = this.#pending.get(connection) ?? [];
    queue.push(ask);
    this.#pending.set(connection, queue);
  }

  #takeAsk(connection: Connection, match: (ask: PendingAsk) => boolean): PendingAsk | null {
    const queue = this.#pending.get(connection);
    if (queue === undefined) return null;
    const at = queue.findIndex(match);
    if (at < 0) return null;
    const [ask] = queue.splice(at, 1);
    if (queue.length === 0) {
      this.#pending.delete(connection);
      this.#detachIfIdle(connection);
    }
    return ask ?? null;
  }

  /** Whether the connection has an ask in flight for this entry's dispatch. */
  #asking(connection: Connection, entry: Entry): boolean {
    const queue = this.#pending.get(connection) ?? [];
    return queue.some(
      (ask) => ask.dispatch === entry.dispatch && subjectKey({ session: ask.slot }) === entry.seat,
    );
  }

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
    if (previous !== undefined && previous.connection === connection) {
      // **A second row sharing the tool_use id shares the entry.** Engines
      // repeat ids, so the entry lives until the last owner closes and its
      // watch starts and ends once.
      const owners = previous.owners + 1;
      if ((previous.loaded && !isTerminal(previous.state)) || this.#asking(connection, previous)) {
        this.#entries.set(key, {
          ...previous,
          owners,
        });
        return;
      }
      // **A shared entry with nothing coming retries its first page.** A
      // terminal first-page answer or an unloaded entry holds no ask, so the
      // new owner asks again under a fresh generation; the watch already held
      // on this connection stays as it is.
      const generation = ++nextGeneration;
      this.#entries.set(key, {
        ...previous,
        owners,
        generation,
        cursor: null,
        state: previous.messages.length > 0 ? 'ready' : 'loading',
        loaded: false,
        earlierInFlight: false,
        earlierError: null,
        failure: null,
      });
      const sent = askPage(connection, previous.slot, previous.dispatch, null);
      if (sent) {
        this.#enqueue(connection, {
          slot: previous.slot,
          dispatch: previous.dispatch,
          before: null,
          generation,
        });
      } else {
        const current = this.#entries.get(key);
        if (current !== undefined && current.generation === generation) {
          this.#entries.set(key, {
            ...current,
            state: current.messages.length > 0 ? 'ready' : 'failed',
            failure: null,
          });
        }
      }
      return;
    }
    if (previous !== undefined) {
      askWatch(previous.connection, previous.slot, previous.dispatch, false);
      this.#detachIfIdle(previous.connection);
    }
    const generation = ++nextGeneration;
    this.#entries.set(key, {
      connection,
      slot,
      dispatch,
      seat: subjectKey({ session: slot }),
      generation,
      messages: [],
      cursor: null,
      state: 'loading',
      earlierInFlight: false,
      loaded: false,
      earlierError: null,
      buffered: [],
      owners: 1,
      failure: null,
    });
    this.#attach(connection);
    // **The watch registers before the page is asked for.** The server takes
    // the page boundary from the watch registration when it holds one, so a
    // page asked first is a page whose boundary predates the watch and can
    // miss a frame that lands between the two.
    askWatch(connection, slot, dispatch, true);
    const sent = askPage(connection, slot, dispatch, null);
    if (sent) {
      this.#enqueue(connection, { slot, dispatch, before: null, generation });
    }
    if (!sent) {
      const current = this.#entries.get(key);
      if (current !== undefined && current.connection === connection) {
        this.#entries.set(key, {
          ...current,
          state: 'failed',
          earlierInFlight: false,
          failure: null,
        });
      }
    }
  }

  /** Collapse a row's dispatch: end the watch and drop the fetched frames. */
  close(connection: Connection, slot: SessionSlot, dispatch: string): void {
    const key = keyOf(slot, dispatch);
    const entry = this.#entries.get(key);
    if (entry === undefined) return;
    // A stale binding's close must not end an entry opened on another
    // connection; the entry's own connection and slot end its watch.
    if (entry.connection !== connection) return;
    if (entry.owners > 1) {
      this.#entries.set(key, { ...entry, owners: entry.owners - 1 });
      return;
    }
    askWatch(entry.connection, entry.slot, entry.dispatch, false);
    this.#entries.delete(key);
    this.#detachIfIdle(entry.connection);
  }

  /**
   * Ask for the page above the oldest held frame, when there is one and no
   * earlier ask is already in flight.
   */
  earlier(connection: Connection, slot: SessionSlot, dispatch: string): void {
    const key = keyOf(slot, dispatch);
    const entry = this.#entries.get(key);
    if (
      entry === undefined ||
      entry.connection !== connection ||
      entry.cursor === null ||
      entry.earlierInFlight
    )
      return;
    const cursor = entry.cursor;
    this.#entries.set(key, { ...entry, earlierInFlight: true, earlierError: null });
    if (!askPage(entry.connection, entry.slot, entry.dispatch, cursor)) {
      const current = this.#entries.get(key);
      if (current !== undefined) {
        this.#entries.set(key, {
          ...current,
          earlierInFlight: false,
          earlierError: EARLIER_ERROR,
        });
      }
      return;
    }
    this.#enqueue(entry.connection, {
      slot: entry.slot,
      dispatch: entry.dispatch,
      before: cursor,
      generation: entry.generation,
    });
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
      this.#refusal(connection, message);
    }
  }

  #page(connection: Connection, message: Extract<ServerMessage, { kind: 'dispatch_page' }>): void {
    const seat = subjectKey({ session: message.conversation });
    // Consume the ask this answer belongs to first, so a stale answer whose
    // entry is gone leaves the queue aligned for the asks behind it.
    const ask = this.#takeAsk(
      connection,
      (one) => one.dispatch === message.dispatch && subjectKey({ session: one.slot }) === seat,
    );
    const key = keyOf(message.conversation, message.dispatch);
    const entry = this.#entries.get(key);
    if (entry === undefined || entry.connection !== connection) return;
    if (ask === null || ask.generation !== entry.generation) return;
    if (ask.before === null) {
      const messages = joinFrames(message.messages, entry.buffered);
      this.#entries.set(key, {
        ...entry,
        messages,
        cursor: message.cursor,
        state: firstState(message.state, messages.length),
        loaded: true,
        earlierInFlight: false,
        earlierError: null,
        buffered: [],
        failure: null,
      });
      return;
    }
    if (message.state === 'unavailable') {
      // An earlier page that could not be read keeps the drawn timeline and
      // its cursor: the reader's control stays and the reason draws beside it.
      this.#entries.set(key, {
        ...entry,
        state: 'ready',
        earlierInFlight: false,
        earlierError: EARLIER_ERROR,
        failure: null,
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
        earlierError: null,
        failure: null,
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
      earlierError: null,
      failure: null,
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
      // A frame buffered before the page draws now rather than waiting behind
      // the loading line; the page joins it by identity when it lands.
      const messages = joinFrames(entry.messages, [message.msg]);
      this.#entries.set(key, {
        ...entry,
        buffered: [...entry.buffered, message.msg],
        messages,
        state: messages.length > 0 ? 'ready' : entry.state,
        failure: null,
      });
      return;
    }
    if (entry.messages.some((frame) => identityOf(frame) === identityOf(message.msg))) return;
    this.#entries.set(key, {
      ...entry,
      messages: [...entry.messages, message.msg],
      // A live frame always draws: it promotes the empty, unavailable and
      // failed states to the timeline (rule 25).
      state: 'ready',
      failure: null,
    });
  }

  /**
   * A refused seat fails every loading entry for that seat; on a server that
   * predates dispatch frames, an ask-free `client_message` refusal fails every
   * loading entry on the connection.
   */
  #refusal(connection: Connection, message: Extract<ServerMessage, { kind: 'error' }>): void {
    if (
      message.what === 'client_message' &&
      (message.seat === null || message.seat === undefined)
    ) {
      // **Only a pre-65 server refuses the dispatch frames as unknown
      // `client_message`.** It answers no ask, so the pending ask each failed
      // entry sent is consumed here - left queued, collapse could not detach
      // and a re-open would pair its answer with a stale ask and drop it. A
      // 65+ server's `client_message` error is for another frame; spending the
      // page ask here would leave the later genuine `dispatch_page` answer
      // paired with no ask and dropped. A loaded timeline or buffered frames
      // keep drawing (rule 25).
      const protocol = connection.serverProtocol();
      if (protocol === null || protocol >= DISPATCH_PROTOCOL) return;
      for (const [key, entry] of [...this.#entries]) {
        if (entry.connection !== connection) continue;
        if (entry.loaded) continue;
        if (entry.buffered.length > 0 || entry.messages.length > 0) continue;
        const stale = (ask: PendingAsk): boolean =>
          subjectKey({ session: ask.slot }) === entry.seat && ask.dispatch === entry.dispatch;
        while (this.#takeAsk(connection, stale) !== null) {
          // Drain every queued ask this failed entry can no longer match.
        }
        this.#entries.set(key, {
          ...entry,
          state: 'failed',
          failure: message.why,
          earlierInFlight: false,
          earlierError: null,
        });
      }
      return;
    }
    if (message.what !== 'dispatch' || message.seat === null || message.seat === undefined) return;
    const seat = subjectKey({ session: message.seat });
    // The refusal answers the oldest dispatch ask for the seat; consuming it
    // keeps the queue aligned for the asks behind it.
    this.#takeAsk(connection, (ask) => subjectKey({ session: ask.slot }) === seat);
    for (const [key, entry] of [...this.#entries]) {
      if (entry.seat !== seat || entry.connection !== connection) continue;
      if (!entry.loaded) {
        // **A refusal on an entry that already holds frames keeps drawing
        // them.** A live frame buffered while the first page was in flight is
        // still the transcript the reader is owed (rule 25); only an entry
        // holding nothing has a failure to state, with the server's sentence.
        const failed = entry.messages.length === 0;
        this.#entries.set(key, {
          ...entry,
          state: failed ? 'failed' : 'ready',
          earlierInFlight: false,
          earlierError: null,
          failure: failed ? message.why : null,
        });
      } else if (entry.earlierInFlight) {
        // A refused earlier-page ask keeps the drawn timeline and cursor; the
        // failure draws beside the control instead of replacing the row.
        this.#entries.set(key, {
          ...entry,
          earlierInFlight: false,
          earlierError: EARLIER_ERROR,
        });
      }
    }
  }

  /**
   * A reconnect is a new server-side watch list: every entry's watch is
   * re-registered, its newest page asked again under a fresh generation, and
   * the next page answers as the first. The refetch returns a terminal state
   * to in-flight drawing and clears its failure, so an empty, unavailable or
   * failed row does not keep drawing the old server's sentence until the new
   * page answers.
   */
  #status(connection: Connection, status: ConnectionStatus): void {
    if (status !== 'open') {
      // A dead socket takes every answer its asks were owed, and the
      // reconnect asks again; leaving them queued would let an old answer
      // consume the new ask. **Frames buffered on the dead link are dropped
      // too**: the reconnect's first page replaces the entry's messages and
      // joins only what the new watch buffer, so a frame that arrived while
      // the old refetch was pending must not resurface on the next one.
      for (const [key, entry] of [...this.#entries]) {
        if (entry.connection !== connection) continue;
        if (entry.buffered.length === 0 && !entry.earlierInFlight) continue;
        this.#entries.set(key, {
          ...entry,
          buffered: [],
          // The socket took the earlier-page ask with it; the drawn control
          // says nothing is in flight until the reader or a reconnect asks
          // again, and a failure it already recorded stays beside it.
          earlierInFlight: false,
        });
      }
      this.#pending.delete(connection);
      this.#detachIfIdle(connection);
      return;
    }
    for (const [key, entry] of [...this.#entries]) {
      if (entry.connection !== connection) continue;
      const generation = ++nextGeneration;
      this.#entries.set(key, {
        ...entry,
        generation,
        loaded: false,
        earlierInFlight: false,
        earlierError: null,
        cursor: null,
        failure: null,
        state: isTerminal(entry.state)
          ? entry.messages.length > 0
            ? 'ready'
            : 'loading'
          : entry.state,
      });
      // The watch first, as on the first open: the server's page boundary is
      // the watch registration when one is held.
      askWatch(connection, entry.slot, entry.dispatch, true);
      const sent = askPage(connection, entry.slot, entry.dispatch, null);
      if (sent) {
        this.#enqueue(connection, {
          slot: entry.slot,
          dispatch: entry.dispatch,
          before: null,
          generation,
        });
      }
      if (!sent) {
        const current = this.#entries.get(key);
        if (current !== undefined && current.generation === generation) {
          this.#entries.set(key, {
            ...current,
            state: current.messages.length > 0 ? 'ready' : 'failed',
            earlierInFlight: false,
            failure: null,
          });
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
    // An outstanding ask's answer still needs the listener that consumes it,
    // or a reopen on this connection would pair a live answer with a stale
    // ask.
    if ((this.#pending.get(connection)?.length ?? 0) > 0) return;
    const stop = this.#stops.get(connection);
    if (stop === undefined) return;
    this.#stops.delete(connection);
    stop();
  }
}

/** One per client, as the seat records are. */
export const dispatches = new Dispatches();
